use super::*;
use anyhow::{bail, Context};
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::PathBuf, process::Command, time::Duration};

const PREFIX: &str = ".splitdns-update-";

pub fn wait(pid: u32) {
    for _ in 0..150 {
        // SAFETY: PID was restricted to a positive pid_t. Signal 0 only
        // probes for process existence; it does not signal the target.
        if unsafe { libc::kill(pid as i32, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

struct Mac {
    bundle: PathBuf,
    parent: PathBuf,
    reason: String,
    quit: Box<dyn Fn() + Send + Sync>,
}

pub fn setup(quit: impl Fn() + Send + Sync + 'static) -> Result<Arc<dyn Installer>> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let bundle = exe
        .ancestors()
        .nth(3)
        .context("不在 .app 包里运行")?
        .to_path_buf();
    if !bundle.extension().is_some_and(|e| e == "app")
        || exe.parent() != Some(bundle.join("Contents/MacOS").as_path())
    {
        bail!("不在 .app 包里运行");
    }
    let parent = bundle
        .parent()
        .context("无法确定 .app 所在目录")?
        .to_path_buf();
    if let Ok(entries) = fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let stage = entry.path();
            // Do not delete arbitrary sibling directories sharing our prefix.
            if entry.file_name().to_string_lossy().starts_with(PREFIX)
                && entry.file_type().is_ok_and(|t| t.is_dir())
                && stage.join("old.app/Contents/MacOS/splitdns").is_file()
            {
                let _ = fs::remove_dir_all(stage);
            }
        }
    }
    let dir = CString::new(parent.as_os_str().as_bytes())?;
    // SAFETY: the C string is valid and alive for this access call.
    let writable = unsafe { libc::access(dir.as_ptr(), libc::W_OK) } == 0;
    let reason = if bundle.to_string_lossy().contains("/AppTranslocation/") {
        "程序没有放进「应用程序」文件夹，macOS 把它放在临时位置运行，无法原地替换。把 splitdns 拖进「应用程序」后再打开，以后就能自动更新".into()
    } else if !writable && parent.starts_with("/Volumes") {
        "程序正在磁盘映像 (DMG) 里运行，无法原地替换。把 splitdns 拖进「应用程序」后再打开，以后就能自动更新".into()
    } else if !writable {
        format!("没有 {} 的写权限，无法原地替换", parent.display())
    } else {
        String::new()
    };
    Ok(Arc::new(Mac {
        bundle,
        parent,
        reason,
        quit: Box::new(quit),
    }))
}

fn run(cmd: &mut Command, description: &str) -> Result<()> {
    let result = cmd.output().with_context(|| description.to_owned())?;
    if !result.status.success() {
        bail!("{description}: {}", String::from_utf8_lossy(&result.stderr));
    }
    Ok(())
}

fn unpack(file: &Path, dir: &Path) -> Result<PathBuf> {
    run(
        Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(file)
            .arg(dir),
        "解压更新包失败",
    )?;
    let new = dir.join("splitdns.app");
    if !new.is_dir() {
        bail!("更新包里没有 splitdns.app");
    }
    Ok(new)
}

impl Installer for Mac {
    fn asset_name(&self, tag: &str) -> String {
        format!("splitdns-{tag}-macos-universal.zip")
    }
    fn manual_reason(&self) -> String {
        self.reason.clone()
    }
    fn apply(&self, file: &Path) -> Result<Outcome> {
        if !self.reason.is_empty() {
            let dir = file.with_extension("");
            fs::create_dir(&dir)?;
            let new = unpack(file, &dir)?;
            run(
                Command::new("/usr/bin/open").arg("-R").arg(new),
                "无法在访达中显示新版本",
            )?;
            return Ok(Outcome::Manual("新版本已在访达中选中。退出 splitdns，把它拖进「应用程序」替换旧版本后重新打开 (数据不受影响)".into()));
        }
        let stage = tempfile::Builder::new()
            .prefix(PREFIX)
            .tempdir_in(&self.parent)?;
        let new = unpack(file, stage.path())?;
        run(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&new),
            "新版本代码签名校验失败",
        )?;
        let old = stage.path().join("old.app");
        fs::rename(&self.bundle, &old).context("无法替换程序 (目录可能不可写)")?;
        // The stage now contains the only old copy. Never let TempDir drop it
        // on error; clean it only after a successful relaunch.
        let _ = stage.keep();
        if let Err(e) = fs::rename(&new, &self.bundle) {
            fs::rename(&old, &self.bundle)
                .with_context(|| format!("恢复旧版本失败，旧版本位于 {}", old.display()))?;
            bail!("写入新版本失败: {e}");
        }
        run(
            Command::new("/usr/bin/open")
                .arg("-n")
                .arg(&self.bundle)
                .arg("--args")
                .arg(format!("--wait-pid={}", std::process::id())),
            "新版本已就位但启动失败，请手动打开",
        )?;
        (self.quit)();
        Ok(Outcome::Installed)
    }
}
