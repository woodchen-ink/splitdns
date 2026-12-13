//! Single-row GORM-compatible account storage. Never serialize credentials.
use super::connect::{Profile, Token};
use crate::{db::timestamp, App};
use chrono::{DateTime, TimeDelta};
use chrono_tz::Tz;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct User {
    #[serde(skip)]
    pub id: i64,
    remote_id: i64,
    username: String,
    nickname: String,
    email: String,
    avatar: String,
    #[serde(skip)]
    pub access_token: String,
    #[serde(skip)]
    pub refresh_token: String,
    pub expires_at: String,
    scope: String,
    logged_in_at: String,
}

pub(super) fn current(app: &App) -> Result<Option<User>, String> {
    app.db.lock().query_row(
        "SELECT id,remote_id,username,nickname,email,avatar,access_token,refresh_token,expires_at,scope,logged_in_at FROM account LIMIT 1",
        [], |row| {
            let text = |i:usize|row.get::<_,Option<String>>(i).map(Option::unwrap_or_default);
            Ok(User {
                id: row.get(0)?, remote_id: row.get(1)?, username: text(2)?, nickname: text(3)?,
                email: text(4)?, avatar: text(5)?, access_token: text(6)?, refresh_token: text(7)?,
                expires_at: timestamp(&text(8)?), scope: text(9)?, logged_in_at: timestamp(&text(10)?),
            })
        }
    ).optional().map_err(|e|format!("读取登录状态失败: {e}"))
}

fn expiry(now: DateTime<Tz>, token: &Token) -> String {
    TimeDelta::try_seconds(token.expires_in)
        .filter(|d| *d > TimeDelta::zero())
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or_else(|| now + TimeDelta::hours(1))
        .to_rfc3339()
}

pub(super) fn save(app: &App, tok: &Token, info: &Profile) -> rusqlite::Result<()> {
    let now = app.config.now();
    let mut db = app.db.lock();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM account", [])?;
    tx.execute("INSERT INTO account
        (id, updated_at, remote_id, username, nickname, email, avatar, access_token, refresh_token, expires_at, scope, logged_in_at)
        VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?1)",
        params![now.to_rfc3339(), info.id, info.username, info.nickname, info.email, info.avatar,
           tok.access_token, tok.refresh_token, expiry(now,tok), tok.scope])?;
    tx.commit()
}

pub(super) fn apply(app: &App, user: &User, tok: &Token) -> rusqlite::Result<usize> {
    let now = app.config.now();
    // An omitted or empty refresh_token means no rotation.
    app.db.lock().execute(
        "UPDATE account SET access_token=?1, refresh_token=COALESCE(NULLIF(?2,''), refresh_token),
        expires_at=?3, scope=COALESCE(NULLIF(?4,''), scope), updated_at=?5 WHERE id=?6",
        params![
            tok.access_token,
            tok.refresh_token,
            expiry(now, tok),
            tok.scope,
            now.to_rfc3339(),
            user.id
        ],
    )
}

pub(super) fn clear_tokens(app: &App) -> rusqlite::Result<usize> {
    app.db.lock().execute(
        "UPDATE account SET access_token='', refresh_token='', updated_at=?1",
        [app.config.now().to_rfc3339()],
    )
}

pub(super) fn update_profile(app: &App, info: &Profile) -> rusqlite::Result<usize> {
    app.db.lock().execute(
        "UPDATE account SET remote_id=?1, username=?2, nickname=?3, email=?4, avatar=?5, updated_at=?6",
        params![info.id, info.username, info.nickname, info.email, info.avatar, app.config.now().to_rfc3339()])
}
