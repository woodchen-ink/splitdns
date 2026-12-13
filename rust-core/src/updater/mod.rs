//! The API owns the update state. Only the desktop shell knows how to replace
//! itself; it never receives a path until both signature and digest match.
mod release;
#[cfg(test)]
mod tests;

use crate::{
    http::{fail, ok, ok_msg},
    App,
};
use anyhow::{anyhow, Result};
use axum::{
    extract::State,
    response::Response,
    routing::{get, post},
    Router,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use release::{public_key, Options, Release};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub trait Installer: Send + Sync + 'static {
    /// Empty for platforms that only support opening the release page.
    fn asset_name(&self, tag: &str) -> String;
    fn manual_reason(&self) -> String {
        String::new()
    }
    fn apply(&self, file: &Path) -> Result<Outcome>;
}

pub enum Outcome {
    Installed,
    Manual(String),
}

#[derive(Default, Clone)]
pub struct Updater(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    options: Option<Arc<Options>>,
    status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Disabled,
    Idle,
    Checking,
    Available,
    Downloading,
    Installing,
    Manual,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    state: Phase,
    current_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    disabled_reason: String,
    latest: Option<Release>,
    can_auto_install: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    manual_reason: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    notice: String,
    received: u64,
    total: u64,
    checked_at: Option<DateTime<Utc>>,
    error: String,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: Phase::Disabled,
            current_version: String::new(),
            disabled_reason: "更新功能未启用".into(),
            latest: None,
            can_auto_install: false,
            manual_reason: String::new(),
            notice: String::new(),
            received: 0,
            total: 0,
            checked_at: None,
            error: String::new(),
        }
    }
}

impl Updater {
    /// Call once from the desktop runtime. Headless mode stays disabled.
    pub fn start(
        &self,
        version: &str,
        key: &str,
        download_dir: PathBuf,
        installer: Arc<dyn Installer>,
    ) {
        let mut inner = self.0.lock();
        if inner.options.is_some() {
            return;
        }
        let st = &mut inner.status;
        st.current_version = version.into();
        st.manual_reason = installer.manual_reason();
        if release::version(version).is_none() {
            st.disabled_reason = "本地构建版本不检查更新".into();
            return;
        }
        let Some(key) = public_key(key) else {
            st.disabled_reason = "这个包没有内置更新签名公钥, 请到 GitHub 手动下载新版本".into();
            return;
        };
        let Ok(client) = reqwest::Client::builder()
            .user_agent("splitdns-updater")
            .https_only(true)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
        else {
            st.disabled_reason = "无法初始化更新客户端".into();
            return;
        };
        st.state = Phase::Idle;
        st.disabled_reason.clear();
        inner.options = Some(Arc::new(Options {
            client,
            key,
            download_dir,
            installer,
        }));
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            loop {
                let Some(inner) = weak.upgrade() else { break };
                if let Err(err) = Updater(inner).check(release::LATEST).await {
                    tracing::warn!(err = format!("{err:#}"), "检查更新失败");
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    fn status(&self) -> Status {
        self.0.lock().status.clone()
    }

    async fn check(&self, endpoint: &str) -> Result<()> {
        let (opts, prev) = {
            let mut inner = self.0.lock();
            let prev = inner.status.state;
            if !matches!(prev, Phase::Idle | Phase::Available | Phase::Manual) {
                return Ok(());
            }
            let opts = inner
                .options
                .clone()
                .ok_or_else(|| anyhow!("更新功能未启用"))?;
            inner.status.state = Phase::Checking;
            (opts, prev)
        };
        let result = opts.latest(endpoint).await;
        let mut inner = self.0.lock();
        let st = &mut inner.status;
        st.checked_at = Some(Utc::now());
        let rel = match result {
            Ok(rel) => rel,
            Err(err) => {
                // Transient errors must not discard the previous offer.
                st.state = prev;
                st.error = format!("{err:#}");
                return Err(err);
            }
        };
        st.error.clear();
        st.notice.clear();
        if rel.newer_than(&st.current_version) {
            st.state = Phase::Available;
            st.can_auto_install = rel.package(&opts).is_some();
            st.latest = Some(rel);
        } else {
            st.state = Phase::Idle;
            st.can_auto_install = false;
            st.latest = None;
        }
        Ok(())
    }

    fn install(&self) -> Result<()> {
        let mut inner = self.0.lock();
        if matches!(inner.status.state, Phase::Downloading | Phase::Installing) {
            return Ok(());
        }
        let no_update = || anyhow!("没有可自动安装的新版本");
        let opts = inner.options.clone().ok_or_else(no_update)?;
        let st = &mut inner.status;
        if !matches!(st.state, Phase::Available | Phase::Manual) || !st.can_auto_install {
            return Err(no_update());
        }
        let rel = st
            .latest
            .clone()
            .filter(|rel| rel.newer_than(&st.current_version))
            .ok_or_else(no_update)?;
        st.total = rel.package(&opts).ok_or_else(no_update)?.size;
        st.state = Phase::Downloading;
        st.received = 0;
        st.error.clear();
        st.notice.clear();
        let updater = self.clone();
        tokio::spawn(async move {
            let result = updater.run_install(opts, rel).await;
            let mut inner = updater.0.lock();
            let st = &mut inner.status;
            match result {
                Ok(Outcome::Installed) => {} // The shell restarts us.
                Ok(Outcome::Manual(hint)) => {
                    tracing::info!("新版本已交给用户手动替换");
                    st.state = Phase::Manual;
                    st.notice = hint;
                }
                Err(err) => {
                    tracing::error!(err = format!("{err:#}"), "自动更新失败");
                    st.state = Phase::Available;
                    st.error = format!("{err:#}");
                }
            }
        });
        Ok(())
    }

    async fn run_install(&self, opts: Arc<Options>, rel: Release) -> Result<Outcome> {
        let path = opts
            .download(&rel, |received, total| {
                let mut inner = self.0.lock();
                inner.status.received = received;
                if let Some(n) = total.filter(|n| *n > 0) {
                    inner.status.total = n;
                }
            })
            .await?;
        tracing::info!(version = rel.tag, "新版本校验通过, 开始安装");
        self.0.lock().status.state = Phase::Installing;
        tokio::task::spawn_blocking(move || opts.installer.apply(&path)).await?
    }
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/update", get(status))
        .route("/api/update/check", post(check))
        .route("/api/update/install", post(install))
}

async fn status(State(app): State<App>) -> Response {
    ok(app.updater.status())
}

async fn check(State(app): State<App>) -> Response {
    // Detach from the HTTP request so a disconnected webview can't strand "checking".
    let updater = app.updater.clone();
    let result = tokio::spawn(async move { updater.check(release::LATEST).await }).await;
    if let Err(err) = result.map_err(anyhow::Error::from).and_then(|r| r) {
        return fail(502, format!("检查更新失败: {err:#}"));
    }
    let st = app.updater.status();
    let msg = match &st.latest {
        Some(rel) if st.state == Phase::Available => format!("发现新版本 {}", rel.tag),
        _ => "已是最新版本".into(),
    };
    ok_msg(st, msg)
}

async fn install(State(app): State<App>) -> Response {
    match app.updater.install() {
        Ok(()) => ok_msg(app.updater.status(), "开始下载新版本"),
        Err(err) => fail(400, err.to_string()),
    }
}
