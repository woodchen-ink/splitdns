//! Both Next.js and /api use the same WebView origin. No loopback listener,
//! JS invoke shim, token serialization, or network fallback.
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, Response},
    Router,
};
use std::collections::HashSet;
use tower::ServiceExt;

pub type Reply = Response<Vec<u8>>;
pub type Files = HashSet<String>;

pub fn empty(status: u16) -> Reply {
    Response::builder().status(status).body(Vec::new()).unwrap()
}

pub fn local(url: &url::Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && ((url.scheme() == "tauri" && url.host_str() == Some("localhost"))
            || (cfg!(windows)
                && url.scheme() == "http"
                && url.host_str() == Some("tauri.localhost")))
}

// WRY normalizes Windows custom scheme requests back to tauri://localhost.
// Never accept a request from another document, even for an exempt API.
pub fn trusted(request: &Request<Vec<u8>>) -> bool {
    let uri = request.uri();
    let origin = request.headers().get(header::ORIGIN);
    let site = request.headers().get("sec-fetch-site");
    matches!(
        (uri.scheme_str(), uri.authority().map(|a| a.as_str())),
        (Some("tauri"), Some("localhost")) | (Some("http"), Some("tauri.localhost"))
    ) && origin.is_none_or(|v| v == "tauri://localhost" || v == "http://tauri.localhost")
        && site.is_none_or(|v| v == "same-origin" || v == "none")
}

pub async fn api(router: Router, request: Request<Vec<u8>>) -> Reply {
    let response = router.oneshot(request.map(Body::from)).await.unwrap();
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    match to_bytes(body, usize::MAX).await {
        Ok(bytes) => Response::from_parts(parts, bytes.to_vec()),
        Err(_) => empty(500),
    }
}

pub fn callback(url: &str) -> Request<Vec<u8>> {
    Request::post("/api/auth/callback")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&serde_json::json!({"url": url})).unwrap())
        .unwrap()
}

fn rsc(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("");
    name.ends_with(".txt")
        && (name == "index.txt" || name.starts_with("__next.") || name.ends_with("__PAGE__.txt"))
}

fn exact(files: &Files, path: String) -> Option<String> {
    if files.contains(&path) {
        return Some(path);
    }
    let (dir, rest) = path.split_once("/__next.")?;
    let payload = rest.strip_suffix(".txt")?;
    if payload.starts_with('_') || !payload.contains('.') {
        return None;
    }
    let restored = format!("{dir}/__next.{}.txt", payload.replace('.', "/"));
    files.contains(&restored).then_some(restored)
}

// Check actual keys first. Tauri's ordinary resolver falls back to index.html
// on misses, which would make a missing Next RSC chunk look like valid HTML.
fn resolve(files: &Files, raw: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    let path = decoded.trim_end_matches('/');
    if path.contains(['\0', '\\', '%']) || path.split('/').any(|s| matches!(s, ".." | ".")) {
        return None;
    }
    let page = !path.rsplit('/').next()?.contains('.');
    let file = if page {
        format!("{path}/index.html")
    } else {
        path.to_owned()
    };
    if let Some(found) = exact(files, file.clone()) {
        return Some(found);
    }
    if page || rsc(&file) {
        let tail = file.strip_prefix("/hostnames/")?;
        let (id, file) = tail.split_once('/')?;
        if !id.is_empty() && id != "new" {
            return exact(files, format!("/hostnames/_/{file}"));
        }
    }
    None
}

pub struct Asset {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub csp: Option<String>,
}

