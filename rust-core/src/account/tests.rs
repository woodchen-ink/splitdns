use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Uri},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify};
use tower::ServiceExt;

fn fixture() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let app = App::open(dir.path()).unwrap();
    (dir, app)
}

fn param(url: &Url, key: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == key)
        .unwrap()
        .1
        .into_owned()
}

fn callback_url(url: &Url) -> String {
    format!(
        "splitdns://callback?state={}&code=sample",
        param(url, "state")
    )
}

fn legacy(app: &App) {
    app.db.lock().execute("INSERT INTO account (id,remote_id,username,access_token,refresh_token,scope,logged_in_at,expires_at)
        VALUES(1,7,'wood','old-access','old-refresh','read','2024-09-02 16:00:00.123456789+08:00','2024-09-02 17:00:00+08:00')",[]).unwrap();
}

#[derive(Default)]
struct Mock {
    calls: Mutex<Vec<(String, HeaderMap, String)>>,
    received: Notify,
    proceed: Notify,
}

async fn mock(app: &mut App, replies: Vec<(u16, &'static str)>, pause_first: bool) -> Arc<Mock> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    Arc::get_mut(&mut app.account).unwrap().client.base =
        format!("http://{}", listener.local_addr().unwrap());
    let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
    let shared = Arc::new(Mock::default());
    let handler = {
        let shared = shared.clone();
        move |uri: Uri, headers: HeaderMap, body: String| {
            let shared = shared.clone();
            let replies = replies.clone();
            async move {
                shared
                    .calls
                    .lock()
                    .push((uri.path().to_owned(), headers, body));
                shared.received.notify_one();
                if pause_first && shared.calls.lock().len() == 1 {
                    shared.proceed.notified().await;
                }
                let (code, body) = replies
                    .lock()
                    .pop_front()
                    .unwrap_or((500, "unexpected request"));
                (StatusCode::from_u16(code).unwrap(), body)
            }
        }
    };
    tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap();
    });
    shared
}

async fn request(app: &App, method: &str, uri: &str, data: Value) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(data.to_string()))
        .unwrap();
    let response = app.router().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn waiting_through_exchange_replay_rejected_and_unknown_fields_ignored() {
    let (_dir, mut app) = fixture();
    let server = mock(&mut app,vec![
        (200,r#"{"access_token":"mock-access","refresh_token":"mock-refresh","scope":"read"}"#),
        (200,r#"{"id":7,"username":"wood","nickname":"Wood","avatar":null,"groups":["admin","dev"],"upstreams":[{"provider_data":{"k":"v"}}]}"#)
    ],true).await;
    let url = flow::start(&app).unwrap();
    assert_eq!(param(&url, "code_challenge_method"), "S256");
    assert_eq!(param(&url, "state").len(), 22);
    let before = load(&app).await.unwrap();
    assert_eq!(before["waiting"], true);
    assert_eq!(before["exchanging"], false);
    let callback = callback_url(&url);
    let task = {
        let app = app.clone();
        let callback = callback.clone();
        tokio::spawn(async move { flow::complete(&app, &callback).await })
    };
    tokio::time::timeout(Duration::from_secs(3), server.received.notified())
        .await
        .unwrap();
    let during = load(&app).await.unwrap();
    assert_eq!(during["waiting"], true);
    assert_eq!(during["exchanging"], true);
    assert!(flow::complete(&app, &callback).await.is_err());
    server.proceed.notify_one();
    task.await.unwrap().unwrap();
    let after = load(&app).await.unwrap();
    assert_eq!(after["waiting"], false);
    assert_eq!(after["loginError"], "");
    assert_eq!(after["status"], "active");
    assert_eq!(after["user"]["remoteId"], 7);
    assert_eq!(after["user"]["nickname"], "Wood");
    assert!(!after.to_string().contains("mock-"));
    let calls = server.calls.lock();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "/api/oauth2/token");
    assert_eq!(
        calls[0].1["content-type"],
        "application/x-www-form-urlencoded"
    );
    let form: HashMap<_, _> = url::form_urlencoded::parse(calls[0].2.as_bytes()).collect();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "sample");
    assert_eq!(form["redirect_uri"], app.config.redirect_uri);
    assert_eq!(form["code_verifier"].len(), 43);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
        param(&url, "code_challenge")
    );
    assert_eq!(calls[1].0, "/api/oauth2/userinfo");
    assert_eq!(calls[1].1["authorization"], "Bearer mock-access");
}

#[tokio::test]
async fn cold_start_stale_callback_and_denial() {
    let (_dir, app) = fixture();
    assert!(
        flow::complete(&app, "splitdns://callback?state=old&code=old")
            .await
            .is_err()
    );
    assert_ne!(load(&app).await.unwrap()["loginError"], "");
    let stale = flow::start(&app).unwrap();
    let new = flow::start(&app).unwrap();
    assert_ne!(param(&stale, "state"), param(&new, "state"));
    assert!(flow::complete(&app, &callback_url(&stale)).await.is_err());
    assert_eq!(load(&app).await.unwrap()["waiting"], true);
    let denial = format!(
        "splitdns://callback?state={}&error=access_denied",
        param(&new, "state")
    );
    assert!(flow::complete(&app, &denial).await.is_err());
    let state = load(&app).await.unwrap();
    assert_eq!(state["waiting"], false);
    assert!(state["loginError"].as_str().unwrap().contains("权限"));
}

