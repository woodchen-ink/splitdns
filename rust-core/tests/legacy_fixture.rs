use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use splitdns_core::App;
use std::collections::BTreeMap;
use std::path::Path;
use tempfile::tempdir;
use tower::ServiceExt;

const LEGACY_SQL: &str = include_str!("../../migration/legacy.sql");
const LEGACY_API: &str = include_str!("../../migration/legacy-api.json");

#[derive(Deserialize)]
struct Case {
    scenario: String,
    method: String,
    path: String,
    status: u16,
    body: Value,
}

fn tables(db_path: &Path) -> BTreeMap<String, Vec<Vec<rusqlite::types::Value>>> {
    let connection = Connection::open(db_path).unwrap();
    let mut snapshot = BTreeMap::new();
    for table in [
        "account",
        "credential",
        "origin",
        "hostname",
        "route",
        "plan",
        "step",
    ] {
        let mut query = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY id"))
            .unwrap();
        let columns = query.column_count();
        let rows = query
            .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        snapshot.insert(table.to_owned(), rows);
    }
    snapshot
}

#[tokio::test]
async fn original_sqlite_rows_and_offline_api_survive_rust_upgrade() {
    let logged_out = tempdir().unwrap();
    let logged_in = tempdir().unwrap();
    let db = logged_in.path().join("splitdns.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch(LEGACY_SQL)
        .unwrap();
    let before = tables(&db);

    let guest = App::open(logged_out.path()).unwrap().router();
    let member = App::open(logged_in.path()).unwrap().router();
    let mut failures = Vec::new();
    for c in serde_json::from_str::<Vec<Case>>(LEGACY_API).unwrap() {
        let router = match c.scenario.as_str() {
            "logged-out" => &guest,
            "logged-in" => &member,
            other => panic!("unrecognized scenario: {other}"),
        };
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(c.method.as_str())
                    .uri(&c.path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let actual_status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        let actual: Result<Value, _> = serde_json::from_slice(&bytes);
        if actual_status != c.status || actual.as_ref().ok() != Some(&c.body) {
            failures.push(format!(
                "{} {} => HTTP {actual_status} {actual:?}\nexpected HTTP {} {}",
                c.scenario, c.path, c.status, c.body
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "legacy API differences:\n{}",
        failures.join("\n\n")
    );
    let after = tables(&db);
    for (name, original_rows) in &before {
        // Do not emit the row contents on mismatch; this includes credential columns.
        assert!(
            after.get(name) == Some(original_rows),
            "legacy {name} rows changed"
        );
    }
}
