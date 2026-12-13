//! CZL Connect login, local API gate, and the system-browser handoff.
mod connect;
mod flow;
mod store;
#[cfg(test)]
mod tests;
mod token;

use crate::{
    http::{fail, ok, ok_msg},
    App,
};
use axum::{
    body::Bytes,
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

#[derive(Default)]
pub struct Account {
    client: connect::Connect,
    flow: Mutex<flow::Flow>,
    token: tokio::sync::Mutex<token::Backoff>,
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/auth/session", get(session))
        .route("/api/auth/login", post(login))
        .route("/api/auth/callback", post(callback))
        .route("/api/auth/refresh", post(refresh))
        .route("/api/auth/logout", post(logout))
        .route("/api/open", post(open))
}

fn unauthorized(reason: &str) -> Response {
    (StatusCode::UNAUTHORIZED, fail(401, reason)).into_response()
}

pub async fn gate(State(app): State<App>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    // Updates must be available even when login itself is broken.
    let public = ["/api/auth/", "/api/healthz", "/api/open", "/api/update"]
        .iter()
        .any(|prefix| path.starts_with(prefix));
    if !public && !matches!(store::current(&app),Ok(Some(user)) if !user.refresh_token.is_empty()) {
        return unauthorized("请先登录 CZL Connect 账号");
    }
    next.run(req).await
}

async fn load(app: &App) -> Result<Value, String> {
    let mut token_error = String::new();
    let mut expired = false;
    if store::current(app)?.is_some() {
        match token::refresh(app, false).await {
            Err(token::Error::NeedLogin) => expired = true,
            Err(token::Error::Temporary(e)) => token_error = e,
            Ok(()) => {}
        }
    }
    // Read both pieces under the flow lock: never report "guest, not waiting"
    // between saving the new row and finishing its exchange.
    let flow = app.account.flow.lock();
    let user = store::current(app)?;
    let status = if user.is_none() {
        "guest"
    } else if expired {
        "expired"
    } else {
        "active"
    };
    let (waiting, exchanging) = flow.status();
    Ok(
        json!({"user":user,"status":status,"waiting":waiting,"exchanging":exchanging,
        "loginError":flow.error,"tokenError":token_error}),
    )
}

async fn session(State(app): State<App>) -> Response {
    match load(&app).await {
        Ok(data) => ok(data),
        Err(e) => fail(500, e),
    }
}

async fn browser(url: Url) -> Result<(), String> {
    tokio::task::spawn_blocking(move || webbrowser::open(url.as_str()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

async fn login(State(app): State<App>) -> Response {
    let url = match flow::start(&app) {
        Ok(url) => url,
        Err(e) => return fail(500, e),
    };
    let opened = browser(url.clone()).await.is_ok();
    let msg = if opened {
        "已在浏览器中打开授权页, 完成授权后会自动回到这里"
    } else {
        "没能自动打开浏览器, 请复制下面的地址手动打开"
    };
    ok_msg(json!({"authorizeUrl":url.as_str(),"opened":opened}), msg)
}

#[derive(Deserialize)]
struct Link {
    #[serde(default)]
    url: String,
}

fn link(body: Bytes) -> Result<String, String> {
    serde_json::from_slice::<Link>(&body)
        .map(|l| l.url)
        .map_err(|e| format!("请求体格式错误: {e}"))
}

async fn callback(State(app): State<App>, body: Bytes) -> Response {
    let raw = match link(body) {
        Ok(url) if url.is_empty() => {
            return fail(400, "请粘贴浏览器里那条 splitdns:// 开头的回调地址")
        }
        Ok(url) => url,
        Err(e) => return fail(400, e),
    };
    if let Err(e) = flow::complete(&app, &raw).await {
        return fail(400, e);
    }
    match load(&app).await {
        Ok(data) => ok_msg(data, "登录成功"),
        Err(e) => fail(500, e),
    }
}

async fn refresh(State(app): State<App>) -> Response {
    match token::refresh(&app, true).await {
        Err(token::Error::NeedLogin) => unauthorized("登录已过期, 请重新登录"),
        Err(token::Error::Temporary(e)) => fail(500, e),
        Ok(()) => match load(&app).await {
            Ok(data) => ok_msg(data, "登录状态已刷新"),
            Err(e) => fail(500, e),
        },
    }
}

async fn logout(State(app): State<App>) -> Response {
    let mut backoff = app.account.token.lock().await;
    let mut flow = app.account.flow.lock();
    if let Err(e) = app.db.lock().execute("DELETE FROM account", []) {
        return fail(500, format!("清除登录状态失败: {e}"));
    }
    *flow = Default::default();
    *backoff = None;
    ok_msg(Value::Null, "已退出登录")
}

async fn open(body: Bytes) -> Response {
    let raw = match link(body) {
        Ok(url) => url,
        Err(e) => return fail(400, e),
    };
    match Url::parse(&raw) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => match browser(url).await {
            Ok(()) => ok_msg(Value::Null, "已在浏览器中打开"),
            Err(e) => fail(500, format!("打不开浏览器: {e}")),
        },
        _ => fail(400, "只能打开 http / https 链接"),
    }
}
