use super::{connect, store};
use crate::App;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use url::Url;

const TTL: Duration = Duration::from_secs(600);

struct Pending {
    state: String,
    verifier: String,
    started: Instant,
    exchanging: bool,
}

#[derive(Default)]
pub(super) struct Flow {
    pending: Option<Pending>,
    pub error: String,
}

impl Flow {
    pub fn status(&self) -> (bool, bool) {
        match &self.pending {
            Some(p) => (p.exchanging || p.started.elapsed() <= TTL, p.exchanging),
            None => (false, false),
        }
    }

    fn begin(
        &mut self,
        state: &str,
        code: &str,
        error: &str,
        description: &str,
    ) -> Result<String, String> {
        let matched = self
            .pending
            .as_ref()
            .is_some_and(|p| bool::from(p.state.as_bytes().ct_eq(state.as_bytes())));
        if !error.is_empty() || code.is_empty() {
            if matched && !self.status().1 {
                self.pending = None;
            }
            if !error.is_empty() {
                return Err(auth_error(error, description));
            }
            return Err("回调地址里没有授权码, 这不像一次完整的授权回跳".into());
        }
        let p = self
            .pending
            .as_mut()
            .ok_or("当前没有正在进行的登录, 请回到应用里重新点一次登录")?;
        if p.exchanging {
            return Err("上一次回调正在处理中".into());
        }
        if p.started.elapsed() > TTL {
            return Err("这次登录等待过久已作废, 请重新发起".into());
        }
        if !matched {
            return Err("回调的 state 与本次登录对不上, 已拒绝".into());
        }
        p.exchanging = true;
        Ok(p.verifier.clone())
    }
}

pub(super) fn start(app: &App) -> Result<Url, String> {
    let state = connect::random::<16>()?;
    let verifier = connect::random::<32>()?;
    let url = connect::authorize(&app.config, &state, &verifier);
    *app.account.flow.lock() = Flow {
        pending: Some(Pending {
            state,
            verifier,
            started: Instant::now(),
            exchanging: false,
        }),
        error: String::new(),
    };
    Ok(url)
}

fn auth_error(code: &str, description: &str) -> String {
    let text = match code {
        "login_required" => "还没有登录 CZL Connect",
        "consent_required" => "还没有授权过 splitdns, 首次授权必须在浏览器里点一次同意",
        "interaction_required" => "需要先在 CZL Connect 上完成一些操作 (如验证邮箱、绑定上游账号)",
        "access_denied" => "没有访问这个应用的权限, 或者应用配额已满",
        _ => code,
    };
    if description.is_empty() {
        format!("授权未通过: {text}")
    } else {
        format!("授权未通过: {text} ({description})")
    }
}

// Even if the webview cancels its callback request, polling must see a terminal
// result. A late completion may not replace a newer flow or undo logout.
struct Exchange<'a> {
    app: &'a App,
    state: String,
}

impl Exchange<'_> {
    fn owns(&self, flow: &Flow) -> bool {
        flow.pending.as_ref().is_some_and(|p| p.state == self.state)
    }
}

impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        let mut flow = self.app.account.flow.lock();
        if self.owns(&flow) {
            flow.pending = None;
            flow.error = "授权回调处理已取消, 请重新发起".into();
        }
    }
}

// The callback may come from outside any webview request: the log is the only other trace.
// Errors are built from fixed text and the server's error body, never the code or tokens.
pub(super) async fn complete(app: &App, raw: &str) -> Result<(), String> {
    let result = run(app, raw).await;
    match &result {
        Ok(()) => tracing::info!("授权回调处理完成"),
        Err(err) => tracing::error!(err, "处理授权回调失败"),
    }
    result
}

async fn run(app: &App, raw: &str) -> Result<(), String> {
    let url = Url::parse(raw.trim()).map_err(|e| {
        let reason = format!("回调地址解析失败: {e}");
        app.account.flow.lock().error = reason.clone();
        reason
    })?;
    let first = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let state = first("state");
    let code = first("code");
    let verifier = {
        let mut flow = app.account.flow.lock();
        flow.begin(&state, &code, &first("error"), &first("error_description"))
            .inspect_err(|e| flow.error = e.clone())?
    };
    let exchange = Exchange { app, state };
    let client = &app.account.client;
    let result = async {
        let tok = client
            .exchange(&app.config, &code, &verifier)
            .await
            .map_err(|e| format!("用授权码换令牌失败: {e}"))?;
        let profile = client
            .profile(&tok.access_token)
            .await
            .map_err(|e| format!("拉取用户信息失败: {e}"))?;
        Ok::<_, String>((tok, profile))
    }
    .await;

    let mut backoff = app.account.token.lock().await;
    let mut flow = app.account.flow.lock();
    if !exchange.owns(&flow) {
        return Err("这次登录已作废, 请重新发起".into());
    }
    let result = result.and_then(|(tok, profile)| {
        store::save(app, &tok, &profile).map_err(|e| format!("保存登录状态失败: {e}"))?;
        *backoff = None;
        Ok(())
    });
    flow.pending = None;
    flow.error = result.as_ref().err().cloned().unwrap_or_default();
    result
}
