//! Self-update: downloads the release asset for this platform and swaps it in.

use crate::i18n::{tr, trf};
use eframe::egui;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const STAGING_DIR: &str = ".hdsync-update";
const OLD_BUNDLE: &str = ".hdsync-old.app";
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

// Release asset names. They must match the assets uploaded by .github/workflows/build.yaml.
const ASSET_WINDOWS: &str = "hdsync.exe";
const ASSET_LINUX: &str = "hdsync-linux-x86_64.tar.gz";
const ASSET_MACOS: &str = "hdsync-macos-universal.zip";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Platform {
    Windows,
    Linux,
    MacOs,
}

/// What can be updated in place: the platform and where the install lives.
pub struct Target {
    platform: Platform,
    exe: PathBuf,
    /// The `.app` bundle (macOS only).
    bundle: Option<PathBuf>,
}

impl Target {
    /// The path that gets replaced.
    fn install_path(&self) -> &Path {
        self.bundle.as_deref().unwrap_or(&self.exe)
    }

    fn staging(&self) -> PathBuf {
        staging_dir(self.install_path())
    }

    fn asset(&self) -> &'static str {
        match self.platform {
            Platform::Windows => ASSET_WINDOWS,
            Platform::Linux => ASSET_LINUX,
            Platform::MacOs => ASSET_MACOS,
        }
    }
}

/// Shared state between the download thread and the UI.
#[derive(Clone)]
pub struct Progress {
    pub done: Arc<AtomicU64>,
    /// Total bytes from Content-Length, 0 while unknown.
    pub total: Arc<AtomicU64>,
    /// Set once the download is finished and the files are being swapped.
    pub installing: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
}

impl Progress {
    pub fn new() -> Self {
        Self {
            done: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
            installing: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// `<X>.app` for an exe at `<X>.app/Contents/MacOS/<exe>`.
pub(crate) fn bundle_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let is_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension().is_some_and(|e| e == "app");
    is_bundle.then(|| app.to_path_buf())
}

fn download_url(version: &str, asset: &str) -> String {
    format!("{}/releases/download/{version}/{asset}", env!("CARGO_PKG_REPOSITORY"))
}

fn staging_dir(install_path: &Path) -> PathBuf {
    install_path.parent().unwrap_or(Path::new(".")).join(STAGING_DIR)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The release asset name for the running platform, None where self-update is unsupported.
pub fn asset_name() -> Option<&'static str> {
    let x86_64 = cfg!(target_arch = "x86_64");
    if cfg!(target_os = "windows") {
        x86_64.then_some(ASSET_WINDOWS)
    } else if cfg!(target_os = "linux") {
        x86_64.then_some(ASSET_LINUX)
    } else if cfg!(target_os = "macos") {
        Some(ASSET_MACOS)
    } else {
        None
    }
}

/// The update target for the running program, if it can be updated in place.
pub fn supported() -> Option<Target> {
    let exe = std::env::current_exe().ok()?;
    let x86_64 = cfg!(target_arch = "x86_64");
    if cfg!(target_os = "windows") {
        x86_64.then_some(Target { platform: Platform::Windows, exe, bundle: None })
    } else if cfg!(target_os = "linux") {
        x86_64.then_some(Target { platform: Platform::Linux, exe, bundle: None })
    } else if cfg!(target_os = "macos") {
        let bundle = bundle_from_exe(&exe)?;
        Some(Target { platform: Platform::MacOs, exe, bundle: Some(bundle) })
    } else {
        None
    }
}

/// Removes files left behind by an earlier update. Errors are ignored.
pub fn cleanup_leftovers() {
    let Ok(exe) = std::env::current_exe() else { return };
    // The old process may still hold `<exe>.old` open for a moment after it
    // launches us, so retry in the background without blocking startup.
    let old = with_suffix(&exe, ".old");
    if old.exists() {
        std::thread::spawn(move || {
            for attempt in 0..20 {
                if fs::remove_file(&old).is_ok() || !old.exists() {
                    break;
                }
                if attempt < 19 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        });
    }
    let install = bundle_from_exe(&exe).unwrap_or(exe);
    let dir = install.parent().unwrap_or(Path::new("."));
    let _ = fs::remove_dir_all(dir.join(STAGING_DIR));
    let _ = fs::remove_dir_all(dir.join(OLD_BUNDLE));
}

/// Starts the new version without waiting for it.
pub fn relaunch(path: &Path) {
    let result = if cfg!(target_os = "macos") {
        Command::new("open").arg("-n").arg(path).spawn()
    } else {
        Command::new(path).spawn()
    };
    if let Err(e) = result {
        eprintln!("cannot relaunch: {e}");
    }
}

/// Downloads and installs `version` on a background thread. The result is the
/// path to hand to [`relaunch`].
pub fn start(
    target: Target,
    version: String,
    progress: Progress,
    ctx: egui::Context,
) -> crossbeam_channel::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send(run(&target, &version, &progress, &ctx));
        ctx.request_repaint();
    });
    rx
}

