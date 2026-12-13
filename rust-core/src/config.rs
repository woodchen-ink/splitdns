use anyhow::Context;
use chrono_tz::Tz;
use std::{
    env,
    path::{Path, PathBuf},
};

pub struct Config {
    pub database_path: PathBuf,
    pub timezone: Tz,
    pub client_id: String,
    pub redirect_uri: String,
    pub scope: String,
}

impl Config {
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        let setting = |key: &str, fallback: &str| {
            env::var(key)
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback.into())
        };
        Ok(Self {
            database_path: dir.join("splitdns.db"),
            timezone: setting("TZ", "Asia/Shanghai")
                .parse()
                .context("加载业务时区失败")?,
            client_id: setting("CZL_CLIENT_ID", "client_50469374"),
            redirect_uri: setting("CZL_REDIRECT_URI", "splitdns://callback"),
            scope: setting("CZL_SCOPE", "read"),
        })
    }
    pub fn now(&self) -> chrono::DateTime<Tz> {
        chrono::Utc::now().with_timezone(&self.timezone)
    }
}
