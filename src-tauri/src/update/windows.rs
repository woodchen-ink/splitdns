use super::*;
use anyhow::{bail, Context};
use std::{io, path::PathBuf, process::Command};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};

pub fn wait(pid: u32) {
    // SAFETY: only request synchronization on a positive process ID; every
    // successfully opened handle is closed exactly once.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            WaitForSingleObject(h, 30_000);
            CloseHandle(h);
        }
    }
}

struct Windows {
    exe: PathBuf,
    old: PathBuf,
    installed: bool,
    quit: Box<dyn Fn() + Send + Sync>,
}

pub fn setup(root: &Path, quit: impl Fn() + Send + Sync + 'static) -> Result<Arc<dyn Installer>> {
    let exe = std::env::current_exe()?;
    let installed = exe
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .is_some_and(|p| {
            p.to_string_lossy()
                .eq_ignore_ascii_case(&root.canonicalize().unwrap_or_default().to_string_lossy())
        });
    let mut old = exe.as_os_str().to_owned();
    old.push(".old");
    let old = PathBuf::from(old);
    let _ = fs::remove_file(&old);
    Ok(Arc::new(Windows {
        exe,
        old,
        installed,
        quit: Box::new(quit),
    }))
}

impl Installer for Windows {
    fn asset_name(&self, tag: &str) -> String {
        let kind = if self.installed {
            "installer.exe"
        } else {
            "portable.zip"
        };
        format!("splitdns-{tag}-windows-amd64-{kind}")
    }

    fn apply(&self, file: &Path) -> Result<Outcome> {
        if self.installed {
            Command::new(file)
                .args(["/S", "/relaunch"])
                .spawn()
                .context("启动安装器失败")?;
        } else {
            self.replace(file)?;
        }
        (self.quit)();
        Ok(Outcome::Installed)
    }
}

impl Windows {
    fn replace(&self, file: &Path) -> Result<()> {
        let dir = self.exe.parent().context("无法确定程序目录")?;
        let mut archive = zip::ZipArchive::new(fs::File::open(file)?)?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            if !entry.is_file()
                || !entry
                    .name()
                    .rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("splitdns.exe"))
            {
                continue;
            }
            // Extract exactly one file into a fresh sibling, never to a path
            // from the archive. Close its writable handle before launching it.
            let mut new = tempfile::NamedTempFile::new_in(dir)?;
            io::copy(&mut entry, &mut new)?;
            new.as_file().sync_all()?;
            let new = new.into_temp_path();
            fs::rename(&self.exe, &self.old).context("无法替换程序文件 (目录可能不可写)")?;
            if let Err(e) = new.persist_noclobber(&self.exe) {
                fs::rename(&self.old, &self.exe).context("恢复旧版本失败")?;
                bail!("写入新版本失败: {e}");
            }
            Command::new(&self.exe)
                .arg(format!("--wait-pid={}", std::process::id()))
                .spawn()
                .context("新版本已就位但启动失败，请手动打开")?;
            return Ok(());
        }
        bail!("更新包里没有 splitdns.exe")
    }
}
