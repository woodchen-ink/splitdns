//! Credential, origin and hostname CRUD. Network discovery and validation
//! must finish before taking the SQLite lock for a write transaction.
use crate::{
    db, discover,
    http::{fail, ok, ok_msg},
    model::{Credential, Hostname, Origin},
    App,
};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    response::Response,
    routing::{delete, get},
    Router,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, net::IpAddr};

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/credentials", get(credentials).post(save_credential))
        .route("/api/credentials/{id}", delete(delete_credential))
        .route("/api/origins", get(origins).post(save_origin))
        .route("/api/origins/{id}", delete(delete_origin))
        .route("/api/hostnames", get(hostnames).post(save_hostname))
        .route("/api/hostnames/{id}", get(hostname).delete(delete_hostname))
}

fn result<T: Serialize>(value: Result<T>, code: i32) -> Response {
    match value {
        Ok(v) => ok(v),
        Err(e) => fail(code, format!("{e:#}")),
    }
}

fn with_id(id: String, code: i32, action: impl FnOnce(i64) -> Result<Response>) -> Response {
    let Some(id) = id.parse::<i64>().ok().filter(|&i| i > 0) else {
        return fail(400, "无效的 id");
    };
    action(id).unwrap_or_else(|e| fail(code, format!("{e:#}")))
}

async fn credentials(State(app): State<App>) -> Response {
    result(db::credentials(&app.db.lock()), 500)
}

async fn save_credential(State(app): State<App>, bytes: Bytes) -> Response {
    result(
        (|| {
            let mut c: Credential = serde_json::from_slice(&bytes).context("请求体格式错误")?;
            ensure!(c.id >= 0, "无效的 id");
            ensure!(
                !c.name.is_empty() && !c.kind.is_empty(),
                "凭据的名称和平台都不能为空"
            );
            let db = app.db.lock();
            let now = app.config.now().to_rfc3339();
            if c.id != 0 {
                let old = db::credential(&db, c.id).context("读取原凭据失败")?;
                if c.api_token.is_empty() {
                    c.api_token = old.api_token;
                }
                if c.secret_id.is_empty() {
                    c.secret_id = old.secret_id;
                }
                if c.secret_key.is_empty() {
                    c.secret_key = old.secret_key;
                }
                db.execute("UPDATE credential SET updated_at=?,kind=?,name=?,api_token=?,secret_id=?,secret_key=? WHERE id=?",params![now,c.kind,c.name,c.api_token,c.secret_id,c.secret_key,c.id])?;
            } else {
                db.execute("INSERT INTO credential(created_at,updated_at,kind,name,api_token,secret_id,secret_key) VALUES (?1,?1,?2,?3,?4,?5,?6)",params![now,c.kind,c.name,c.api_token,c.secret_id,c.secret_key])?;
                c.id = db.last_insert_rowid();
            }
            db::credential(&db, c.id)
        })(),
        400,
    )
}

async fn delete_credential(State(app): State<App>, Path(id): Path<String>) -> Response {
    with_id(id, 400, |id| {
        let db = app.db.lock();
        let count:i64=db.query_row("SELECT count(*) FROM hostname WHERE cf_credential_id=?1 OR saas_credential_id=?1 OR dnspod_credential_id=?1",[id],|r|r.get(0))?;
        ensure!(
            count == 0,
            "该凭据还被 {count} 个域名使用, 先改掉那些域名再删"
        );
        db.execute("DELETE FROM credential WHERE id=?", [id])?;
        Ok(ok_msg((), "已删除"))
    })
}

