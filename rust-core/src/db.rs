//! The schema comes from the legacy GORM AutoMigrate output. Keep table,
//! column and index names stable so the previous desktop client can reopen it.
use crate::model::*;
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, NaiveDateTime, SecondsFormat};
use rusqlite::{Connection, OptionalExtension, Row};
use std::{collections::HashSet, path::Path, time::Duration};

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut db = Connection::open(path).context("打开数据库失败")?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;",
    )?;
    migrate(&mut db).context("自动迁移失败")?;
    Ok(db)
}

fn columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let rows = stmt.query_map([table], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let mut legacy = !columns(&tx, "route_legacy")?.is_empty();
    if !legacy
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_list('route'))",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        tx.execute_batch("ALTER TABLE route RENAME TO route_legacy;")?;
        legacy = true;
    }
    // Only additive changes. Never recreate an up-to-date table or erase unknown columns.
    for ddl in include_str!("schema.sql")
        .lines()
        .filter(|s| s.starts_with("CREATE TABLE "))
    {
        let (name, fields) = ddl["CREATE TABLE ".len()..].split_once('(').unwrap();
        let table = name.trim().trim_matches('`');
        let existing = columns(&tx, table)?;
        if existing.is_empty() {
            tx.execute_batch(ddl)?;
            continue;
        }
        ensure!(existing.contains("id"), "数据表 {table} 缺少 id");
        for field in fields.trim_end_matches(");").split(',').map(str::trim) {
            let key = field.split_whitespace().next().unwrap().trim_matches('`');
            if !existing.contains(key) {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {field}"))?;
            }
        }
    }
    if legacy {
        // A previous release may have stopped after the rename. Copy every
        // shared field (including any inline target), then recreate indexes.
        let old = columns(&tx, "route_legacy")?;
        let common = [
            "id",
            "hostname_id",
            "line",
            "origin_id",
            "kind",
            "value",
            "address",
            "sni",
        ]
        .into_iter()
        .filter(|c| old.contains(*c))
        .collect::<Vec<_>>()
        .join(",");
        tx.execute_batch(&format!("INSERT INTO route ({common}) SELECT {common} FROM route_legacy WHERE true ON CONFLICT(id) DO NOTHING; DROP TABLE route_legacy;"))?;
    }
    for ddl in include_str!("schema.sql")
        .lines()
        .filter(|s| s.starts_with("CREATE ") && !s.starts_with("CREATE TABLE "))
    {
        tx.execute_batch(ddl)?;
    }
    tx.commit()?;
    Ok(())
}

// glebarez/go-sqlite writes a space instead of T between date and time.
// Rust and Go also differ in how fractional seconds and UTC are rendered.
pub fn timestamp(raw: &str) -> String {
    if raw.is_empty() {
        return "0001-01-01T00:00:00Z".into();
    }
    let normalized = raw.replacen(' ', "T", 1);
    let dt = DateTime::parse_from_rfc3339(&normalized)
        .or_else(|_| DateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f %:z"))
        .or_else(|_| {
            NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|v| v.and_utc().fixed_offset())
        });
    let Ok(dt) = dt else { return raw.into() };
    let mut s = dt.to_rfc3339_opts(SecondsFormat::AutoSi, true);
    if let Some((_, frac)) = s.split_once('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        let len = frac[..digits].trim_end_matches('0').len();
        let start = s.len() - frac.len();
        s.replace_range(start + len..start + digits, "");
    }
    s
}

fn text(row: &Row<'_>, name: &str) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>(name)?.unwrap_or_default())
}