pub fn serve(
    files: &Files,
    req: &Request<Vec<u8>>,
    read: impl FnOnce(String) -> Option<Asset>,
) -> Reply {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return empty(405);
    }
    let path = req.uri().path();
    let (file, status) = match resolve(files, path) {
        Some(file) => (file, 200),
        None if !path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .contains('.')
            && files.contains("/404.html") =>
        {
            ("/404.html".into(), 404)
        }
        None => return empty(404),
    };
    let is_rsc = rsc(&file);
    let immutable = file.starts_with("/_next/static/");
    let Some(asset) = read(file) else {
        return empty(404);
    };
    let mut response = Response::builder().status(status);
    if let Some(csp) = asset.csp {
        response = response.header(header::CONTENT_SECURITY_POLICY, csp);
    }
    if is_rsc {
        response = response
            .header(
                header::VARY,
                "RSC, Next-Router-State-Tree, Next-Router-Prefetch",
            )
            .header(header::CONTENT_TYPE, "text/x-component; charset=utf-8")
            .header(
                header::CACHE_CONTROL,
                "public, max-age=60, stale-while-revalidate=300",
            );
    } else {
        response = response.header(header::CONTENT_TYPE, asset.mime).header(
            header::CACHE_CONTROL,
            if immutable {
                "public, max-age=31536000, immutable"
            } else {
                "no-store"
            },
        );
    }
    response
        .body(if req.method() == Method::HEAD {
            Vec::new()
        } else {
            asset.bytes
        })
        .unwrap_or_else(|_| empty(500))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_routes_and_rsc() {
        let files: Files = [
            "/index.html",
            "/hostnames/new/index.html",
            "/hostnames/_/index.html",
            "/hostnames/_/index.txt",
            "/hostnames/_/__next.a/b/__PAGE__.txt",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        for (url, expected) in [
            ("/", "/index.html"),
            ("/hostnames/23/", "/hostnames/_/index.html"),
            ("/hostnames/new/", "/hostnames/new/index.html"),
            ("/hostnames/23/index.txt", "/hostnames/_/index.txt"),
            (
                "/hostnames/23/__next.a.b.__PAGE__.txt",
                "/hostnames/_/__next.a/b/__PAGE__.txt",
            ),
        ] {
            assert_eq!(resolve(&files, url).as_deref(), Some(expected));
        }
        for url in ["/missing.js", "/hostnames/%2e%2e/", "/hostnames/%5C/"] {
            assert!(resolve(&files, url).is_none());
        }
        let req = Request::get("/hostnames/23/index.txt?_rsc=1")
            .body(vec![])
            .unwrap();
        let response = serve(&files, &req, |_| {
            Some(Asset {
                bytes: vec![42],
                mime: "text/plain".into(),
                csp: None,
            })
        });
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/x-component; charset=utf-8"
        );
    }

    #[test]
    fn block_foreign_origins() {
        let req = || Request::post("tauri://localhost/api/open");
        assert!(trusted(
            &req()
                .header("origin", "http://tauri.localhost")
                .body(vec![])
                .unwrap()
        ));
        for origin in ["null", "https://example.org", "tauri://localhost.evil"] {
            assert!(!trusted(
                &req().header("origin", origin).body(vec![]).unwrap()
            ));
        }
        assert!(!trusted(
            &req()
                .header("sec-fetch-site", "cross-site")
                .body(vec![])
                .unwrap()
        ));
        assert!(!local(&"http://tauri.localhost.evil/".parse().unwrap()));
    }

    #[tokio::test]
    async fn transport_preserves_status_query_headers_and_raw_bytes() {
        use axum::{body::Bytes, http::Uri, routing::post};
        let router = Router::new().route(
            "/api/import/db",
            post(|uri: Uri, bytes: Bytes| async move {
                assert_eq!(uri.query(), Some("a=1"));
                (axum::http::StatusCode::CONFLICT, [("x-reply", "42")], bytes)
            }),
        );
        let req = Request::post("tauri://localhost/api/import/db?a=1")
            .body(vec![0, 255, 9])
            .unwrap();
        let res = api(router, req).await;
        assert_eq!(res.status(), 409);
        assert_eq!(res.headers()["x-reply"], "42");
        assert_eq!(res.body(), &[0, 255, 9]);
    }

    #[tokio::test]
    async fn embedded_api_same_origin_gate() {
        let data = tempfile::tempdir().unwrap();
        let core = splitdns_core::App::open(data.path()).unwrap();
        let router = core.router();
        for (endpoint, status) in [("healthz", 200), ("auth/session", 200), ("hostnames", 401)] {
            let req = Request::get(format!("tauri://localhost/api/{endpoint}"))
                .body(vec![])
                .unwrap();
            assert!(trusted(&req));
            let res = api(router.clone(), req).await;
            assert_eq!(res.status(), status);
            let data: serde_json::Value = serde_json::from_slice(res.body()).unwrap();
            assert_eq!(data["code"], status);
        }
    }
}
