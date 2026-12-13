use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags, MAIN_DB};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const DB: &str = "splitdns.db";

pub struct Dirs {
    pub root: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    /// 不能沿用 Wails 版的 `cache/webview2`: 升级后第一次启动时旧版的浏览器进程可能还没退完,
    /// 同一目录换一套启动参数会让 WebView2 创建失败
    pub webview: PathBuf,
    pub updates: PathBuf,
    pub log: PathBuf,
}

fn absolute(var: &str) -> Result<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .with_context(|| format!("无法从 {var} 确定数据目录"))
}

impl Dirs {
    pub fn resolve() -> Result<Self> {
        #[cfg(windows)]
        let base = absolute("LOCALAPPDATA")?;
        #[cfg(target_os = "macos")]
        let base = absolute("HOME")?.join("Library/Application Support");
        #[cfg(not(any(windows, target_os = "macos")))]
        let base = absolute("HOME")?.join(".local/share");

        let root = base.join("CZL").join("splitdns");
        let dirs = Self {
            data: root.join("data"),
            cache: root.join("cache"),
            webview: root.join("cache/webview"),
            updates: root.join("updates"),
            log: root.join("logs/splitdns.log"),
            root,
        };
        for path in [&dirs.data, &dirs.cache, &dirs.root.join("logs")] {
            fs::create_dir_all(path).with_context(|| format!("无法创建 {}", path.display()))?;
        }
        Ok(dirs)
    }

    /// 清掉 Wails 版留下的可重建缓存; 还被占用就留到下次。
    pub fn clean_legacy_cache(&self) {
        for name in ["web", "webview2"] {
            let _ = fs::remove_dir_all(self.cache.join(name));
        }
    }

    pub fn migrate(&self) -> Result<()> {
        if self.data.join(DB).try_exists()? {
            return Ok(());
        }
        let mut sources = Vec::new();
        #[cfg(not(target_os = "macos"))]
        sources.push(
            env::current_exe()?
                .parent()
                .context("无法确定程序目录")?
                .join("data"),
        );
        #[cfg(windows)]
        let config = absolute("APPDATA")?;
        #[cfg(target_os = "macos")]
        let config = absolute("HOME")?.join("Library/Application Support");
        #[cfg(not(any(windows, target_os = "macos")))]
        let config =
            absolute("XDG_CONFIG_HOME").or_else(|_| absolute("HOME").map(|p| p.join(".config")))?;
        sources.push(config.join("splitdns"));
        migrate(&self.data, &sources)
    }
}

// Current installations are opened in place. For pre-CZL layouts use SQLite's
// snapshot API so committed WAL pages are included even if the old app is open.
// Publish only the completed image; leave the old files intact for rollback.
fn migrate(data: &Path, sources: &[PathBuf]) -> Result<()> {
    let target = data.join(DB);
    if target.try_exists()? {
        return Ok(());
    }
    for suffix in ["-wal", "-shm"] {
        if data.join(format!("{DB}{suffix}")).try_exists()? {
            bail!("数据目录有孤立的 SQLite {suffix} 文件，请先恢复原数据库");
        }
    }
    for source in sources {
        let file = source.join(DB);
        if !file.try_exists()? {
            continue;
        }
        let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("打开旧版数据库失败: {}", file.display()))?;
        let temp = tempfile::NamedTempFile::new_in(data)?;
        db.backup(MAIN_DB, temp.path(), None)
            .context("复制旧版数据库失败")?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&target)
            .context("保存迁移副本失败")?;
        break;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_wal_and_priority_and_no_overwrite() -> Result<()> {
        let dest = tempfile::tempdir()?;
        let portable = tempfile::tempdir()?;
        let config = tempfile::tempdir()?;
        let sources = [portable.path().to_owned(), config.path().to_owned()];
        fs::write(config.path().join(DB), "not sqlite")?;
        let old = Connection::open(portable.path().join(DB))?;
        old.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(a); INSERT INTO t VALUES(1);")?;
        assert!(portable.path().join("splitdns.db-wal").exists());
        migrate(dest.path(), &sources)?;
        old.execute_batch("UPDATE t SET a=2")?;
        migrate(dest.path(), &sources)?;
        let new = Connection::open(dest.path().join(DB))?;
        assert_eq!(
            new.query_row("SELECT a FROM t", [], |r| r.get::<_, i32>(0))?,
            1
        );
        Ok(())
    }

    #[test]
    fn invalid_legacy_never_installs_a_partial_db() -> Result<()> {
        let dest = tempfile::tempdir()?;
        let old = tempfile::tempdir()?;
        fs::write(old.path().join(DB), "not sqlite")?;
        assert!(migrate(dest.path(), &[old.path().to_owned()]).is_err());
        assert!(!dest.path().join(DB).exists());
        Ok(())
    }

    #[tokio::test]
    async fn legacy_fixture_keeps_auth_and_supports_private_export() -> Result<()> {
        use crate::protocol;
        use axum::http::Request;
        let dest = tempfile::tempdir()?;
        let legacy = tempfile::tempdir()?;
        let db = Connection::open(legacy.path().join(DB))?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        db.execute_batch(include_str!("../../migration/legacy.sql"))?;
        migrate(dest.path(), &[legacy.path().to_owned()])?;
        let app = splitdns_core::App::open(dest.path())?;
        let request = |api: &str| {
            Request::get(format!("tauri://localhost/api/{api}"))
                .body(Vec::new())
                .unwrap()
        };
        let session = protocol::api(app.router(), request("auth/session")).await;
        let json: serde_json::Value = serde_json::from_slice(session.body())?;
        assert_eq!(json["data"]["status"], "active");
        assert!(!json.to_string().contains("fixture-only-"));
        let backup = protocol::api(app.router(), request("export/db")).await;
        assert_eq!(backup.status(), 200);
        assert_eq!(backup.headers()["content-type"], "application/octet-stream");
        assert!(backup.body().starts_with(b"SQLite format 3"));
        let snapshot = dest.path().join("export.db");
        fs::write(&snapshot, backup.body())?;
        let copy = Connection::open(snapshot)?;
        let names = copy.query_row("SELECT count(*) FROM hostname", [], |r| r.get::<_, i64>(0))?;
        assert!(names > 0);
        let accounts =
            copy.query_row("SELECT count(*) FROM account", [], |r| r.get::<_, i64>(0))?;
        assert_eq!(accounts, 0);
        Ok(())
    }
}
