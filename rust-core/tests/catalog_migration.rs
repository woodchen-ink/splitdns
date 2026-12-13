//! Exercise the same embedded API used by the shell. No browser, provider
//! credentials, live DNS, or network connection is needed.
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use splitdns_core::App;
use tower::ServiceExt;

fn member() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let app = App::open(dir.path()).unwrap();
    app.db.lock().execute("INSERT INTO account(id,remote_id,refresh_token) VALUES(1,123,'fixture-refresh-must-not-export')",[]).unwrap();
    (dir, app)
}

async fn call(app: &App, method: &str, path: &str, body: impl Into<Body>) -> Vec<u8> {
    let response = app
        .router()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(body.into())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    to_bytes(response.into_body(), 64 << 20)
        .await
        .unwrap()
        .to_vec()
}
async fn api(app: &App, method: &str, path: &str, value: Value, code: i64) -> Value {
    let data = call(app, method, path, value.to_string()).await;
    let envelope: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(envelope["code"], code, "{}", envelope["msg"]);
    envelope["data"].clone()
}

#[test]
fn route_fk_and_interrupted_migration_preserve_ids() {
    for interrupted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("splitdns.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch("CREATE TABLE origin(id INTEGER PRIMARY KEY,name TEXT NOT NULL, kind TEXT NOT NULL, value TEXT NOT NULL);
          INSERT INTO origin VALUES(8,'old','ip','192.0.2.4');
          CREATE TABLE route(id INTEGER PRIMARY KEY,hostname_id INTEGER,line TEXT,origin_id INTEGER REFERENCES origin(id));
          INSERT INTO route VALUES(73,5,'默认',8);
          CREATE INDEX idx_route_origin_id ON route(origin_id);").unwrap();
        if interrupted {
            old.execute_batch("ALTER TABLE route RENAME TO route_legacy;")
                .unwrap()
        }
        drop(old);
        for _ in 0..2 {
            let app = App::open(dir.path()).unwrap();
            let db = app.db.lock();
            assert_eq!(
                db.query_row("SELECT origin_id FROM route WHERE id=73", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                8
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM pragma_foreign_key_list('route')",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            db.execute("INSERT INTO route(hostname_id,line,origin_id,value) VALUES(5,'电信',0,'192.0.2.10')",[]).unwrap();
        }
    }
}

#[tokio::test]
async fn crud_and_references_survive_restart() {
    let (dir, app) = member();
    let c = api(
        &app,
        "POST",
        "/api/credentials",
        json!({"name":"test","kind":"cloudflare","apiToken":"fixture-only"}),
        200,
    )
    .await;
    assert_eq!(c["hasSecret"], true);
    assert!(c.get("apiToken").is_none());
    api(
        &app,
        "POST",
        "/api/credentials",
        json!({"id":c["id"],"name":"renamed","kind":"cloudflare","apiToken":""}),
        200,
    )
    .await;
    assert_eq!(
        splitdns_core::db::credential(&app.db.lock(), c["id"].as_i64().unwrap())
            .unwrap()
            .api_token,
        "fixture-only"
    );
    let origin=api(&app,"POST","/api/origins",json!({"name":"custom","kind":"saas_custom","value":"origin.test","address":"192.0.2.1，2001:db8::1"}),200).await;
    assert_eq!(origin["sni"], "origin.test");
    api(
        &app,
        "POST",
        "/api/origins",
        json!({"name":"bad","value":"192.0.2.1,192.0.2.2"}),
        400,
    )
    .await;
    let host=api(&app,"POST","/api/hostnames",json!({"hostname":"edge.test","parentZone":"test","cfCredentialId":c["id"],"enabled":true,
        "routes":[{"line":"默认","originId":origin["id"]},{"line":"电信","kind":"ip","value":"192.0.2.1"}]}),200).await;
    let id = host["id"].as_i64().unwrap();
    let op = format!("/api/origins/{}", origin["id"]);
    let cp = format!("/api/credentials/{}", c["id"]);
    let hp = format!("/api/hostnames/{id}");
    api(&app, "DELETE", &op, json!({}), 400).await;
    api(&app, "DELETE", &cp, json!({}), 400).await;
    drop(app);
    let app = App::open(dir.path()).unwrap();
    let h = api(&app, "GET", &hp, json!({}), 200).await;
    assert_eq!(h["routes"].as_array().unwrap().len(), 2);
    let direct = api(
        &app,
        "POST",
        "/api/hostnames",
        json!({"id":id,"hostname":"edge.test","directDnspod":true,"dnspodDomain":"test",
        "cfCredentialId":9,"routes":[{"line":"默认","kind":"saas_custom","value":"new.test"}]}),
        200,
    )
    .await;
    assert_eq!(direct["cfCredentialId"], 0);
    assert_eq!(direct["routes"][0]["sni"], "new.test");
    api(&app, "DELETE", &hp, json!({}), 200).await;
    api(&app, "DELETE", &op, json!({}), 200).await;
    api(&app, "DELETE", &cp, json!({}), 200).await;
}

#[tokio::test]
async fn export_redacts_account_and_import_backs_up_uncheckpointed_data() {
    let (_dir, app) = member();
    api(
        &app,
        "POST",
        "/api/credentials",
        json!({"name":"old","kind":"cloudflare","apiToken":"platform-key"}),
        200,
    )
    .await;
    let snapshot = call(&app, "GET", "/api/export/db", Body::empty()).await;
    assert!(snapshot.starts_with(b"SQLite format 3\0"));
    assert!(!snapshot
        .windows(b"fixture-refresh-must-not-export".len())
        .any(|s| s == b"fixture-refresh-must-not-export"));
    api(
        &app,
        "POST",
        "/api/origins",
        json!({"name":"latest","value":"192.0.2.1"}),
        200,
    )
    .await;
    let invalid = call(&app, "POST", "/api/import/db", "not sqlite").await;
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid).unwrap()["code"],
        400
    );
    let data = call(&app, "POST", "/api/import/db", snapshot).await;
    let imported: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(imported["code"], 200, "{}", imported["msg"]);
    let backup = Connection::open(imported["data"]["backupPath"].as_str().unwrap()).unwrap();
    let count = |conn: &Connection, table: &str| {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(&backup, "origin"), 1);
    assert_eq!(count(&backup, "account"), 1);
    assert_eq!(count(&app.db.lock(), "origin"), 0);
    assert_eq!(count(&app.db.lock(), "account"), 0);
    assert_eq!(
        splitdns_core::db::credential(&app.db.lock(), 1)
            .unwrap()
            .api_token,
        "platform-key"
    );
}