fn validate(value: &str, address: &str) -> Result<()> {
    for (raw, is_address) in [(value, false), (address, true)] {
        let values: Vec<_> = raw
            .split([',', '，', ';', ' ', '\t', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !is_address && values.len() <= 1 {
            continue;
        }
        let mut seen = [false; 2];
        for s in values {
            let Ok(ip) = s.parse::<IpAddr>() else {
                if is_address {
                    bail!("源站 IP 一栏里的 {s} 不是 IP 地址")
                }
                bail!("落点 {raw:?} 里的 {s} 不是 IP: 填多个值只用于双栈 (一个 IPv4 + 一个 IPv6), CNAME 落点只能单独一个")
            };
            // Keep IPv4-mapped IPv6 as AAAA, like Go netip.Is4 and engine::record_type.
            let v6 = ip.is_ipv6();
            let family = if v6 { "IPv6" } else { "IPv4" };
            if seen[v6 as usize] {
                if is_address {
                    bail!("源站 IP 里有两个 {family} 地址, 每个协议族只能填一个")
                }
                bail!("落点 {raw:?} 里有两个 {family} 地址, 每个协议族只能填一个")
            }
            seen[v6 as usize] = true;
        }
    }
    Ok(())
}

fn fill_sni(kind: &str, value: &str, sni: &mut String) {
    if kind == "saas_custom" && sni.is_empty() {
        *sni = value.to_owned()
    }
}

async fn origins(State(app): State<App>) -> Response {
    result(db::origins(&app.db.lock()), 500)
}
async fn save_origin(State(app): State<App>, bytes: Bytes) -> Response {
    result(
        (|| {
            let mut o: Origin = serde_json::from_slice(&bytes).context("请求体格式错误")?;
            ensure!(o.id >= 0, "无效的 id");
            ensure!(
                !o.name.is_empty() && !o.value.is_empty(),
                "回源的名称和落点值都不能为空"
            );
            validate(&o.value, &o.address)?;
            fill_sni(&o.kind, &o.value, &mut o.sni);
            let db = app.db.lock();
            let now = app.config.now().to_rfc3339();
            let id=db.query_row("INSERT INTO origin(id,created_at,updated_at,name,kind,value,address,sni,note)
            VALUES (nullif(?1,0),?2,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at,name=excluded.name,kind=excluded.kind,
            value=excluded.value,address=excluded.address,sni=excluded.sni,note=excluded.note RETURNING id",
            params![o.id,now,o.name,o.kind,o.value,o.address,o.sni,o.note],|r|r.get(0))?;
            db::origin(&db, id)
        })(),
        400,
    )
}
async fn delete_origin(State(app): State<App>, Path(id): Path<String>) -> Response {
    with_id(id, 400, |id| {
        let db = app.db.lock();
        let count: i64 =
            db.query_row("SELECT count(*) FROM route WHERE origin_id=?", [id], |r| {
                r.get(0)
            })?;
        ensure!(
            count == 0,
            "该回源还被 {count} 条线路使用, 先改掉那些线路再删"
        );
        db.execute("DELETE FROM origin WHERE id=?", [id])?;
        Ok(ok_msg((), "已删除"))
    })
}

#[derive(Deserialize)]
struct HostInput {
    #[serde(flatten)]
    h: Hostname,
    #[serde(rename = "directDnspod", default)]
    direct: bool,
}

fn store_hostname(app: &App, mut h: Hostname, direct: bool) -> Result<Hostname> {
    ensure!(
        h.id >= 0
            && h.cf_credential_id >= 0
            && h.saas_credential_id >= 0
            && h.dnspod_credential_id >= 0
            && h.routes.iter().all(|r| r.origin_id >= 0),
        "无效的 id"
    );
    discover::fill_hostname(app, &mut h, direct)?;
    let normalize = |name: &str| name.trim().trim_end_matches('.').to_lowercase();
    let zone = normalize(&h.saas_zone);
    let fqdn = normalize(&h.hostname);
    ensure!(
        zone.is_empty() || !(fqdn == zone || fqdn.ends_with(&format!(".{zone}"))),
        "SaaS 区 {} 管辖着 {} —— 自定义主机名不能是 SaaS 区自己的子域",
        h.saas_zone,
        h.hostname
    );
    for r in &mut h.routes {
        if r.origin_id == 0 {
            validate(&r.value, &r.address).with_context(|| format!("线路「{}」", r.line))?;
            fill_sni(&r.kind, &r.value, &mut r.sni);
        }
    }
    let mut conn = app.db.lock();
    let tx = conn.transaction()?;
    let now = app.config.now().to_rfc3339();
    let id:i64=tx.query_row("INSERT INTO hostname(id,created_at,updated_at,hostname,parent_zone,saas_zone,dnspod_domain,cf_credential_id,saas_credential_id,dnspod_credential_id,enabled,note)
        VALUES (nullif(?1,0),?2,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
        ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at,hostname=excluded.hostname,parent_zone=excluded.parent_zone,
        saas_zone=excluded.saas_zone,dnspod_domain=excluded.dnspod_domain,cf_credential_id=excluded.cf_credential_id,
        saas_credential_id=excluded.saas_credential_id,dnspod_credential_id=excluded.dnspod_credential_id,enabled=excluded.enabled,note=excluded.note RETURNING id",
        params![h.id,now,h.hostname,h.parent_zone,h.saas_zone,h.dnspod_domain,h.cf_credential_id,h.saas_credential_id,h.dnspod_credential_id,h.enabled,h.note],|r|r.get(0))?;
    tx.execute("DELETE FROM route WHERE hostname_id=?", [id])?;
    for r in &h.routes {
        tx.execute("INSERT INTO route(hostname_id,line,origin_id,kind,value,address,sni) VALUES(?,?,?,?,?,?,?)",
            params![id,r.line,r.origin_id,r.kind,r.value,r.address,r.sni])?;
    }
    let saved = db::hostname(&tx, id)?;
    tx.commit()?;
    Ok(saved)
}

async fn save_hostname(State(app): State<App>, bytes: Bytes) -> Response {
    let HostInput { h, direct } = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(e) => return fail(400, format!("请求体格式错误: {e}")),
    };
    if h.hostname.is_empty() {
        return fail(400, "访问域名不能为空");
    }
    match tokio::task::spawn_blocking(move || store_hostname(&app, h, direct)).await {
        Ok(v) => result(v, 500),
        Err(e) => fail(500, e.to_string()),
    }
}
async fn hostname(State(app): State<App>, Path(id): Path<String>) -> Response {
    with_id(id, 404, |id| Ok(ok(db::hostname(&app.db.lock(), id)?)))
}
async fn delete_hostname(State(app): State<App>, Path(id): Path<String>) -> Response {
    with_id(id, 500, |id| {
        let mut db = app.db.lock();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM route WHERE hostname_id=?", [id])?;
        tx.execute(
            "DELETE FROM step WHERE plan_id IN (SELECT id FROM plan WHERE hostname_id=?)",
            [id],
        )?;
        tx.execute("DELETE FROM plan WHERE hostname_id=?", [id])?;
        tx.execute("DELETE FROM hostname WHERE id=?", [id])?;
        tx.commit()?;
        Ok(ok_msg((), "已删除"))
    })
}

// Prefer a running plan to a completed one, then the newest within its kind.
fn progress(db: &Connection, id: i64) -> Result<Value> {
    let mut plans = db.prepare(
        "SELECT id FROM plan WHERE hostname_id=? ORDER BY status='running' DESC, id DESC",
    )?;
    let mut by_kind = HashMap::new();
    for row in plans.query_map([id], |r| r.get(0))? {
        let p = db::plan(db, row?)?;
        let kind = if p.kind.is_empty() { "setup" } else { &p.kind };
        by_kind.entry(kind.to_owned()).or_insert_with(||json!({
            "planId":p.id,"kind":kind,"status":p.status,"total":p.steps.len(),
            "done":p.steps.iter().filter(|s|s.status=="done").count(),
            "skipped":p.steps.iter().filter(|s|s.status=="skipped").count(),
            "current":p.steps.iter().find(|s|s.status!="done"&&s.status!="skipped").map(|s|s.title.as_str()).unwrap_or_default()
        }));
    }
    let mut items: Vec<_> = by_kind.into_values().collect();
    items.sort_by_key(|v| v["planId"].as_i64());
    Ok(if items.is_empty() {
        Value::Null
    } else {
        Value::Array(items)
    })
}

async fn hostnames(State(app): State<App>, Query(q): Query<HashMap<String, String>>) -> Response {
    result(
        (|| {
            let db = app.db.lock();
            let keyword = q.get("keyword").map(String::as_str).unwrap_or_default();
            let like = format!("%{keyword}%");
            let number = |key: &str| q.get(key).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let offset = number("offset").max(0);
            let limit = match number("limit") {
                v @ 1..=200 => v,
                _ => 50,
            };
            let filter =
                "FROM hostname WHERE hostname LIKE ?1 OR parent_zone LIKE ?1 OR note LIKE ?1";
            let total: i64 =
                db.query_row(&format!("SELECT count(*) {filter}"), [&like], |r| r.get(0))?;
            let mut stmt = db.prepare(&format!(
                "SELECT id {filter} ORDER BY hostname LIMIT ?2 OFFSET ?3"
            ))?;
            let mut list = Vec::new();
            for row in stmt.query_map(params![like, limit, offset], |r| r.get(0))? {
                let id = row?;
                let mut item = json!(db::hostname(&db, id)?);
                item["plans"] = progress(&db, id)?;
                list.push(item);
            }
            Ok(json!({"total":total,"list":list}))
        })(),
        500,
    )
}
