#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{bail, Context, Result};
use axum::{http::Request, Router};
use splitdns::{
    dirs::Dirs,
    protocol::{self, Files},
    update,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{async_runtime, AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

struct Service {
    router: Router,
    files: Files,
    scheme: String,
}

// An OS callback can arrive before setup completes (especially on macOS).
#[derive(Default)]
struct Pending(Mutex<Vec<String>>);

fn alert(title: &str, text: &str) {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(text)
        .show();
}

fn init_log(path: &Path) {
    let opened = fs::OpenOptions::new().create(true).append(true).open(path);
    if let Ok(file) = opened {
        let _ = tracing_subscriber::fmt()
            .json()
            .with_writer(Mutex::new(file))
            .try_init();
    }
    // GUI 程序没有控制台, panic 不进日志就什么都看不到
    let _ = rust_web_utils::bootutil::Boot::new().nofile(false).apply();
}

fn raise(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn opened(app: &AppHandle, args: impl Iterator<Item = String>) {
    let pending = app.state::<Pending>();
    let mut queue = pending.0.lock().unwrap();
    let Some(service) = app.try_state::<Service>() else {
        queue.extend(args);
        return;
    };
    drop(queue);
    raise(app);
    let Some(url) = args.into_iter().find(|s| {
        s.split_once(':')
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(&service.scheme))
    }) else {
        return;
    };
    let router = service.router.clone();
    let app = app.clone();
    async_runtime::spawn(async move {
        // The core validates the redirect and state; the UI polls its session.
        // Never reflect an authorization code into JS or the log.
        protocol::api(router, protocol::callback(&url)).await;
        raise(&app);
    });
}

#[cfg(windows)]
fn register_scheme(scheme: &str) -> Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    if matches!(scheme, "http" | "https" | "file" | "data" | "javascript") {
        bail!("协议名不安全");
    }
    let exe = std::env::current_exe()?;
    let (key, _) =
        RegKey::predef(HKEY_CURRENT_USER).create_subkey(format!(r"Software\Classes\{scheme}"))?;
    key.set_value("", &format!("URL:{scheme} Protocol"))?;
    key.set_value("URL Protocol", &"")?;
    let (cmd, _) = key.create_subkey(r"shell\open\command")?;
    cmd.set_value("", &format!(r#""{}" "%1""#, exe.display()))?;
    Ok(())
}

fn save_export(reply: protocol::Reply, data: &Path) -> Result<()> {
    if !reply.status().is_success()
        || reply
            .headers()
            .get("content-type")
            .is_none_or(|v| v != "application/octet-stream")
    {
        let body = serde_json::from_slice::<serde_json::Value>(reply.body()).unwrap_or_default();
        bail!("{}", body["msg"].as_str().unwrap_or("导出数据库失败"));
    }
    let filename = reply
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("attachment; filename=\""))
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.contains(['/', '\\']))
        .unwrap_or("splitdns.db");
    let Some(path) = rfd::FileDialog::new()
        .set_file_name(filename)
        .add_filter("SQLite", &["db"])
        .save_file()
    else {
        return Ok(());
    };
    let dir = path.parent().context("无法确定保存目录")?;
    if dir.canonicalize()? == data.canonicalize()? {
        bail!("请选择程序数据目录以外的位置");
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(reply.body())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

// WKWebView versions differ in their download handling for custom schemes.
// Keep the existing anchor, but save the authenticated binary reply natively.
fn export(router: Router, data: PathBuf) {
    async_runtime::spawn(async move {
        let request = Request::get("/api/export/db").body(Vec::new()).unwrap();
        let reply = protocol::api(router, request).await;
        async_runtime::spawn_blocking(move || {
            if let Err(e) = save_export(reply, &data) {
                alert("导出数据库失败", &format!("{e:#}"));
            }
        });
    });
}

fn start(app: &AppHandle, dirs: Dirs) -> Result<()> {
    dirs.migrate()?;
    dirs.clean_legacy_cache();
    let core = splitdns_core::App::open(&dirs.data)?;
    let scheme = url::Url::parse(&core.config.redirect_uri)?
        .scheme()
        .to_string();
    #[cfg(windows)]
    if let Err(e) = register_scheme(&scheme) {
        tracing::warn!(
            err = format!("{e:#}"),
            "注册回调协议失败, 需要手动粘贴回调地址"
        );
    }
    let handle = app.clone();
    let installer = update::platform(&dirs, move || handle.exit(0));
    async_runtime::block_on(async {
        core.updater.start(
            option_env!("SPLITDNS_VERSION").unwrap_or("dev"),
            include_str!("../updatekey.pub").trim(),
            dirs.updates,
            installer,
        );
    });
    let files: Files = app
        .asset_resolver()
        .iter()
        .map(|(name, _)| name.into_owned())
        .collect();
    if !files.contains("/index.html") || !files.contains("/hostnames/_/index.html") {
        bail!("前端产物不完整");
    }
    let router = core.router();
    app.manage(Service {
        router: router.clone(),
        files,
        scheme,
    });

    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("".into()))
        .title("splitdns")
        .inner_size(1280., 900.)
        .min_inner_size(860., 600.)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_navigation(move |url| {
            if !protocol::local(url) {
                return false;
            }
            if url.path() == "/api/export/db" {
                export(router.clone(), dirs.data.clone());
                return false;
            }
            !url.path().starts_with("/api/")
        });
    #[cfg(windows)]
    let builder = builder
        .data_directory(dirs.webview)
        // 没有独立标题栏: 拖动区与窗口按钮画在应用顶栏里 (web/components/window-controls.tsx)
        .decorations(false);
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        // 与 48px 的顶栏行垂直居中
        .traffic_light_position(tauri::LogicalPosition::new(16., 24.));
    builder.build()?;
    let queued = std::mem::take(&mut *app.state::<Pending>().0.lock().unwrap());
    opened(
        app,
        queued.into_iter().chain(
            std::env::args_os()
                .skip(1)
                .filter_map(|a| a.into_string().ok()),
        ),
    );
    Ok(())
}

fn main() {
    update::await_previous();
    let app = tauri::Builder::default()
        .manage(Pending::default())
        .plugin(tauri_plugin_single_instance::init(|app, argv, _| {
            opened(app, argv.into_iter().skip(1))
        }))
        .register_asynchronous_uri_scheme_protocol("tauri", |ctx, req, responder| {
            if ctx.webview_label() != "main" || !protocol::trusted(&req) {
                responder.respond(protocol::empty(403));
                return;
            }
            let app = ctx.app_handle().clone();
            let reply = async_runtime::spawn(async move {
                let service = app.state::<Service>();
                if req.uri().path().starts_with("/api/") {
                    protocol::api(service.router.clone(), req).await
                } else {
                    protocol::serve(&service.files, &req, |path| {
                        app.asset_resolver()
                            .get_for_scheme(path, false)
                            .map(|asset| protocol::Asset {
                                bytes: asset.bytes,
                                mime: asset.mime_type,
                                csp: asset.csp_header,
                            })
                    })
                }
            });
            // 处理中 panic 也要有回应, 否则页面上那个请求会一直挂着
            async_runtime::spawn(async move {
                responder.respond(reply.await.unwrap_or_else(|_| protocol::empty(500)));
            });
        })
        .setup(|app| {
            let result = Dirs::resolve().and_then(|dirs| {
                init_log(&dirs.log);
                start(app.handle(), dirs)
                    .inspect_err(|e| tracing::error!(err = format!("{e:#}"), "splitdns 启动失败"))
            });
            if let Err(e) = result {
                alert("splitdns 启动失败", &format!("{e:#}"));
                app.handle().exit(1);
            }
            Ok(())
        })
        .build(tauri::generate_context!());
    match app {
        Ok(app) => app.run(|_handle, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = _event {
                opened(_handle, urls.into_iter().map(|url| url.to_string()));
            }
        }),
        Err(e) => {
            alert("splitdns 启动失败", &e.to_string());
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::{Digest, Sha256};

    #[test]
    fn embedded_next_hydration_and_routes() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let assets = context.assets();
        let files: Files = assets.iter().map(|(name, _)| name.into_owned()).collect();
        assert!(files
            .iter()
            .any(|p| p.starts_with("/_next/static/") && p.ends_with(".js")));
        for page in [
            "/index.html",
            "/hostnames/_/index.html",
            "/hostnames/new/index.html",
        ] {
            let key = tauri::utils::assets::AssetKey::from(page);
            let html = assets.get(&key).unwrap();
            let html = std::str::from_utf8(&html).unwrap();
            let mut scripts = 0;
            for tag in html.split("<script").skip(1) {
                let (_, rest) = tag.split_once('>').unwrap();
                let (script, _) = rest.split_once("</script>").unwrap();
                if script.is_empty() {
                    continue;
                }
                let digest = format!(
                    "'sha256-{}'",
                    STANDARD.encode(Sha256::digest(script.as_bytes()))
                );
                assert!(
                    assets
                        .csp_hashes(&key)
                        .any(|h| h.directive() == "script-src" && h.hash() == digest),
                    "Missing inline CSP digest on {page}"
                );
                scripts += 1;
            }
            assert!(scripts > 0, "missing Next hydration scripts on {page}");
        }
        let req = Request::get("tauri://localhost/hostnames/42/index.txt?_rsc=test")
            .body(Vec::new())
            .unwrap();
        let response = protocol::serve(&files, &req, |path| {
            Some(protocol::Asset {
                bytes: assets.get(&path.into())?.into_owned(),
                mime: "text/plain".into(),
                csp: None,
            })
        });
        assert_eq!(response.status(), 200);
        assert!(!response.body().is_empty());
        assert_eq!(
            response.headers()["content-type"],
            "text/x-component; charset=utf-8"
        );
    }
}