#[test]
fn new_database_schema_is_identical_to_legacy_gorm() {
    fn schema(conn: &Connection) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT name,sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }
    let old = Connection::open_in_memory().unwrap();
    old.execute_batch(include_str!("../../migration/legacy.sql"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = App::open(dir.path()).unwrap();
    assert_eq!(schema(&old), schema(&app.db.lock()));
}

#[tokio::test]
async fn mapped_ipv6_is_aaaa_for_both_targets_and_origin_addresses() {
    let (_dir, app) = member();
    let dual = "192.0.2.1,::ffff:192.0.2.2";
    for field in ["value", "address"] {
        let mut payload = json!({"name":"oracle", "kind":"ip", "value":"192.0.2.1"});
        payload[field] = json!(dual);
        let saved = api(&app, "POST", "/api/origins", payload.clone(), 200).await;
        assert_eq!(saved[field], dual);

        for pair in [
            "2001:db8::1,::ffff:192.0.2.2",
            "::ffff:192.0.2.2,2001:db8::1",
        ] {
            payload[field] = json!(pair);
            let bytes = call(&app, "POST", "/api/origins", payload.to_string()).await;
            let actual: Value = serde_json::from_slice(&bytes).unwrap();
            let subject = if field == "value" {
                format!("落点 {pair:?}")
            } else {
                "源站 IP".to_owned()
            };
            let msg = format!("{subject} 里有两个 IPv6 地址, 每个协议族只能填一个");
            assert_eq!(actual, json!({"code":400, "msg":msg, "data":{}}));
        }
    }
}