#[tokio::test]
async fn cancellation_finishes_with_reason() {
    let (_dir, mut app) = fixture();
    let server = mock(&mut app, vec![(500, "ignored")], true).await;
    let callback = callback_url(&flow::start(&app).unwrap());
    let copy = app.clone();
    let task = tokio::spawn(async move { flow::complete(&copy, &callback).await });
    tokio::time::timeout(Duration::from_secs(3), server.received.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.is_err());
    let state = load(&app).await.unwrap();
    assert_eq!(state["waiting"], false);
    assert_ne!(state["loginError"], "");
}

#[tokio::test]
async fn concurrent_sessions_rotate_once_and_retain_old_scope_and_refresh() {
    let (_dir, mut app) = fixture();
    legacy(&app);
    let server = mock(
        &mut app,
        vec![(200, r#"{"access_token":"replaced","refresh_token":null}"#)],
        false,
    )
    .await;
    let (a, b) = tokio::join!(load(&app), load(&app));
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(a["user"]["scope"], "read");
    assert_eq!(
        a["user"]["loggedInAt"],
        "2024-09-02T16:00:00.123456789+08:00"
    );
    assert_eq!(server.calls.lock().len(), 1);
    let row = store::current(&app).unwrap().unwrap();
    assert_eq!(row.refresh_token, "old-refresh");
    assert_eq!(row.access_token, "replaced");
}

#[tokio::test]
async fn transient_failure_cools_down_then_invalid_grant_keeps_profile() {
    let (_dir, mut app) = fixture();
    legacy(&app);
    let server = mock(
        &mut app,
        vec![
            (503, "<html>outage</html>"),
            (400, r#"{"error":"invalid_grant"}"#),
        ],
        false,
    )
    .await;
    for _ in 0..2 {
        let state = load(&app).await.unwrap();
        assert_eq!(state["status"], "active");
        assert!(state["tokenError"].as_str().unwrap().contains("outage"));
    }
    assert_eq!(server.calls.lock().len(), 1);
    let (status, body) = request(&app, "POST", "/api/auth/refresh", json!({})).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], 401);
    let state = load(&app).await.unwrap();
    assert_eq!(state["status"], "expired");
    assert_eq!(state["user"]["username"], "wood");
    let row = store::current(&app).unwrap().unwrap();
    assert!(row.access_token.is_empty() && row.refresh_token.is_empty());
    assert_eq!(server.calls.lock().len(), 2);
}

#[tokio::test]
async fn manual_refresh_retries_unauthorized_userinfo_once() {
    let (_dir, mut app) = fixture();
    legacy(&app);
    let server = mock(
        &mut app,
        vec![
            (200, r#"{"access_token":"first","refresh_token":"rotated"}"#),
            (401, r#"{"error":"invalid_token"}"#),
            (200, r#"{"access_token":"second"}"#),
            (200, r#"{"id":7,"username":"new"}"#),
        ],
        false,
    )
    .await;
    let (_, body) = request(&app, "POST", "/api/auth/refresh", json!({})).await;
    assert_eq!(body["data"]["user"]["username"], "new");
    let calls = server.calls.lock();
    assert_eq!(calls.len(), 4);
    assert!(calls[2].2.contains("refresh_token=rotated"));
    assert_eq!(calls[3].1["authorization"], "Bearer second");
}

#[tokio::test]
async fn gate_is_local_and_open_rejects_non_web_urls() {
    let (_dir, app) = fixture();
    let (status, body) = request(&app, "GET", "/api/private", Value::Null).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], 401);
    assert_eq!(
        request(&app, "POST", "/api/open", json!({"url":"file:///x"}))
            .await
            .1["code"],
        400
    );
    assert_eq!(
        request(&app, "GET", "/api/healthz", Value::Null).await.0,
        200
    );
    legacy(&app);
    assert_ne!(
        request(&app, "GET", "/api/private", Value::Null).await.0,
        401
    );
    assert_eq!(
        request(&app, "POST", "/api/auth/logout", json!({})).await.1["code"],
        200
    );
    assert!(store::current(&app).unwrap().is_none());
}

#[tokio::test]
async fn old_exchange_cannot_restore_account_after_logout() {
    let (_dir, mut app) = fixture();
    let server = mock(
        &mut app,
        vec![
            (200, r#"{"access_token":"a","refresh_token":"b"}"#),
            (200, r#"{"id":7}"#),
        ],
        true,
    )
    .await;
    let url = callback_url(&flow::start(&app).unwrap());
    let copy = app.clone();
    let task = tokio::spawn(async move { flow::complete(&copy, &url).await });
    tokio::time::timeout(Duration::from_secs(3), server.received.notified())
        .await
        .unwrap();
    assert_eq!(
        request(&app, "POST", "/api/auth/logout", json!({})).await.1["code"],
        200
    );
    server.proceed.notify_one();
    assert!(task.await.unwrap().is_err());
    assert_eq!(load(&app).await.unwrap()["status"], "guest");
}

#[tokio::test]
async fn failed_login_rolls_back_account_replacement() {
    let (_dir, mut app) = fixture();
    legacy(&app);
    app.db.lock().execute_batch("CREATE TRIGGER fail_new_account BEFORE INSERT ON account BEGIN SELECT RAISE(ABORT, 'mock disk failure'); END;").unwrap();
    let _server = mock(
        &mut app,
        vec![
            (200, r#"{"access_token":"a","refresh_token":"b"}"#),
            (200, r#"{"id":8}"#),
        ],
        false,
    )
    .await;
    let url = callback_url(&flow::start(&app).unwrap());
    assert!(flow::complete(&app, &url)
        .await
        .unwrap_err()
        .contains("mock disk failure"));
    assert_eq!(
        store::current(&app).unwrap().unwrap().refresh_token,
        "old-refresh"
    );
    assert_eq!(app.account.flow.lock().status(), (false, false));
    assert!(app.account.flow.lock().error.contains("mock disk failure"));
}