pub fn credential(conn: &Connection, id: i64) -> Result<Credential> {
    Ok(conn.query_row("SELECT * FROM credential WHERE id=?", [id], read_credential)?)
}
pub fn credentials(conn: &Connection) -> Result<Vec<Credential>> {
    let mut stmt = conn.prepare("SELECT * FROM credential ORDER BY kind,name")?;
    let rows = stmt.query_map([], read_credential)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub fn origin(conn: &Connection, id: i64) -> Result<Origin> {
    Ok(conn.query_row("SELECT * FROM origin WHERE id=?", [id], read_origin)?)
}
pub fn origins(conn: &Connection) -> Result<Vec<Origin>> {
    let mut stmt = conn.prepare("SELECT * FROM origin ORDER BY name")?;
    let rows = stmt.query_map([], read_origin)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub fn hostname(conn: &Connection, id: i64) -> Result<Hostname> {
    let mut h = conn
        .query_row("SELECT * FROM hostname WHERE id=?", [id], read_hostname)
        .with_context(|| format!("读取域名 {id} 失败"))?;
    let mut stmt = conn.prepare("SELECT * FROM route WHERE hostname_id=? ORDER BY line")?;
    for row in stmt.query_map([id], read_route)? {
        let mut route = row?;
        if route.origin_id != 0 {
            route.origin = conn
                .query_row(
                    "SELECT * FROM origin WHERE id=?",
                    [route.origin_id],
                    read_origin,
                )
                .optional()?;
        }
        h.routes.push(route);
    }
    Ok(h)
}
pub fn plan(conn: &Connection, id: i64) -> Result<Plan> {
    let mut p = conn.query_row("SELECT * FROM plan WHERE id=?", [id], read_plan)?;
    let mut stmt = conn.prepare("SELECT * FROM step WHERE plan_id=? ORDER BY seq")?;
    p.steps = stmt
        .query_map([id], read_step)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(p)
}
fn read_credential(r: &Row<'_>) -> rusqlite::Result<Credential> {
    Ok(Credential {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        created_at: timestamp(&text(r, "created_at")?),
        updated_at: timestamp(&text(r, "updated_at")?),
        kind: text(r, "kind")?,
        name: text(r, "name")?,
        api_token: text(r, "api_token")?,
        secret_id: text(r, "secret_id")?,
        secret_key: text(r, "secret_key")?,
        has_secret: !text(r, "api_token")?.is_empty() || !text(r, "secret_key")?.is_empty(),
    })
}
fn read_origin(r: &Row<'_>) -> rusqlite::Result<Origin> {
    Ok(Origin {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        created_at: timestamp(&text(r, "created_at")?),
        updated_at: timestamp(&text(r, "updated_at")?),
        name: text(r, "name")?,
        kind: text(r, "kind")?,
        value: text(r, "value")?,
        address: text(r, "address")?,
        sni: text(r, "sni")?,
        note: text(r, "note")?,
    })
}
fn read_hostname(r: &Row<'_>) -> rusqlite::Result<Hostname> {
    Ok(Hostname {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        created_at: timestamp(&text(r, "created_at")?),
        updated_at: timestamp(&text(r, "updated_at")?),
        hostname: text(r, "hostname")?,
        parent_zone: text(r, "parent_zone")?,
        saas_zone: text(r, "saas_zone")?,
        dnspod_domain: text(r, "dnspod_domain")?,
        cf_credential_id: r
            .get::<_, Option<i64>>("cf_credential_id")?
            .unwrap_or_default(),
        saas_credential_id: r
            .get::<_, Option<i64>>("saas_credential_id")?
            .unwrap_or_default(),
        dnspod_credential_id: r
            .get::<_, Option<i64>>("dnspod_credential_id")?
            .unwrap_or_default(),
        enabled: r.get::<_, Option<bool>>("enabled")?.unwrap_or_default(),
        note: text(r, "note")?,
        routes: Default::default(),
    })
}
fn read_route(r: &Row<'_>) -> rusqlite::Result<Route> {
    Ok(Route {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        hostname_id: r.get::<_, Option<i64>>("hostname_id")?.unwrap_or_default(),
        line: text(r, "line")?,
        origin_id: r.get::<_, Option<i64>>("origin_id")?.unwrap_or_default(),
        kind: text(r, "kind")?,
        value: text(r, "value")?,
        address: text(r, "address")?,
        sni: text(r, "sni")?,
        origin: Default::default(),
    })
}
fn read_plan(r: &Row<'_>) -> rusqlite::Result<Plan> {
    Ok(Plan {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        created_at: timestamp(&text(r, "created_at")?),
        updated_at: timestamp(&text(r, "updated_at")?),
        hostname_id: r.get::<_, Option<i64>>("hostname_id")?.unwrap_or_default(),
        kind: text(r, "kind")?,
        status: text(r, "status")?,
        steps: Default::default(),
    })
}
fn read_step(r: &Row<'_>) -> rusqlite::Result<Step> {
    Ok(Step {
        id: r.get::<_, Option<i64>>("id")?.unwrap_or_default(),
        plan_id: r.get::<_, Option<i64>>("plan_id")?.unwrap_or_default(),
        seq: r.get::<_, Option<i64>>("seq")?.unwrap_or_default(),
        key: text(r, "key")?,
        title: text(r, "title")?,
        instruction: text(r, "instruction")?,
        mode: text(r, "mode")?,
        status: text(r, "status")?,
        eta_seconds: r.get::<_, Option<i64>>("eta_seconds")?.unwrap_or_default(),
        started_at: r
            .get::<_, Option<String>>("started_at")?
            .map(|v| timestamp(&v)),
        done_at: r
            .get::<_, Option<String>>("done_at")?
            .map(|v| timestamp(&v)),
        last_checked_at: r
            .get::<_, Option<String>>("last_checked_at")?
            .map(|v| timestamp(&v)),
        last_error: text(r, "last_error")?,
        verifiable: r.get::<_, Option<bool>>("verifiable")?.unwrap_or_default(),
    })
}
