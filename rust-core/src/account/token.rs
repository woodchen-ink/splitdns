use super::store;
use crate::App;
use chrono::{DateTime, TimeDelta};
use std::time::{Duration, Instant};

const RETRY_GAP: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(super) enum Error {
    NeedLogin,
    Temporary(String),
}

impl From<String> for Error {
    fn from(msg: String) -> Self {
        Self::Temporary(msg)
    }
}

pub(super) type Backoff = Option<(Instant, String)>;

// All token writes, including logout and new authorization, take this same lock.
// No SQLite guard survives an await.
pub(super) async fn refresh(app: &App, force: bool) -> Result<(), Error> {
    let mut backoff = app.account.token.lock().await;
    let token = access(app, &mut backoff, force).await?;
    if force {
        let client = &app.account.client;
        let mut profile = client.profile(&token).await;
        if profile.as_ref().is_err_and(|e| e.unauthorized()) {
            let token = access(app, &mut backoff, true).await?;
            profile = client.profile(&token).await;
        }
        let info = profile.map_err(|e| format!("拉取用户信息失败: {e}"))?;
        store::update_profile(app, &info).map_err(|e| format!("更新用户信息失败: {e}"))?;
    }
    Ok(())
}

async fn access(app: &App, backoff: &mut Backoff, force: bool) -> Result<String, Error> {
    let user = store::current(app)?.ok_or(Error::NeedLogin)?;
    if !force
        && !user.access_token.is_empty()
        && DateTime::parse_from_rfc3339(&user.expires_at)
            .is_ok_and(|at| at > app.config.now() + TimeDelta::minutes(5))
    {
        return Ok(user.access_token);
    }
    if user.refresh_token.is_empty() {
        return Err(Error::NeedLogin);
    }
    if !force {
        if let Some((at, msg)) = backoff.as_ref() {
            if at.elapsed() < RETRY_GAP {
                return Err(Error::Temporary(msg.clone()));
            }
        }
    }
    match app
        .account
        .client
        .refresh(&app.config, &user.refresh_token)
        .await
    {
        Ok(tok) => {
            *backoff = None;
            store::apply(app, &user, &tok).map_err(|e| format!("保存刷新后的令牌失败: {e}"))?;
            Ok(tok.access_token)
        }
        Err(e) if e.invalid_grant() => {
            *backoff = None;
            tracing::warn!("登录授权已失效, 需要重新登录");
            store::clear_tokens(app).map_err(|e| format!("清除失效令牌失败: {e}"))?;
            Err(Error::NeedLogin)
        }
        Err(e) => {
            let msg = format!("刷新令牌失败: {e}");
            tracing::warn!(err = msg, "这次没能刷新登录令牌");
            *backoff = Some((Instant::now(), msg.clone()));
            Err(Error::Temporary(msg))
        }
    }
}
