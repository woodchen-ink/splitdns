//! Compatible with the original signed SHA256SUMS releases, not the Tauri
//! updater format. Only the core's verifier can call apply with a verified file.
use crate::dirs::Dirs;
use anyhow::Result;
use splitdns_core::updater::{Installer, Outcome};
use std::{fs, path::Path, sync::Arc};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

struct DownloadOnly;
impl Installer for DownloadOnly {
    fn asset_name(&self, _: &str) -> String {
        String::new()
    }
    fn apply(&self, _: &Path) -> Result<Outcome> {
        anyhow::bail!("请到 GitHub 手动下载")
    }
}

pub fn platform(dirs: &Dirs, _quit: impl Fn() + Send + Sync + 'static) -> Arc<dyn Installer> {
    // Only after obtaining the instance lock. The running installer may still
    // hold files open; retry clean-up on the next launch in that case.
    let _ = fs::remove_dir_all(&dirs.updates);
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Ok(installer) = windows::setup(&dirs.root, _quit) {
        return installer;
    }
    #[cfg(target_os = "macos")]
    if let Ok(installer) = macos::setup(_quit) {
        return installer;
    }
    Arc::new(DownloadOnly)
}

fn previous(args: impl Iterator<Item = String>) -> Option<u32> {
    args.filter_map(|a| a.strip_prefix("--wait-pid=")?.parse::<u32>().ok())
        .find(|&pid| pid > 0 && pid != std::process::id() && pid <= i32::MAX as u32)
}

pub fn await_previous() {
    if let Some(_pid) = previous(
        std::env::args_os()
            .skip(1)
            .filter_map(|a| a.into_string().ok()),
    ) {
        #[cfg(windows)]
        windows::wait(_pid);
        #[cfg(target_os = "macos")]
        macos::wait(_pid);
    }
}

#[test]
fn wait_only_for_valid_process() {
    let args = [
        "--wait-pid=0",
        "--wait-pid=-1",
        "--wait-pid=42",
        "--wait-pid=43",
    ];
    let pid = previous(args.into_iter().map(String::from));
    assert_eq!(pid, Some(if std::process::id() == 42 { 43 } else { 42 }));
}
