//! Embedded API: a request handler, not a listening HTTP server.
use axum::{middleware, routing::get, Router};
use parking_lot::Mutex;
use rusqlite::Connection;
use std::{path::Path, sync::Arc};

pub mod account;
mod backup;
mod catalog;
pub mod config;
pub mod db;
pub mod discover;
mod dns;
pub mod engine;
pub mod http;
pub mod model;
pub mod providers;
pub mod updater;

#[derive(Clone)]
pub struct App {
    pub config: Arc<config::Config>,
    pub db: Arc<Mutex<Connection>>,
    pub account: Arc<account::Account>,
    pub updater: updater::Updater,
}

impl App {
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let config = config::Config::new(data_dir)?;
        let db = db::open(&config.database_path)?;
        Ok(Self {
            config: Arc::new(config),
            db: Arc::new(Mutex::new(db)),
            account: Arc::new(account::Account::default()),
            updater: Default::default(),
        })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route(
                "/api/healthz",
                get(|| async { http::ok(serde_json::json!({"status":"ok"})) }),
            )
            .merge(account::routes())
            .merge(backup::routes())
            .merge(catalog::routes())
            .merge(discover::routes())
            .merge(engine::routes())
            .merge(updater::routes())
            .fallback(|| async {
                (
                    axum::http::StatusCode::NOT_FOUND,
                    http::fail(404, "接口不存在"),
                )
            })
            .layer(middleware::from_fn_with_state(self.clone(), account::gate))
            .with_state(self.clone())
    }
}
