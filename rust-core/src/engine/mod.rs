//! DNS orchestration. All network I/O runs off the async runtime and outside DB locks.
use crate::{
    db,
    discover::{cloudflare_client, dnspod_client, ensure_origin_record},
    http::{fail, ok, ok_msg},
    model::{Hostname, Origin, Route, Step},
    providers::{cloudflare as cf, dnspod as dp},
    App,
};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path, State},
    response::Response,
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
mod apply;
mod check;
mod inspect;
mod plan;
mod records;
mod teardown;
use check::*;
use inspect::*;
use records::*;

fn now(app: &App) -> String {
    chrono::Utc::now()
        .with_timezone(&app.config.timezone)
        .to_rfc3339()
}
fn zone(h: &Hostname) -> &str {
    h.dnspod_zone()
}
fn delegated(h: &Hostname) -> bool {
    h.delegated()
}
fn saas_id(h: &Hostname) -> i64 {
    h.saas_credential()
}
fn target(r: &Route) -> Option<Origin> {
    r.target()
}
fn custom(h: &Hostname) -> Option<Origin> {
    h.routes
        .iter()
        .filter_map(target)
        .find(|o| o.kind == "saas_custom")
}
fn fallback(h: &Hostname) -> Option<Origin> {
    h.routes
        .iter()
        .filter(|r| r.line == "默认")
        .chain(&h.routes)
        .filter_map(target)
        .find(|o| o.kind == "saas_fallback")
}
fn shown(s: &str) -> &str {
    if s.is_empty() {
        "(空)"
    } else {
        s
    }
}
fn saas(app: &App, h: &Hostname) -> Result<(cf::Client, String)> {
    ensure!(!h.saas_zone.is_empty(), "这个域名没有配置 SaaS 区");
    let c = cloudflare_client(app, saas_id(h))?;
    let z = c.zone_id_by_name(&h.saas_zone)?;
    Ok((c, z))
}
fn parent(app: &App, h: &Hostname) -> Result<(cf::Client, String)> {
    ensure!(delegated(h), "直托模式没有父区");
    let c = cloudflare_client(app, h.cf_credential_id)?;
    let z = c.zone_id_by_name(&h.parent_zone)?;
    Ok((c, z))
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Request {
    step_id: i64,
    kind: String,
    action: String,
    confirm: bool,
}

async fn run(f: impl FnOnce() -> Result<Response> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => fail(
            if e.is::<apply::Confirmation>() {
                4090
            } else {
                500
            },
            format!("{e:#}"),
        ),
        Err(e) => fail(500, e.to_string()),
    }
}
async fn inspect_hostname(State(app): State<App>, Path(id): Path<i64>) -> Response {
    run(move || {
        let h = db::hostname(&app.db.lock(), id)?;
        Ok(ok(inspect(&app, &h)))
    })
    .await
}
async fn create_plan(State(app): State<App>, Path(host): Path<i64>, body: Bytes) -> Response {
    run(move || {
        let req = serde_json::from_slice::<Request>(&body).unwrap_or_default();
        let id = plan::create(&app, host, &req.kind)?;
        Ok(ok(plan::refresh(&app, id)?))
    })
    .await
}
async fn get_plan(State(app): State<App>, Path(id): Path<i64>) -> Response {
    run(move || Ok(ok(plan::refresh(&app, id)?))).await
}
async fn mark_step(State(app): State<App>, Path(id): Path<i64>, body: Bytes) -> Response {
    run(move || {
        let req = match serde_json::from_slice::<Request>(&body) {
            Ok(req) => req,
            Err(e) => return Ok(fail(400, format!("请求体格式错误: {e}"))),
        };
        if !matches!(req.action.as_str(), "started" | "done" | "skip" | "reset") {
            return Ok(fail(400, "action 只能是 started / done / skip / reset"));
        }
        plan::mark(&app, id, &req)?;
        Ok(ok(plan::refresh(&app, id)?))
    })
    .await
}
async fn apply_step(State(app): State<App>, Path(id): Path<i64>, body: Bytes) -> Response {
    run(move || {
        let req = match serde_json::from_slice::<Request>(&body) {
            Ok(req) => req,
            Err(e) => return Ok(fail(400, format!("请求体格式错误: {e}"))),
        };
        let msg = apply::apply(&app, id, &req)?;
        Ok(ok_msg(plan::refresh(&app, id)?, msg))
    })
    .await
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/hostnames/{id}/inspect", post(inspect_hostname))
        .route("/api/hostnames/{id}/plan", post(create_plan))
        .route("/api/plans/{id}", get(get_plan))
        .route("/api/plans/{id}/mark", post(mark_step))
        .route("/api/plans/{id}/apply", post(apply_step))
}