fn run(target: &Target, version: &str, progress: &Progress, ctx: &egui::Context) -> Result<PathBuf, String> {
    let staging = target.staging();
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| {
        trf!(
            "Cannot write to {path}: the folder isn't writable ({error}). Please download the update manually.",
            path = staging.parent().unwrap_or(&staging).display(),
            error = e,
        )
    })?;
    let result = install(target, version, &staging, progress, ctx);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn install(
    target: &Target,
    version: &str,
    staging: &Path,
    progress: &Progress,
    ctx: &egui::Context,
) -> Result<PathBuf, String> {
    let file = staging.join(target.asset());
    download(&download_url(version, target.asset()), &file, version, progress, ctx)?;
    progress.installing.store(true, Ordering::Relaxed);
    ctx.request_repaint();
    match target.platform {
        Platform::Windows => install_windows(&target.exe, &file),
        Platform::Linux => install_linux(&target.exe, &file, staging),
        Platform::MacOs => {
            let bundle = target.bundle.as_deref().ok_or(tr("not running from an app bundle"))?;
            install_macos(bundle, &file, staging)
        }
    }
}

fn install_windows(exe: &Path, new: &Path) -> Result<PathBuf, String> {
    let old = with_suffix(exe, ".old");
    let _ = fs::remove_file(&old);
    // Windows allows renaming a running exe, but not overwriting it.
    fs::rename(exe, &old).map_err(|e| trf!("Cannot move the current exe aside: {error}", error = e))?;
    if let Err(e) = fs::rename(new, exe) {
        let _ = fs::rename(&old, exe);
        return Err(trf!("Cannot install the new exe: {error}", error = e));
    }
    Ok(exe.to_path_buf())
}

fn install_linux(exe: &Path, archive: &Path, staging: &Path) -> Result<PathBuf, String> {
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(staging)
        .output()
        .map_err(|e| trf!("Cannot run tar: {error}", error = e))?;
    if !out.status.success() {
        return Err(trf!("tar failed: {error}", error = String::from_utf8_lossy(&out.stderr).trim()));
    }
    let new = staging.join("hdsync");
    if !new.is_file() {
        return Err(tr("The downloaded archive does not contain hdsync.").to_owned());
    }
    make_executable(&new).map_err(|e| trf!("Cannot set permissions: {error}", error = e))?;
    // Atomic replace, fine while the old binary is running.
    fs::rename(&new, exe).map_err(|e| trf!("Cannot replace {path}: {error}", path = exe.display(), error = e))?;
    Ok(exe.to_path_buf())
}

fn install_macos(bundle: &Path, archive: &Path, staging: &Path) -> Result<PathBuf, String> {
    let out = Command::new("ditto")
        .arg("-x")
        .arg("-k")
        .arg(archive)
        .arg(staging)
        .output()
        .map_err(|e| trf!("Cannot run ditto: {error}", error = e))?;
    if !out.status.success() {
        return Err(trf!("ditto failed: {error}", error = String::from_utf8_lossy(&out.stderr).trim()));
    }
    let new = staging.join("hdsync.app");
    if !new.join("Contents/MacOS/hdsync").is_file() {
        return Err(tr("The downloaded archive does not contain hdsync.app.").to_owned());
    }
    let old = bundle.parent().unwrap_or(Path::new(".")).join(OLD_BUNDLE);
    let _ = fs::remove_dir_all(&old);
    fs::rename(bundle, &old).map_err(|e| trf!("Cannot move the current app aside: {error}", error = e))?;
    if let Err(e) = fs::rename(&new, bundle) {
        let _ = fs::rename(&old, bundle);
        return Err(trf!("Cannot install the new app: {error}", error = e));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(bundle.to_path_buf())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn download(url: &str, dest: &Path, version: &str, progress: &Progress, ctx: &egui::Context) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent(concat!("hdsync/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent.get(url).call().map_err(|e| trf!("Download failed: {error}", error = e))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Err(trf!("The {version} release isn't published yet. Try again later.", version));
    }
    if status != 200 {
        return Err(trf!("Download failed: HTTP {status}", status));
    }
    progress.total.store(resp.body().content_length().unwrap_or(0), Ordering::Relaxed);
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    let mut out = fs::File::create(dest).map_err(|e| trf!("Cannot create {path}: {error}", path = dest.display(), error = e))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut last_repaint = Instant::now();
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(tr("Update cancelled.").to_owned());
        }
        let n = reader.read(&mut buf).map_err(|e| trf!("Download failed: {error}", error = e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| trf!("Cannot write the update: {error}", error = e))?;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
        if last_repaint.elapsed() > Duration::from_millis(100) {
            ctx.request_repaint();
            last_repaint = Instant::now();
        }
    }
    out.flush().map_err(|e| trf!("Cannot write the update: {error}", error = e))?;
    let total = progress.total.load(Ordering::Relaxed);
    if total != 0 && progress.done.load(Ordering::Relaxed) != total {
        return Err(tr("Download failed: the file was incomplete.").to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_builder() {
        assert_eq!(
            download_url("0.3.0", ASSET_LINUX),
            format!("{}/releases/download/0.3.0/hdsync-linux-x86_64.tar.gz", env!("CARGO_PKG_REPOSITORY"))
        );
    }

    #[test]
    fn bundle_detection() {
        assert_eq!(
            bundle_from_exe(Path::new("/Applications/hdsync.app/Contents/MacOS/hdsync")),
            Some(PathBuf::from("/Applications/hdsync.app"))
        );
        assert_eq!(bundle_from_exe(Path::new("/usr/local/bin/hdsync")), None);
        assert_eq!(bundle_from_exe(Path::new("/opt/x/Contents/MacOS/hdsync")), None);
        assert_eq!(bundle_from_exe(Path::new("hdsync")), None);
    }
}
