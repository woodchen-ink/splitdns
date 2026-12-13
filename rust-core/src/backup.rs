//! Use SQLite snapshots, never raw copies of a live WAL database.
use crate::{
    db,
    http::{fail, ok_msg},
    App,
};
use anyhow::{ensure, Context, Result};
use axum::{
    body::{to_bytes, Body},
    extract::{DefaultBodyLimit, FromRequest, Multipart, Request, State},
    http::header,
    response::Response,
    routing::{get, post},
    Router,
};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection,
};
use std::{fs, path::PathBuf};

const LIMIT: usize = 64 << 20;
pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/export/db", get(export))
        .route("/api/import/db", post(import))
        .layer(DefaultBodyLimit::max(LIMIT))
}

fn snapshot(app: &App) -> Result<Vec<u8>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("splitdns.db");
    app.db
        .lock()
        .execute("VACUUM INTO ?1", [path.to_str().context("临时目录无效")?])?;
    {
        let db = Connection::open(&path)?;
        // Remove login tokens physically as well as logically. Credentials
        // intentionally stay in this user-requested migration backup.
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; DELETE FROM account; VACUUM;",
        )?;
    }
    Ok(fs::read(path)?)
}

async fn export(State(app): State<App>) -> Response {
    let filename = app
        .config
        .now()
        .format("splitdns-%Y%m%d-%H%M.db")
        .to_string();
    match tokio::task::spawn_blocking(move || snapshot(&app)).await {
        Ok(Ok(bytes)) => Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            )
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .unwrap(),
        Ok(Err(e)) => fail(500, format!("导出数据库失败: {e:#}")),
        Err(e) => fail(500, e.to_string()),
    }
}

fn restore(app: &App, bytes: &[u8]) -> Result<PathBuf> {
    ensure!(!bytes.is_empty(), "收到的文件是空的, 一个字节都没有");
    ensure!(
        bytes.starts_with(b"SQLite format 3\0"),
        "这不是一个 SQLite 数据库文件 (大小 {} 字节)",
        bytes.len()
    );
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("import.db");
    fs::write(&path, bytes)?;
    {
        let incoming = Connection::open(&path)?;
        incoming.execute_batch("PRAGMA trusted_schema=OFF;")?;
        for name in ["credential", "origin", "hostname", "route"] {
            ensure!(
                incoming.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=? AND type='table')",
                    [name],
                    |row| row.get::<_, bool>(0)
                )?,
                "这个文件里没有 {name} 表, 不像是 splitdns 的数据库"
            );
        }
        ensure!(
            !incoming.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger')",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "备份中不应包含触发器"
        );
        ensure!(
            incoming.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok",
            "备份数据库损坏"
        );
    }
    // Finish all migrations on the staging copy before touching user data.
    let incoming = db::open(&path).context("导入的库打不开")?;
    let mut live = app.db.lock();
    let stem = app.config.now().format("db.%Y%m%d-%H%M").to_string();
    let mut dest = app
        .config
        .database_path
        .with_extension(format!("{stem}.bak"));
    let mut seq = 1;
    while dest.try_exists()? {
        dest = app
            .config
            .database_path
            .with_extension(format!("{stem}-{seq}.bak"));
        seq += 1;
    }
    // Private backup even on systems with a permissive umask.
    let tmp = tempfile::NamedTempFile::new_in(dest.parent().context("无效的数据目录")?)?;
    live.backup("main", tmp.path(), None)
        .context("备份现有数据库失败")?;
    tmp.persist_noclobber(&dest)?;
    // SQLite backup API uses a single destination transaction. A failed
    // restore rolls back; no interval with missing DB/WAL or stale handles.
    let backup = Backup::new(&incoming, &mut live)?;
    ensure!(
        backup.step(-1)? == StepResult::Done,
        "写入新数据库失败: 数据库正在使用"
    );
    tracing::info!(backup = %dest.display(), "已用导入的数据库替换当前数据");
    Ok(dest)
}

async fn source(req: Request) -> Result<(String, axum::body::Bytes)> {
    if req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("multipart/"))
    {
        let mut parts = Multipart::from_request(req, &()).await?;
        while let Some(part) = parts.next_field().await? {
            if part.name() == Some("file") {
                let name = part.file_name().unwrap_or("上传的文件").to_owned();
                return Ok((name, part.bytes().await?));
            }
        }
        anyhow::bail!("没读到上传的文件")
    }
    let encoded = req
        .headers()
        .get("x-file-name")
        .and_then(|s| s.to_str().ok())
        .unwrap_or_default();
    let name = url::form_urlencoded::parse(format!("f={encoded}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "上传的文件".into());
    Ok((name, to_bytes(req.into_body(), LIMIT).await?))
}

async fn import(State(app): State<App>, req: Request) -> Response {
    let (name, bytes) = match source(req).await {
        Ok(v) => v,
        Err(e) => return fail(400, format!("接收文件失败: {e:#}")),
    };
    match tokio::task::spawn_blocking(move || restore(&app, &bytes)).await {
        Ok(Ok(dest)) => ok_msg(
            serde_json::json!({"backupPath":dest}),
            format!("已导入 {name}, 原有数据备份在 {}", dest.display()),
        ),
        Ok(Err(e)) => fail(400, format!("{e:#}")),
        Err(e) => fail(500, e.to_string()),
    }
}
