use super::*;
use axum::{http::StatusCode, Json};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

const NAME: &str = "splitdns-v1.10.0-windows-amd64-portable.zip";
const PACKAGE: &[u8] = b"fixture only";

#[derive(Default)]
struct FakeInstaller(AtomicUsize);

impl Installer for FakeInstaller {
    fn asset_name(&self, tag: &str) -> String {
        format!("splitdns-{tag}-windows-amd64-portable.zip")
    }
    fn apply(&self, file: &Path) -> Result<Outcome> {
        assert_eq!(file.file_name().unwrap(), NAME);
        assert_eq!(std::fs::read(file)?, PACKAGE);
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Outcome::Manual("手动替换".into()))
    }
}

fn release_json(base: &str, name: &str) -> serde_json::Value {
    let assets = [name, "SHA256SUMS", "SHA256SUMS.sig"].map(|file| {
        json!({
            "name":file, "browser_download_url": format!("{base}/{file}"), "size":PACKAGE.len()
        })
    });
    json!({"tag_name":"v1.10.0","body":null,"html_url":"https://github.com/woodchen-ink/splitdns/releases/tag/v1.10.0",
        "published_at":"2025-01-01T00:00:00Z","assets":assets})
}

#[test]
fn stable_releases_only_and_exact_asset_selection() {
    let rel: Release = serde_json::from_value(release_json("", NAME)).unwrap();
    assert!(rel.newer_than("1.9.3"));
    for v in ["v1.10.0", "v2.0.0", "v1.9.0-rc", "dev", "1.2", "1.2.3.4"] {
        assert!(!rel.newer_than(v));
    }
    let opts = Options {
        client: reqwest::Client::new(),
        key: SigningKey::from_bytes(&[11; 32]).verifying_key(),
        download_dir: PathBuf::new(),
        installer: Arc::new(FakeInstaller::default()),
    };
    assert!(rel.package(&opts).is_some());
    for name in [
        "splitdns-v1.10.0-windows-arm64-portable.zip",
        "splitdns-v1.10.0-windows-amd64-installer.exe",
        "splitdns-v1.9.0-windows-amd64-portable.zip",
    ] {
        let other: Release = serde_json::from_value(release_json("", name)).unwrap();
        assert!(other.package(&opts).is_none());
    }
    let mut unsigned = release_json("", NAME);
    unsigned["assets"].as_array_mut().unwrap().pop();
    let rel: Release = serde_json::from_value(unsigned).unwrap();
    assert!(rel.package(&opts).is_none());
}

#[test]
fn disabled_builds_never_start_polling() {
    for (version, key) in [("dev", ""), ("v1.0.0", ""), ("v1.0.0", "YmFk")] {
        let updater = Updater::default();
        updater.start(
            version,
            key,
            PathBuf::new(),
            Arc::new(FakeInstaller::default()),
        );
        assert_eq!(updater.status().state, Phase::Disabled);
        assert!(updater.install().is_err());
    }
}

#[derive(Clone, Copy)]
enum Case {
    Good,
    BadSignature,
    WrongKey,
    Tampered,
    Oversized,
    MissingName,
}

async fn fixture(case: Case) {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let key = SigningKey::from_bytes(&[1; 32]);
    let signer = if matches!(case, Case::WrongKey) {
        SigningKey::from_bytes(&[2; 32])
    } else {
        key.clone()
    };
    let name = if matches!(case, Case::MissingName) {
        "other.zip"
    } else {
        NAME
    };
    let mut sums = format!("{:X} *{name}\n", Sha256::digest(PACKAGE));
    if matches!(case, Case::Oversized) {
        sums.push_str(&" ".repeat(65536));
    }
    let sig = format!(
        "{}\n",
        STANDARD.encode(signer.sign(sums.as_bytes()).to_bytes())
    );
    if matches!(case, Case::BadSignature) {
        sums.push('\n');
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let release = release_json(&base, NAME);
    let requests = Arc::new(AtomicUsize::new(0));
    let hits = requests.clone();
    let router = Router::new()
        .route("/latest", get(|| async move { Json(release) }))
        .route("/failure", get(|| async { StatusCode::BAD_GATEWAY }))
        .route("/SHA256SUMS", get(|| async move { sums }))
        .route("/SHA256SUMS.sig", get(|| async move { sig }))
        .route(
            &format!("/{NAME}"),
            get(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                async move {
                    if matches!(case, Case::Tampered) {
                        &b"wrong bytes"[..]
                    } else {
                        PACKAGE
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let updater = Updater::default();
    let installer = Arc::new(FakeInstaller::default());
    {
        let mut inner = updater.0.lock();
        inner.options = Some(Arc::new(Options {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            key: public_key(&STANDARD.encode(key.verifying_key().as_bytes())).unwrap(),
            download_dir: dir.path().to_owned(),
            installer: installer.clone(),
        }));
        inner.status.state = Phase::Idle;
        inner.status.current_version = "v1.9.0".into();
        inner.status.disabled_reason.clear();
    }
    updater.check(&format!("{base}/latest")).await.unwrap();
    let json = serde_json::to_value(updater.status()).unwrap();
    assert_eq!(json["state"], "available");
    assert_eq!(json["latest"]["tag"], "v1.10.0");
    assert_eq!(json["latest"]["notes"], "");
    assert!(json["latest"]["publishedAt"].is_string());
    assert!(json["latest"].get("assets").is_none());
    assert_eq!(json["canAutoInstall"], true);
    assert!(updater.check(&format!("{base}/failure")).await.is_err());
    assert_eq!(updater.status().state, Phase::Available);
    assert!(updater.status().latest.is_some());
    let attempts = if matches!(case, Case::Good) { 2 } else { 1 };
    for _ in 0..attempts {
        updater.install().unwrap();
        updater.install().unwrap(); // concurrent clicks do not launch multiple downloads
        tokio::time::timeout(Duration::from_secs(5), async {
            while matches!(
                updater.status().state,
                Phase::Downloading | Phase::Installing
            ) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    let st = updater.status();
    let applied = installer.0.load(Ordering::SeqCst);
    let fetched = requests.load(Ordering::SeqCst);
    if matches!(case, Case::Good) {
        assert_eq!((fetched, applied), (2, 2));
        assert_eq!(st.state, Phase::Manual);
        assert_eq!(st.notice, "手动替换");
        assert!(st.error.is_empty());
        assert_eq!(st.received, PACKAGE.len() as u64);
        assert_eq!(st.received, st.total);
    } else {
        assert_eq!(applied, 0);
        assert_eq!(fetched, usize::from(matches!(case, Case::Tampered)));
        assert_eq!(st.state, Phase::Available);
        assert!(!st.error.is_empty());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
    server.abort();
}

#[tokio::test]
async fn signed_update_progress_and_manual_retry() {
    fixture(Case::Good).await;
}

#[tokio::test]
async fn reject_tampering_before_install_and_remove_partial_files() {
    for case in [
        Case::BadSignature,
        Case::WrongKey,
        Case::Tampered,
        Case::Oversized,
        Case::MissingName,
    ] {
        fixture(case).await;
    }
}
