//! Downloading the external tools: ffmpeg and ffprobe (the latest stable GPL static build from
//! BtbN on Windows and Linux, from martin-riedl.de on macOS) and sox (the sox_ng builds of
//! pcrlnd/sox-builds). Only what is missing or out of date is downloaded, every file is verified
//! with its SHA-256, and the tools are saved to [`tools_dir`].

use crate::ffmpeg;
use crate::i18n::{tr, trf};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ureq::ResponseExt;

const GITHUB_API: &str = "https://api.github.com/repos";
const BTBN_REPO: &str = "FFmpeg-Builds/FFmpeg-Builds";
const SOX_REPO: &str = "pcrlnd/sox-builds";
const MACOS_FFMPEG: &str = "https://ffmpeg.martin-riedl.de/redirect/latest/macos";

/// The tools, in the order they are listed.
pub const NAMES: [&str; 3] = ["ffmpeg", "ffprobe", "sox"];

/// Share of a bar that is the download, the rest is the unpacking.
const DOWNLOAD_SHARE: f64 = 0.9;
/// A transfer that gets no data for this long fails.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const CHUNK: usize = 64 * 1024;
/// What a cancelled download fails with.
pub const CANCELLED: &str = "cancelled";

// --- platform and where the tools live ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    MacOs,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
}

impl Platform {
    pub fn current() -> Platform {
        let os = if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Other
        };
        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            Arch::Other
        };
        Platform { os, arch }
    }

    pub fn describe(self) -> String {
        let os = match self.os {
            Os::Linux => "Linux",
            Os::Windows => "Windows",
            Os::MacOs => "macOS",
            Os::Other => tr("this OS"),
        };
        let arch = match self.arch {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
            Arch::Other => tr("this CPU"),
        };
        format!("{os} {arch}")
    }
}

/// Where the downloaded tools are saved: the `tools` folder in the folder of the program (so they
/// are never on the PATH next to it), except inside a macOS `.app` bundle, which must stay
/// untouched (it is signed): then `~/Library/Application Support/hdsync/tools`.
pub fn tools_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    tools_dir_for(Platform::current().os, &exe, home.as_deref())
}

fn tools_dir_for(os: Os, exe: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if os == Os::MacOs && crate::update::bundle_from_exe(exe).is_some() {
        return Some(home?.join("Library/Application Support/hdsync/tools"));
    }
    Some(exe.parent()?.join("tools"))
}

/// Folders that hold other programs' files: never migrated from.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin", "/bin"];

/// Earlier versions on Windows (and macOS outside a bundle) saved the tools next to the program.
/// Once, if the `tools` folder does not exist yet, moves the ffmpeg, ffprobe and sox files (the
/// only files hdsync downloads; there is no marker to tell them from others) there. Whatever
/// cannot be moved stays, the search still finds it next to the program.
pub fn migrate_legacy_tools() {
    if !matches!(Platform::current().os, Os::Windows | Os::MacOs) {
        return;
    }
    let Some(dir) = tools_dir() else { return };
    let Some(parent) = dir.parent() else { return };
    // A manual setup pointing into the program's folder would break: then nothing is moved.
    let text = std::fs::read_to_string(parent.join("config.toml")).unwrap_or_default();
    if config_points_into(&text, parent) {
        return;
    }
    migrate_from(parent, &dir);
}

/// True if `ffmpeg_path` or `sox_path` in the config text is `dir` or a file directly in it.
fn config_points_into(text: &str, dir: &Path) -> bool {
    let Ok(table) = text.parse::<toml::Table>() else { return false };
    ["ffmpeg_path", "sox_path"].iter().any(|key| {
        let value = table.get(*key).and_then(|v| v.as_str()).unwrap_or("").trim();
        let p = Path::new(value);
        !value.is_empty() && p != dir.join("tools") && (p == dir || p.parent() == Some(dir))
    })
}

fn migrate_from(old: &Path, dir: &Path) {
    if dir.exists() || SYSTEM_DIRS.iter().any(|d| old == Path::new(d)) {
        return;
    }
    for name in NAMES {
        let from = old.join(exe_name(name));
        let is_file = std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_file());
        if !is_file {
            continue;
        }
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let _ = std::fs::rename(&from, dir.join(exe_name(name)));
    }
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// Where hdsync looks for its tools before the PATH: the configured folder (or the folder of the
/// configured file), the tools folder, the folder of the program (where earlier versions saved
/// the tools).
pub fn search_dirs(configured: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let configured = configured.trim();
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        if p.is_dir() {
            dirs.push(p);
        } else if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            dirs.push(parent.to_path_buf());
        }
    }
    dirs.extend(tools_dir());
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(dir);
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if !unique.contains(&d) {
            unique.push(d);
        }
    }
    unique
}

// --- versions ---

/// The numbers of `9.0.2`, `v14.4.2`, `n9.0.2-982-gabc` or `9.0.2-https://...`: at least two.
fn numbers(version: &str) -> Option<Vec<u64>> {
    let core = version.trim().trim_start_matches(['v', 'n']).split(['+', '-']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() >= 2)
}

/// Compares the first `depth` numbers, a missing one counts as 0.
fn cmp_numbers(a: &[u64], b: &[u64], depth: usize) -> Ordering {
    let len = a.len().max(b.len()).min(depth);
    for i in 0..len {
        let order = a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

/// `n9.0.2-982-g836df4e858-2026...` of `ffmpeg version n9.0.2-982-g836df4e858-2026... Copyright`.
fn parse_ffmpeg_version(output: &str) -> Option<String> {
    let word = output.lines().next()?.split_whitespace().nth(2)?;
    let version = word.replace(',', "").replace("-static", "");
    (!version.is_empty()).then_some(version)
}

/// `14.4.2` of `sox:      SoX v14.4.2` (or the `SoX_ng` line of sox_ng).
fn parse_sox_version(output: &str) -> Option<String> {
    output
        .lines()
        .take(3)
        .flat_map(str::split_whitespace)
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && numbers(w).is_some())
        .map(str::to_owned)
}

/// The version of the program `name` at `path`; `None` if it cannot be run or prints none.
fn probe(name: &str, path: &Path) -> Option<String> {
    let arg = if name == "sox" { "--version" } else { "-version" };
    let out = ffmpeg::command(path)
        .arg(arg)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let text = text.trim_start().to_owned();
    if name == "sox" { parse_sox_version(&text) } else { parse_ffmpeg_version(&text) }
}

/// A tool as found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Current {
    Missing,
    /// Not in the tools folder, but in the program's folder or the PATH: not installed by hdsync,
    /// so it still counts as missing.
    Elsewhere { path: PathBuf, version: Option<String> },
    /// In the tools folder, but its version can't be read.
    Unknown(PathBuf),
    Found { path: PathBuf, version: String },
}

impl Current {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Current::Missing => None,
            Current::Elsewhere { path, .. } | Current::Unknown(path) | Current::Found { path, .. } => Some(path),
        }
    }

    /// The installed version for display.
    pub fn text(&self) -> String {
        match self {
            Current::Missing => tr("not installed").to_owned(),
            Current::Elsewhere { version: Some(v), .. } => trf!("not installed (elsewhere: {version})", version = v),
            Current::Elsewhere { version: None, .. } => tr("not installed (elsewhere)").to_owned(),
            Current::Unknown(_) => tr("unknown").to_owned(),
            Current::Found { version, .. } => version.clone(),
        }
    }
}

/// The tool `name` in `dir`; one elsewhere (next to the program, in the PATH) is noted.
fn installed(dir: &Path, name: &str) -> Current {
    let path = dir.join(exe_name(name));
    if path.is_file() {
        return match probe(name, &path) {
            Some(version) => Current::Found { path, version },
            None => Current::Unknown(path),
        };
    }
    match find_elsewhere(dir, name) {
        Some(path) => {
            let version = probe(name, &path);
            Current::Elsewhere { path, version }
        }
        None => Current::Missing,
    }
}

fn find_elsewhere(skip: &Path, name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(dir);
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs.into_iter()
        .filter(|d| !d.as_os_str().is_empty() && d != skip)
        .map(|d| d.join(exe_name(name)))
        .find(|p| p.is_file())
}

// --- sources ---

/// Where a job gets its files from.
#[derive(Clone, Debug)]
enum Source {
    /// BtbN's ffmpeg builds (ffmpeg and ffprobe in one archive). `tag` is `linux64` or `win64`.
    Btbn { tag: &'static str },
    /// martin-riedl.de redirect to the latest build of one program.
    MacUrl(String),
    /// A single binary of the latest release of pcrlnd/sox-builds.
    Sox { asset: &'static str },
}

impl Source {
    /// How many numbers of the versions are compared: BtbN names its builds by the branch (`n9.0`).
    fn depth(&self) -> usize {
        if matches!(self, Source::Btbn { .. }) { 2 } else { usize::MAX }
    }

    /// Whether an installed version string comes from the build scheme of this source, so it can
    /// be compared with the latest version. A distro or git build does not: it is replaced.
    fn same_scheme(&self, installed: &str) -> bool {
        let installed = installed.trim();
        match self {
            // `n9.0.2-982-g836df4e858-2026...`
            Source::Btbn { .. } => installed.strip_prefix('n').is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_ascii_digit()) && numbers(installed).is_some() && rest.contains('-')
            }),
            // `9.0.2-https://www.martin-riedl.de`
            Source::MacUrl(_) => {
                installed.starts_with(|c: char| c.is_ascii_digit())
                    && numbers(installed).is_some()
                    && installed.contains("-https://www.martin")
            }
            Source::Sox { .. } => true,
        }
    }
}

/// The ffmpeg/ffprobe URL of martin-riedl.de for the architecture hdsync runs on.
fn macos_url(platform: Platform, tool: &str) -> Option<String> {
    let arch = match platform.arch {
        Arch::Aarch64 => "arm64",
        Arch::X86_64 => "amd64",
        Arch::Other => return None,
    };
    Some(format!("{MACOS_FFMPEG}/{arch}/release/{tool}.zip"))
}

/// `linux64` / `win64` in the names of the BtbN builds.
fn btbn_tag(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X86_64) => Some("linux64"),
        (Os::Windows, Arch::X86_64) => Some("win64"),
        _ => None,
    }
}

/// The asset of pcrlnd/sox-builds for the platform (macOS has one universal binary).
fn sox_asset(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X86_64) => Some("sox-linux-x86_64"),
        (Os::Windows, Arch::X86_64) => Some("sox-windows-x86_64.exe"),
        (Os::MacOs, Arch::X86_64 | Arch::Aarch64) => Some("sox-macos-universal"),
        _ => None,
    }
}

/// The version of `ffmpeg-nX.Y-latest-<tag>-gpl-X.Y.<tar.xz|zip>`, if `name` is exactly such a
/// stable build (no master, lgpl, shared or other platform).
fn btbn_version(name: &str, tag: &str) -> Option<Vec<u64>> {
    let rest = name.strip_prefix("ffmpeg-n")?;
    let (version, rest) = rest.split_once("-latest-")?;
    let rest = rest.strip_prefix(tag)?.strip_prefix("-gpl-")?;
    let ext = rest.strip_prefix(version)?.strip_prefix('.')?;
    if ext != "tar.xz" && ext != "zip" {
        return None;
    }
    let parts: Option<Vec<u64>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() >= 2)
}

/// The stable GPL static build with the highest version.
fn pick_btbn<'a>(names: &[&'a str], tag: &str) -> Option<&'a str> {
    names.iter().filter_map(|&n| btbn_version(n, tag).map(|v| (v, n))).max_by(|a, b| a.0.cmp(&b.0)).map(|(_, n)| n)
}

// --- checksums and releases ---

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The SHA-256 of `name` out of a checksum file: `<hex>  name` lines (sha256sum format), or a
/// bare `<hex>`.
fn parse_sha256(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        let Some(hash) = tokens.next().filter(|h| is_sha256(h)) else { continue };
        match tokens.next() {
            None => return Some(hash.to_ascii_lowercase()),
            Some(file) => {
                let file = file.trim_start_matches('*').trim_start_matches("./");
                if file == name {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// The last path segment of a URL, without any `?query` or `#fragment`.
fn url_file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/').next().unwrap_or(path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[derive(Clone, Debug)]
struct Asset {
    name: String,
    url: String,
    digest: Option<String>,
}

struct Release {
    tag: String,
    assets: Vec<Asset>,
}

/// The tag and assets out of the JSON of a GitHub release.
fn parse_release(text: &str, repo: &str) -> Result<Release, String> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| trf!("a release of {repo} has no assets", repo))?;
    let field = |a: &serde_json::Value, key: &str| a.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let assets = assets
        .iter()
        .filter_map(|a| Some(Asset { name: field(a, "name")?, url: field(a, "browser_download_url")?, digest: field(a, "digest") }))
        .collect();
    Ok(Release { tag: field(&json, "tag_name").unwrap_or_default(), assets })
}

/// The tag and asset names out of the JSON of a GitHub release.
pub fn parse_release_names(text: &str) -> Result<(String, Vec<String>), String> {
    let r = parse_release(text, tr("the repository"))?;
    Ok((r.tag, r.assets.into_iter().map(|a| a.name).collect()))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .accept_encoding("identity")
        .user_agent(concat!("hdsync/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    agent.get(url).header("Accept", "application/vnd.github+json, */*").call().map_err(|e| e.to_string())
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
    get(agent, url)?.body_mut().read_to_string().map_err(|e| e.to_string())
}

/// Reads a release of `repo`: `which` is "latest" (GitHub's latest release) or
/// "tags/latest" (the release tagged `latest`).
fn release(agent: &ureq::Agent, repo: &str, which: &str) -> Result<Release, String> {
    let text = get_text(agent, &format!("{GITHUB_API}/{repo}/releases/{which}"))
        .map_err(|e| trf!("cannot read the release {which} of {repo}: {error}", which, repo, error = e))?;
    parse_release(&text, repo)
}

/// What a download is: an archive to unpack, or the program itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    TarXz,
    Zip,
    Raw,
}

impl Kind {
    fn of(name: &str) -> Kind {
        if name.ends_with(".tar.xz") {
            Kind::TarXz
        } else if name.ends_with(".zip") {
            Kind::Zip
        } else {
            Kind::Raw
        }
    }
}

/// Where the expected SHA-256 of a download comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Checksum {
    Known(String),
    /// A text file with the hash of `name`.
    Url { url: String, name: String },
    /// `<final URL after the redirects>.sha256`
    NextToFinalUrl,
}

#[derive(Clone, Debug)]
struct Plan {
    url: String,
    kind: Kind,
    checksum: Checksum,
}

/// The plan for an asset of a GitHub release: a `.sha256` file next to it, else the checksum list
/// of the release (`list`), else the digest GitHub computed. No checksum: an error.
fn plan_for_asset(assets: &[Asset], asset: &Asset, list: Option<&str>) -> Result<Plan, String> {
    let find = |name: &str| assets.iter().find(|a| a.name == name);
    let checksum = if let Some(side) = find(&format!("{}.sha256", asset.name)) {
        Checksum::Url { url: side.url.clone(), name: asset.name.clone() }
    } else if let Some(list) = list.and_then(find) {
        Checksum::Url { url: list.url.clone(), name: asset.name.clone() }
    } else if let Some(hash) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).filter(|h| is_sha256(h)) {
        Checksum::Known(hash.to_ascii_lowercase())
    } else {
        return Err(trf!("no SHA-256 is published for {name}", name = asset.name));
    };
    Ok(Plan { url: asset.url.clone(), kind: Kind::of(&asset.name), checksum })
}

/// `v14.9.0.1` as `14.9.0.1`, `None` if it is not a version number.
fn clean_version(tag: &str) -> Option<String> {
    let version = tag.trim().trim_start_matches('v');
    numbers(version).map(|_| version.to_owned())
}

/// The version in the final URL of a martin-riedl download (`.../arm64/1789931890_9.0.2/ffmpeg.zip`).
fn macos_url_version(final_url: &str) -> Option<String> {
    let path = final_url.split(['?', '#']).next()?;
    let folder = path.rsplit('/').nth(1)?;
    clean_version(folder.split_once('_')?.1)
}

/// The version from the `Location` of a 3xx answer.
fn redirect_version(status: u16, location: Option<&str>) -> Option<String> {
    if !(300..400).contains(&status) {
        return None;
    }
    macos_url_version(location?)
}

/// A download plan and the version it gets (`None`: not known beforehand).
#[derive(Clone, Debug)]
struct Resolved {
    plan: Plan,
    latest: Option<String>,
}

fn resolve(agent: &ureq::Agent, source: &Source) -> Result<Resolved, String> {
    match source {
        Source::Btbn { tag } => {
            // GitHub's latest release is a dated autobuild whose asset names carry the git
            // version; only the release tagged `latest` has the `ffmpeg-nX.Y-latest-...` names.
            let release = release(agent, BTBN_REPO, "tags/latest")?;
            let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            let name = pick_btbn(&names, tag).ok_or_else(|| trf!("no stable {tag} GPL build in the release tagged latest of {repo}", tag, repo = BTBN_REPO))?;
            let asset = release.assets.iter().find(|a| a.name == name).expect("picked asset");
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, Some("checksums.sha256"))?,
                latest: btbn_version(name, tag).map(|v| v.iter().map(u64::to_string).collect::<Vec<_>>().join(".")),
            })
        }
        Source::Sox { asset: wanted } => {
            let release = release(agent, SOX_REPO, "latest")?;
            let asset = release
                .assets
                .iter()
                .find(|a| a.name == *wanted)
                .ok_or_else(|| trf!("no {asset} asset in the latest release of {repo}", asset = wanted, repo = SOX_REPO))?;
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, Some("SHA256SUMS"))?,
                latest: clean_version(&release.tag),
            })
        }
        Source::MacUrl(url) => {
            // The redirect to the current build carries its version. Ask with GET and do not
            // follow it: the server answers HEAD on /redirect/ with 404.
            let latest = agent
                .get(url)
                .config()
                .max_redirects(0)
                .http_status_as_error(false)
                .build()
                .call()
                .ok()
                .and_then(|r| {
                    let location = r.headers().get("location").and_then(|v| v.to_str().ok());
                    redirect_version(r.status().as_u16(), location)
                });
            Ok(Resolved { plan: Plan { url: url.clone(), kind: Kind::Zip, checksum: Checksum::NextToFinalUrl }, latest })
        }
    }
}

// --- what to do ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    /// Installed, but the latest version is not known: fetched anyway.
    Download,
    UpToDate,
    /// The installed version is newer than the release: never downgraded.
    Newer,
    /// No build for this platform.
    Unavailable,
    Failed,
}

impl Action {
    pub fn text(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
            Action::Download => "download",
            Action::UpToDate => "up to date",
            Action::Newer => "newer than the release",
            Action::Unavailable => "not available",
            Action::Failed => "failed",
        }
    }

    pub fn todo(self) -> bool {
        matches!(self, Action::Install | Action::Update | Action::Download)
    }
}

fn decide(current: &Current, latest: Option<&str>, source: &Source) -> Action {
    let have = match current {
        Current::Missing | Current::Elsewhere { .. } => return Action::Install,
        Current::Unknown(_) => None,
        Current::Found { version, .. } => Some(version.as_str()).filter(|v| source.same_scheme(v)),
    };
    let Some(want) = latest else { return Action::Download };
    let Some(have) = have else { return Action::Update };
    let (Some(have_n), Some(want_n)) = (numbers(have), numbers(want)) else { return Action::Update };
    match cmp_numbers(&have_n, &want_n, source.depth()) {
        Ordering::Greater => Action::Newer,
        Ordering::Equal => Action::UpToDate,
        Ordering::Less => Action::Update,
    }
}

/// One tool of the check.
#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub name: &'static str,
    pub current: Current,
    pub latest: Option<String>,
    pub action: Action,
    pub error: Option<String>,
    /// Index into [`Check::jobs`].
    pub job: usize,
}

/// What one download gets: the tools (indexes into [`Check::tools`]) it fills.
pub struct Job {
    pub tools: Vec<usize>,
    /// `None`: no build for the platform.
    resolved: Option<Result<Resolved, String>>,
}

/// What is installed, what is the latest and what a download would do.
pub struct Check {
    pub dir: PathBuf,
    pub platform: Platform,
    pub tools: Vec<ToolInfo>,
    pub jobs: Vec<Job>,
}

fn jobs_for(platform: Platform) -> Vec<(Vec<usize>, Option<Source>)> {
    let ffmpeg_jobs = if platform.os == Os::MacOs {
        vec![
            (vec![0], macos_url(platform, "ffmpeg").map(Source::MacUrl)),
            (vec![1], macos_url(platform, "ffprobe").map(Source::MacUrl)),
        ]
    } else {
        vec![(vec![0, 1], btbn_tag(platform).map(|tag| Source::Btbn { tag }))]
    };
    let mut jobs = ffmpeg_jobs;
    jobs.push((vec![2], sox_asset(platform).map(|asset| Source::Sox { asset })));
    jobs
}

/// Looks at what is installed in `dir` and asks for the latest versions (all at the same time).
/// `force`: everything that can be downloaded is, up to date or not.
pub fn check(platform: Platform, dir: &Path, force: bool) -> Check {
    for name in NAMES {
        let _ = std::fs::remove_file(with_suffix(&dir.join(exe_name(name)), ".old"));
    }
    let plans = jobs_for(platform);
    let (currents, resolved) = std::thread::scope(|scope| {
        let probes: Vec<_> = NAMES.iter().map(|&name| scope.spawn(move || installed(dir, name))).collect();
        let lookups: Vec<_> = plans
            .iter()
            .map(|(_, source)| {
                let source = source.clone();
                scope.spawn(move || source.map(|s| (resolve(&agent(), &s), s)))
            })
            .collect();
        let currents: Vec<Current> = probes.into_iter().map(|h| h.join().expect("version probe")).collect();
        let resolved: Vec<_> = lookups.into_iter().map(|h| h.join().expect("release lookup")).collect();
        (currents, resolved)
    });
    let mut tools: Vec<ToolInfo> = NAMES
        .iter()
        .zip(currents)
        .map(|(&name, current)| ToolInfo { name, current, latest: None, action: Action::Unavailable, error: None, job: 0 })
        .collect();
    let mut jobs = Vec::new();
    for (j, ((indexes, _), lookup)) in plans.into_iter().zip(resolved).enumerate() {
        match lookup {
            None => {
                for &i in &indexes {
                    tools[i].job = j;
                }
                jobs.push(Job { tools: indexes, resolved: None });
            }
            Some((result, source)) => {
                for &i in &indexes {
                    tools[i].job = j;
                    match &result {
                        Err(e) => {
                            tools[i].action = Action::Failed;
                            tools[i].error = Some(e.clone());
                        }
                        Ok(found) => {
                            tools[i].latest = found.latest.clone();
                            tools[i].action = decide(&tools[i].current, found.latest.as_deref(), &source);
                        }
                    }
                }
                // an archive that holds several tools is downloaded whole
                if indexes.iter().any(|&i| tools[i].action.todo()) {
                    for &i in &indexes {
                        if !tools[i].action.todo() && tools[i].action != Action::Failed {
                            tools[i].action = Action::Update;
                        }
                    }
                }
                if force && result.is_ok() {
                    for &i in &indexes {
                        tools[i].action = if matches!(tools[i].current, Current::Found { .. } | Current::Unknown(_)) {
                            Action::Update
                        } else {
                            Action::Install
                        };
                    }
                }
                jobs.push(Job { tools: indexes, resolved: Some(result) });
            }
        }
    }
    Check { dir: dir.to_path_buf(), platform, tools, jobs }
}

impl Check {
    /// Whether the job can be run (it has a build and its release could be read).
    pub fn job_available(&self, job: usize) -> bool {
        matches!(self.jobs[job].resolved, Some(Ok(_)))
    }

    /// Whether some tool of the job is missing or out of date.
    pub fn job_todo(&self, job: usize) -> bool {
        self.jobs[job].tools.iter().any(|&i| self.tools[i].action.todo())
    }

    /// Downloads the job's tools into [`Check::dir`], showing the progress in `rows` (one per
    /// tool, in [`NAMES`] order). Blocks; the result is per tool of the job, in order.
    pub fn run_job(&self, job: usize, rows: &[Arc<Row>], cancel: &AtomicBool) -> Vec<Result<(), String>> {
        let job = &self.jobs[job];
        let job_rows: Vec<&Row> = job.tools.iter().map(|&i| rows[i].as_ref()).collect();
        let results = match &job.resolved {
            Some(Ok(found)) => run_job(&self.dir, found, &job_rows, cancel),
            Some(Err(e)) => job_rows.iter().map(|_| Err(e.clone())).collect(),
            None => job_rows.iter().map(|_| Err(trf!("not available for {platform}", platform = self.platform.describe()))).collect(),
        };
        for (row, result) in job_rows.iter().zip(&results) {
            row.finish(result);
        }
        results
    }
}

// --- progress ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Downloading,
    Unpacking,
    Done,
    Failed,
    Cancelled,
}

impl Status {
    pub fn running(self) -> bool {
        matches!(self, Status::Downloading | Status::Unpacking)
    }

    pub fn text(self) -> &'static str {
        match self {
            Status::Idle => "",
            Status::Downloading => tr("downloading..."),
            Status::Unpacking => tr("unpacking..."),
            Status::Done => tr("done"),
            Status::Failed => tr("failed"),
            Status::Cancelled => tr("cancelled"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RowState {
    pub status: Status,
    pub done: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
    /// Share of the bar that is the download (1 when there is nothing to unpack).
    share: f64,
}

impl RowState {
    /// Position of the bar (0 to 1); `None` while the size is unknown.
    pub fn fraction(&self) -> Option<f64> {
        let part = |total: u64| if total == 0 { 1.0 } else { (self.done as f64 / total as f64).clamp(0.0, 1.0) };
        match self.status {
            Status::Idle | Status::Failed | Status::Cancelled => None,
            Status::Downloading => self.total.map(|t| part(t) * self.share),
            Status::Unpacking => self.total.map(|t| self.share + part(t) * (1.0 - self.share)),
            Status::Done => Some(1.0),
        }
    }
}

/// The progress of one tool, shared between the thread that downloads and the display.
pub struct Row {
    pub name: &'static str,
    state: Mutex<RowState>,
}

impl Row {
    pub fn new(name: &'static str) -> Row {
        Row { name, state: Mutex::new(RowState { status: Status::Idle, done: 0, total: None, error: None, share: DOWNLOAD_SHARE }) }
    }

    pub fn snapshot(&self) -> RowState {
        self.state.lock().expect("row state").clone()
    }

    /// Forgets a finished download (a running one stays).
    pub fn reset(&self) {
        let mut s = self.state.lock().expect("row state");
        if !s.status.running() {
            s.status = Status::Idle;
            s.error = None;
        }
    }

    fn begin(&self, share: f64) {
        *self.state.lock().expect("row state") =
            RowState { status: Status::Downloading, done: 0, total: None, error: None, share };
    }

    fn progress(&self, status: Status, done: u64, total: Option<u64>) {
        let mut s = self.state.lock().expect("row state");
        s.status = status;
        s.done = done;
        s.total = total;
    }

    fn finish(&self, result: &Result<(), String>) {
        let mut s = self.state.lock().expect("row state");
        match result {
            Ok(()) => s.status = Status::Done,
            Err(e) if e == CANCELLED => s.status = Status::Cancelled,
            Err(e) => {
                s.status = Status::Failed;
                s.error = Some(e.clone());
            }
        }
    }
}

// --- downloading ---

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// A file that is removed when dropped (a no-op once it was renamed into place).
struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(dir: &Path, tag: &str, ext: &str) -> TempFile {
        TempFile { path: dir.join(format!(".hdsync-tools-{}-{tag}.{ext}", std::process::id())) }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(AtomicOrdering::Relaxed) { Err(CANCELLED.to_owned()) } else { Ok(()) }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Renames `part` over `dest`. On Windows a running or locked program can't be overwritten, but
/// it can be renamed: the old file is moved aside to `<dest>.old` (removed at the next check).
fn install_file(part: &Path, dest: &Path) -> Result<(), String> {
    make_executable(part).map_err(|e| trf!("cannot set permissions of {path}: {error}", path = part.display(), error = e))?;
    let Err(first) = std::fs::rename(part, dest) else { return Ok(()) };
    if !cfg!(windows) || !dest.exists() {
        return Err(trf!("cannot replace {path}: {error}", path = dest.display(), error = first));
    }
    let old = with_suffix(dest, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(dest, &old).map_err(|e| trf!("cannot replace {path} (is it running?): {error}", path = dest.display(), error = e))?;
    if let Err(e) = std::fs::rename(part, dest) {
        let _ = std::fs::rename(&old, dest);
        return Err(trf!("cannot replace {path}: {error}", path = dest.display(), error = e));
    }
    Ok(())
}

struct Transfer {
    body: ureq::Body,
    total: Option<u64>,
    final_url: String,
}

fn start(agent: &ureq::Agent, url: &str) -> Result<Transfer, String> {
    let response = get(agent, url)?;
    let final_url = response.get_uri().to_string();
    let total = response.body().content_length();
    Ok(Transfer { body: response.into_parts().1, total, final_url })
}

/// Reads the body in a thread so a stalled connection can be given up on.
fn spawn_reader(body: ureq::Body) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut reader = body.into_reader();
        loop {
            let mut buf = vec![0u8; CHUNK];
            match reader.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    buf.truncate(n);
                    if tx.send(Ok(buf)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
    });
    rx
}

/// Downloads the plan's file into `dest` and verifies its SHA-256.
fn fetch(agent: &ureq::Agent, plan: &Plan, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64, Option<u64>)) -> Result<(), String> {
    let transfer = start(agent, &plan.url)?;
    let expected = match &plan.checksum {
        Checksum::Known(hash) => hash.clone(),
        Checksum::Url { url, name } => {
            let text = get_text(agent, url).map_err(|e| trf!("cannot read the checksum: {error}", error = e))?;
            parse_sha256(&text, name).ok_or(tr("no SHA-256 for the download in the checksum file"))?
        }
        Checksum::NextToFinalUrl => {
            let url = format!("{}.sha256", transfer.final_url);
            let text = get_text(agent, &url).map_err(|e| trf!("cannot read the checksum: {error}", error = e))?;
            parse_sha256(&text, url_file_name(&transfer.final_url)).ok_or(tr("the checksum file has no SHA-256"))?
        }
    };
    let total = transfer.total;
    progress(0, total);
    let rx = spawn_reader(transfer.body);
    let mut out = BufWriter::with_capacity(1 << 20, File::create(dest).map_err(|e| trf!("cannot write {path}: {error}", path = dest.display(), error = e))?);
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut idle = std::time::Instant::now();
    loop {
        check_cancel(cancel)?;
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(chunk)) => {
                hasher.update(&chunk);
                out.write_all(&chunk).map_err(|e| trf!("cannot write {path}: {error}", path = dest.display(), error = e))?;
                received += chunk.len() as u64;
                progress(received, total);
                idle = std::time::Instant::now();
            }
            Ok(Err(e)) => return Err(trf!("download failed: {error}", error = e)),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if idle.elapsed() >= IDLE_TIMEOUT {
                    return Err(tr("download stalled (no data for 30 seconds)").to_owned());
                }
            }
        }
    }
    out.flush().map_err(|e| trf!("cannot write {path}: {error}", path = dest.display(), error = e))?;
    if let Some(total) = total
        && received != total
    {
        return Err(trf!("download incomplete ({received} of {total} bytes)", received, total));
    }
    if hex(&hasher.finalize()) != expected {
        return Err(tr("SHA-256 mismatch, the download is corrupt").to_owned());
    }
    Ok(())
}

/// A file to take out of an archive.
struct Target<'a> {
    row: &'a Row,
    dir: &'a Path,
    file: String,
    cancel: &'a AtomicBool,
}

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Copies `size` bytes of `reader` to a temp name next to the destination, then renames it into place.
fn write_entry(reader: &mut dyn Read, size: u64, target: &Target) -> Result<(), String> {
    let dest = target.dir.join(&target.file);
    let part = TempFile::new(target.dir, &target.file, "part");
    let fail = |e: io::Error| trf!("cannot write {path}: {error}", path = part.path.display(), error = e);
    let mut out = BufWriter::with_capacity(1 << 20, File::create(&part.path).map_err(fail)?);
    let mut buf = vec![0u8; CHUNK];
    let mut written = 0u64;
    target.row.progress(Status::Unpacking, 0, Some(size));
    loop {
        check_cancel(target.cancel)?;
        let n = reader.read(&mut buf).map_err(|e| trf!("cannot unpack {file}: {error}", file = target.file, error = e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(fail)?;
        written += n as u64;
        target.row.progress(Status::Unpacking, written, Some(size));
    }
    out.flush().map_err(fail)?;
    drop(out);
    install_file(&part.path, &dest)
}

fn not_found(target: &Target) -> String {
    trf!("{file} not found in the archive", file = target.file)
}

fn fail_all(targets: &[Target], message: &str) -> Vec<Result<(), String>> {
    targets.iter().map(|_| Err(message.to_owned())).collect()
}

fn unpack_tar(reader: impl Read, targets: &[Target]) -> Vec<Result<(), String>> {
    let mut results: Vec<Option<Result<(), String>>> = targets.iter().map(|_| None).collect();
    let mut archive = tar::Archive::new(reader);
    let entries = match archive.entries() {
        Ok(entries) => entries,
        Err(e) => return fail_all(targets, &trf!("cannot read the archive: {error}", error = e)),
    };
    for entry in entries {
        if results.iter().all(Option::is_some) {
            break;
        }
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                let message = trf!("cannot read the archive: {error}", error = e);
                for r in results.iter_mut().filter(|r| r.is_none()) {
                    *r = Some(Err(message.clone()));
                }
                break;
            }
        };
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let Ok(path) = entry.path() else { continue };
        let name = base_name(&path.to_string_lossy()).to_owned();
        let size = entry.size();
        if let Some(i) = targets.iter().enumerate().position(|(i, t)| results[i].is_none() && t.file == name) {
            results[i] = Some(write_entry(&mut entry, size, &targets[i]));
        }
    }
    results.into_iter().zip(targets).map(|(r, t)| r.unwrap_or_else(|| Err(not_found(t)))).collect()
}

fn unpack_zip(path: &Path, targets: &[Target]) -> Vec<Result<(), String>> {
    let open = || -> Result<zip::ZipArchive<BufReader<File>>, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())
    };
    let mut archive = match open() {
        Ok(a) => a,
        Err(e) => return fail_all(targets, &trf!("cannot read the archive: {error}", error = e)),
    };
    let mut names: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index_raw(i)
            && entry.is_file()
            && let Ok(name) = entry.name()
        {
            names.push((i, base_name(&name).to_owned()));
        }
    }
    targets
        .iter()
        .map(|t| {
            let (index, _) = names.iter().find(|(_, n)| *n == t.file).ok_or_else(|| not_found(t))?;
            let mut entry = archive.by_index(*index).map_err(|e| e.to_string())?;
            let size = entry.size();
            write_entry(&mut entry, size, t)
        })
        .collect()
}

fn unpack(kind: Kind, path: &Path, targets: &[Target]) -> Vec<Result<(), String>> {
    match kind {
        Kind::Zip => unpack_zip(path, targets),
        Kind::TarXz => {
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) as u32;
            let reader = File::open(path)
                .map_err(|e| e.to_string())
                .and_then(|file| lzma_rust2::XzReaderMt::new(file, false, workers).map_err(|e| e.to_string()));
            match reader {
                Ok(reader) => unpack_tar(reader, targets),
                Err(e) => fail_all(targets, &trf!("cannot read the archive: {error}", error = e)),
            }
        }
        // the download is the program itself
        Kind::Raw => targets
            .iter()
            .map(|t| {
                t.row.progress(Status::Unpacking, 1, Some(1));
                install_file(path, &t.dir.join(&t.file))
            })
            .collect(),
    }
}

/// Downloads one file and takes the programs of `rows` out of it.
fn run_job(dir: &Path, found: &Resolved, rows: &[&Row], cancel: &AtomicBool) -> Vec<Result<(), String>> {
    let all = |e: String| -> Vec<Result<(), String>> { rows.iter().map(|_| Err(e.clone())).collect() };
    let share = if found.plan.kind == Kind::Raw { 1.0 } else { DOWNLOAD_SHARE };
    for row in rows {
        row.begin(share);
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        return all(trf!("cannot create {path}: {error}", path = dir.display(), error = e));
    }
    let download = TempFile::new(dir, rows[0].name, "download");
    // fail early if the folder is not writable
    if let Err(e) = File::create(&download.path) {
        return all(trf!("cannot write to {path}: {error}", path = dir.display(), error = e));
    }
    let report = |done: u64, total: Option<u64>| {
        for row in rows {
            row.progress(Status::Downloading, done, total);
        }
    };
    if let Err(e) = fetch(&agent(), &found.plan, &download.path, cancel, &report) {
        return all(e);
    }
    for row in rows {
        row.progress(Status::Unpacking, 0, Some(1));
    }
    let targets: Vec<Target> =
        rows.iter().map(|&row| Target { row, dir, file: exe_name(row.name), cancel }).collect();
    unpack(found.plan.kind, &download.path, &targets)
}

// --- command line ---

fn format_percent(state: &RowState) -> String {
    match state.fraction() {
        Some(f) => format!("{:.0}%", f * 100.0),
        None => "...".to_owned(),
    }
}

/// `hdsync --get-tools`: downloads the missing and outdated tools into the tools folder with a
/// progress line, and returns the exit code (0: all fine, 1: something failed).
pub fn run_cli(force: bool) -> i32 {
    let platform = Platform::current();
    let Some(dir) = tools_dir() else {
        eprintln!("error: cannot find the folder of hdsync");
        return 1;
    };
    println!("Checking ffmpeg, ffprobe and sox for {}...", platform.describe());
    let check = check(platform, &dir, force);
    for t in &check.tools {
        println!("  {:<8} installed: {:<42} latest: {:<10} {}", t.name, t.current.text(), t.latest.as_deref().unwrap_or("-"), t.action.text());
    }
    let mut failed = false;
    for t in &check.tools {
        match t.action {
            Action::Failed => {
                failed = true;
                eprintln!("error: {}: {}", t.name, t.error.as_deref().unwrap_or("failed"));
            }
            Action::Unavailable => println!("note: no {} build for {}", t.name, platform.describe()),
            _ => {}
        }
    }
    let todo: Vec<usize> = (0..check.jobs.len()).filter(|&j| check.job_todo(j) && check.job_available(j)).collect();
    if todo.is_empty() {
        if !failed {
            println!("Everything is up to date.");
        }
        return i32::from(failed);
    }
    let rows: Vec<Arc<Row>> = NAMES.iter().map(|&n| Arc::new(Row::new(n))).collect();
    let cancel = AtomicBool::new(false);
    let shown: Vec<usize> = todo.iter().flat_map(|&j| check.jobs[j].tools.clone()).collect();
    let tty = io::stdout().is_terminal();
    let results = std::thread::scope(|scope| {
        let (check, rows, cancel) = (&check, &rows, &cancel);
        let handles: Vec<_> = todo.iter().map(|&j| (j, scope.spawn(move || check.run_job(j, rows, cancel)))).collect();
        let mut last = String::new();
        let mut last_status = vec![Status::Idle; NAMES.len()];
        while handles.iter().any(|(_, h)| !h.is_finished()) {
            std::thread::sleep(Duration::from_millis(200));
            if tty {
                let line: Vec<String> = shown
                    .iter()
                    .map(|&i| {
                        let s = rows[i].snapshot();
                        format!("{} {}", rows[i].name, if s.status == Status::Done { "done".to_owned() } else { format_percent(&s) })
                    })
                    .collect();
                let line = line.join("   ");
                if line != last {
                    print!("\r{line:<78}");
                    let _ = io::stdout().flush();
                    last = line;
                }
            } else {
                for &i in &shown {
                    let s = rows[i].snapshot().status;
                    if s != last_status[i] && s != Status::Idle {
                        println!("{}: {}", rows[i].name, s.text());
                    }
                    last_status[i] = s;
                }
            }
        }
        if tty {
            println!();
        }
        handles.into_iter().map(|(j, h)| (j, h.join().expect("download thread"))).collect::<Vec<_>>()
    });
    for (j, outcome) in results {
        for (&i, result) in check.jobs[j].tools.iter().zip(outcome) {
            match result {
                Ok(()) => println!("saved {} to {}", NAMES[i], dir.display()),
                Err(e) => {
                    failed = true;
                    eprintln!("error: failed to get {}: {e}", NAMES[i]);
                }
            }
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: Platform = Platform { os: Os::Linux, arch: Arch::X86_64 };
    const WINDOWS: Platform = Platform { os: Os::Windows, arch: Arch::X86_64 };
    const MAC_ARM: Platform = Platform { os: Os::MacOs, arch: Arch::Aarch64 };
    const MAC_INTEL: Platform = Platform { os: Os::MacOs, arch: Arch::X86_64 };

    fn asset(name: &str, digest: Option<&str>) -> Asset {
        Asset { name: name.to_owned(), url: format!("https://example.com/{name}"), digest: digest.map(str::to_owned) }
    }

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn tools_dir_per_platform() {
        let home = Path::new("/Users/me");
        let bundle = Path::new("/Applications/hdsync.app/Contents/MacOS/hdsync");
        assert_eq!(tools_dir_for(Os::MacOs, bundle, Some(home)), Some(PathBuf::from("/Users/me/Library/Application Support/hdsync/tools")));
        assert_eq!(tools_dir_for(Os::MacOs, bundle, None), None);
        let plain = Path::new("/usr/local/bin/hdsync");
        assert_eq!(tools_dir_for(Os::MacOs, plain, Some(home)), Some(PathBuf::from("/usr/local/bin/tools")));
        assert_eq!(tools_dir_for(Os::Linux, plain, Some(home)), Some(PathBuf::from("/usr/local/bin/tools")));
        // never into a bundle path on other systems either
        assert_eq!(tools_dir_for(Os::Linux, bundle, Some(home)), Some(PathBuf::from("/Applications/hdsync.app/Contents/MacOS/tools")));
        let win = Path::new("C:\\Users\\me\\hdsync\\hdsync.exe");
        assert_eq!(tools_dir_for(Os::Windows, win, None), win.parent().map(|p| p.join("tools")));
    }

    #[test]
    fn migration_is_skipped_for_manual_paths_in_the_folder() {
        let dir = Path::new("/opt/hd");
        assert!(config_points_into("ffmpeg_path = \"/opt/hd\"", dir));
        assert!(config_points_into("sox_path = \"/opt/hd/sox\"", dir));
        assert!(!config_points_into("ffmpeg_path = \"/opt/hd/tools\"\nsox_path = \"\"", dir));
        assert!(!config_points_into("", dir));
        assert!(!config_points_into("ffmpeg_path = \"/usr/bin\"", dir));
    }

    #[test]
    fn migration_moves_only_the_tools() {
        let base = std::env::temp_dir().join(format!("hdsync-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for f in [exe_name("ffmpeg"), exe_name("sox"), "config.toml".to_owned()] {
            std::fs::write(base.join(f), "x").unwrap();
        }
        let dir = base.join("tools");
        migrate_from(&base, &dir);
        assert!(dir.join(exe_name("ffmpeg")).is_file() && dir.join(exe_name("sox")).is_file());
        assert!(!base.join(exe_name("ffmpeg")).exists() && base.join("config.toml").is_file());
        // the folder exists now: nothing more is moved
        std::fs::write(base.join(exe_name("ffprobe")), "x").unwrap();
        migrate_from(&base, &dir);
        assert!(base.join(exe_name("ffprobe")).is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn current_platform_has_a_tools_dir() {
        assert!(tools_dir().is_some());
    }

    #[test]
    fn btbn_names() {
        assert_eq!(btbn_version("ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz", "linux64"), Some(vec![9, 0]));
        assert_eq!(btbn_version("ffmpeg-n9.0-latest-win64-gpl-9.0.zip", "win64"), Some(vec![9, 0]));
        for bad in [
            "ffmpeg-master-latest-linux64-gpl.tar.xz",
            "ffmpeg-n9.0-latest-linux64-lgpl-9.0.tar.xz",
            "ffmpeg-n9.0-latest-linux64-gpl-shared-9.0.tar.xz",
            "ffmpeg-n9.0-latest-linuxarm64-gpl-9.0.tar.xz",
            "ffmpeg-n9.0-latest-win64-gpl-9.0.tar.xz.sha256",
            "checksums.sha256",
        ] {
            assert_eq!(btbn_version(bad, "linux64"), None, "{bad}");
        }
        let names = [
            "ffmpeg-master-latest-linux64-gpl.tar.xz",
            "ffmpeg-n7.1-latest-linux64-gpl-7.1.tar.xz",
            "ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz",
            "ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz",
            "ffmpeg-n9.0-latest-win64-gpl-9.0.zip",
        ];
        assert_eq!(pick_btbn(&names, "linux64"), Some("ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz"));
        assert_eq!(pick_btbn(&names, "win64"), Some("ffmpeg-n9.0-latest-win64-gpl-9.0.zip"));
        assert_eq!(pick_btbn(&names, "linuxarm64"), None);
    }

    #[test]
    fn sources_per_platform() {
        assert_eq!(btbn_tag(LINUX), Some("linux64"));
        assert_eq!(btbn_tag(WINDOWS), Some("win64"));
        assert_eq!(btbn_tag(MAC_ARM), None);
        assert_eq!(sox_asset(LINUX), Some("sox-linux-x86_64"));
        assert_eq!(sox_asset(WINDOWS), Some("sox-windows-x86_64.exe"));
        assert_eq!(sox_asset(MAC_ARM), Some("sox-macos-universal"));
        assert_eq!(sox_asset(MAC_INTEL), Some("sox-macos-universal"));
        assert_eq!(sox_asset(Platform { os: Os::Linux, arch: Arch::Aarch64 }), None);
        assert_eq!(
            macos_url(MAC_ARM, "ffprobe").as_deref(),
            Some("https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/release/ffprobe.zip")
        );
        assert_eq!(
            macos_url(MAC_INTEL, "ffmpeg").as_deref(),
            Some("https://ffmpeg.martin-riedl.de/redirect/latest/macos/amd64/release/ffmpeg.zip")
        );
        // ffmpeg and ffprobe share one archive except on macOS
        assert_eq!(jobs_for(LINUX).iter().map(|j| j.0.clone()).collect::<Vec<_>>(), vec![vec![0, 1], vec![2]]);
        assert_eq!(jobs_for(MAC_ARM).iter().map(|j| j.0.clone()).collect::<Vec<_>>(), vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn release_json() {
        let json = format!(
            r#"{{"tag_name":"14.9.0.1","assets":[
                {{"name":"sox-linux-x86_64","browser_download_url":"https://x/sox-linux-x86_64","digest":"sha256:{HASH_A}"}},
                {{"name":"sox-macos-universal","browser_download_url":"https://x/sox-macos-universal"}},
                {{"name":"SHA256SUMS","browser_download_url":"https://x/SHA256SUMS"}}]}}"#
        );
        let release = parse_release(&json, "r").unwrap();
        assert_eq!(release.tag, "14.9.0.1");
        assert_eq!(release.assets.len(), 3);
        assert_eq!(release.assets[0].digest.as_deref(), Some(format!("sha256:{HASH_A}").as_str()));
        assert_eq!(clean_version(&release.tag).as_deref(), Some("14.9.0.1"));
        // the list of the release wins over the digest GitHub computed
        let plan = plan_for_asset(&release.assets, &release.assets[0], Some("SHA256SUMS")).unwrap();
        assert_eq!(plan.kind, Kind::Raw);
        assert_eq!(plan.checksum, Checksum::Url { url: "https://x/SHA256SUMS".into(), name: "sox-linux-x86_64".into() });
        // without a list: the digest; with neither: an error
        let plan = plan_for_asset(&release.assets, &release.assets[0], None).unwrap();
        assert_eq!(plan.checksum, Checksum::Known(HASH_A.into()));
        assert!(plan_for_asset(&release.assets, &release.assets[1], None).is_err());
        assert!(parse_release("{}", "r").is_err());
        assert!(parse_release("nonsense", "r").is_err());
    }

    #[test]
    fn archive_kinds_and_side_checksums() {
        assert_eq!(Kind::of("ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz"), Kind::TarXz);
        assert_eq!(Kind::of("ffmpeg-n9.0-latest-win64-gpl-9.0.zip"), Kind::Zip);
        assert_eq!(Kind::of("sox-windows-x86_64.exe"), Kind::Raw);
        let archive = asset("a.zip", Some(&format!("sha256:{HASH_A}")));
        let side = asset("a.zip.sha256", None);
        let plan = plan_for_asset(&[archive.clone(), side], &archive, None).unwrap();
        assert_eq!(plan.checksum, Checksum::Url { url: "https://example.com/a.zip.sha256".into(), name: "a.zip".into() });
    }

    #[test]
    fn sha256sums_format() {
        let text = format!("{HASH_A}  sox-linux-x86_64\n{HASH_B} *sox-windows-x86_64.exe\n\nnot a hash  file\n");
        assert_eq!(parse_sha256(&text, "sox-linux-x86_64").as_deref(), Some(HASH_A));
        assert_eq!(parse_sha256(&text, "sox-windows-x86_64.exe").as_deref(), Some(HASH_B));
        assert_eq!(parse_sha256(&text, "sox-macos-universal"), None);
        // a bare hash (a .sha256 file)
        assert_eq!(parse_sha256(&format!("{}\n", HASH_A.to_uppercase()), "anything").as_deref(), Some(HASH_A));
        assert_eq!(url_file_name("https://h/x/1789931890_9.0.2/ffmpeg.zip?a=b"), "ffmpeg.zip");
        assert!(is_sha256(HASH_A) && !is_sha256("abc"));
    }

    #[test]
    fn version_parsing() {
        assert_eq!(parse_ffmpeg_version("ffmpeg version n9.0.2-982-g836df4e858-20260101 Copyright (c)\nbuilt"), Some("n9.0.2-982-g836df4e858-20260101".into()));
        assert_eq!(parse_ffmpeg_version("ffprobe version 9.0.2-https://www.martin-riedl.de Copyright"), Some("9.0.2-https://www.martin-riedl.de".into()));
        assert_eq!(parse_ffmpeg_version("ffmpeg version 7.1-static https://johnvansickle.com/ffmpeg/"), Some("7.1".into()));
        assert_eq!(parse_ffmpeg_version(""), None);
        assert_eq!(parse_sox_version("sox:      SoX v14.4.2\n"), Some("14.4.2".into()));
        assert_eq!(parse_sox_version("sox_ng:   SoX_ng v14.9.0.1\n"), Some("14.9.0.1".into()));
        assert_eq!(parse_sox_version("something else"), None);
    }

    #[test]
    fn version_comparison() {
        assert_eq!(numbers("n9.0.2-982-gabc"), Some(vec![9, 0, 2]));
        assert_eq!(numbers("v14.9.0.1"), Some(vec![14, 9, 0, 1]));
        assert_eq!(numbers("9.0.2-https://www.martin-riedl.de"), Some(vec![9, 0, 2]));
        assert_eq!(numbers("9"), None);
        assert_eq!(numbers("N-123-gabc"), None);
        // numbers, not text
        assert_eq!(cmp_numbers(&[0, 9], &[0, 10], usize::MAX), Ordering::Less);
        // a missing number is 0; only `depth` numbers count
        assert_eq!(cmp_numbers(&[14, 9], &[14, 9, 0, 0], usize::MAX), Ordering::Equal);
        assert_eq!(cmp_numbers(&[14, 9], &[14, 9, 0, 1], usize::MAX), Ordering::Less);
        assert_eq!(cmp_numbers(&[9, 0, 2], &[9, 0], 2), Ordering::Equal);
    }

    #[test]
    fn what_to_do() {
        let btbn = Source::Btbn { tag: "linux64" };
        let sox = Source::Sox { asset: "sox-linux-x86_64" };
        let found = |v: &str| Current::Found { path: PathBuf::from("x"), version: v.to_owned() };
        // BtbN: 9.0.x builds are 9.0
        assert_eq!(decide(&found("n9.0.2-982-gabc-2026"), Some("9.0"), &btbn), Action::UpToDate);
        assert_eq!(decide(&found("n7.1-3-gabc-2026"), Some("9.0"), &btbn), Action::Update);
        assert_eq!(decide(&found("n10.0-3-gabc-2026"), Some("9.0"), &btbn), Action::Newer);
        // a distro build is replaced, whatever its number
        assert_eq!(decide(&found("9.0.2"), Some("9.0"), &btbn), Action::Update);
        assert_eq!(decide(&found("7.1.1-1ubuntu1"), Some("9.0"), &btbn), Action::Update);
        // sox: all numbers
        assert_eq!(decide(&found("14.9.0.1"), Some("14.9.0.1"), &sox), Action::UpToDate);
        assert_eq!(decide(&found("14.9.0"), Some("14.9.0.1"), &sox), Action::Update);
        assert_eq!(decide(&found("14.4.2"), Some("14.9.0.1"), &sox), Action::Update);
        // macOS
        let mac = Source::MacUrl("u".into());
        assert_eq!(decide(&found("9.0.2-https://www.martin-riedl.de"), Some("9.0.2"), &mac), Action::UpToDate);
        assert_eq!(decide(&found("9.0.1-https://www.martin-riedl.de"), Some("9.0.2"), &mac), Action::Update);
        assert_eq!(decide(&found("9.0.2"), Some("9.0.2"), &mac), Action::Update);
        // missing, only elsewhere (PATH): not installed by hdsync
        assert_eq!(decide(&Current::Missing, Some("1.0"), &sox), Action::Install);
        let elsewhere = Current::Elsewhere { path: PathBuf::from("/usr/bin/sox"), version: Some("14.4.2".into()) };
        assert_eq!(decide(&elsewhere, Some("14.4.2"), &sox), Action::Install);
        assert_eq!(elsewhere.text(), "not installed (elsewhere: 14.4.2)");
        // unreadable, or latest unknown
        assert_eq!(decide(&Current::Unknown(PathBuf::from("x")), Some("1.0"), &sox), Action::Update);
        assert_eq!(decide(&found("14.9.0.1"), None, &sox), Action::Download);
        assert!(Action::Install.todo() && Action::Update.todo() && !Action::UpToDate.todo() && !Action::Newer.todo());
    }

    #[test]
    fn macos_latest_version_from_the_redirect() {
        let loc = "/redirect/latest/macos/arm64/release/ffmpeg.zip";
        assert_eq!(redirect_version(307, Some(loc)), None);
        let loc = "https://ffmpeg.martin-riedl.de/download/macos/arm64/1789931890_9.0.2/ffmpeg.zip";
        assert_eq!(redirect_version(307, Some(loc)).as_deref(), Some("9.0.2"));
        assert_eq!(redirect_version(200, Some(loc)), None);
        assert_eq!(redirect_version(307, None), None);
    }

    #[test]
    fn progress_fraction() {
        let state = |status, done, total, share| RowState { status, done, total, error: None, share };
        assert_eq!(state(Status::Downloading, 50, Some(100), 0.9).fraction(), Some(0.45));
        assert_eq!(state(Status::Downloading, 50, Some(100), 1.0).fraction(), Some(0.5));
        assert_eq!(state(Status::Downloading, 50, None, 0.9).fraction(), None);
        let f = state(Status::Unpacking, 50, Some(100), 0.9).fraction().unwrap();
        assert!((f - 0.95).abs() < 1e-9);
        assert_eq!(state(Status::Done, 0, None, 0.9).fraction(), Some(1.0));
        assert_eq!(state(Status::Failed, 5, Some(10), 0.9).fraction(), None);
    }

    #[test]
    fn search_order_starts_with_the_configured_folder() {
        let dir = std::env::temp_dir();
        let dirs = search_dirs(&dir.to_string_lossy());
        assert_eq!(dirs.first(), Some(&dir));
        let mut unique = dirs.clone();
        unique.dedup();
        assert_eq!(unique, dirs);
        assert!(search_dirs("").len() <= 2);
    }

    #[cfg(unix)]
    #[test]
    fn installed_reads_the_version_of_the_tools_folder_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hdsync-tools-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("sox");
        std::fs::write(&script, "#!/bin/sh\necho 'sox:      SoX v14.9.0.1'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(installed(&dir, "sox"), Current::Found { path: script.clone(), version: "14.9.0.1".into() });
        std::fs::remove_file(&script).unwrap();
        // not there: never `Found`, whatever the PATH holds
        assert!(!matches!(installed(&dir, "sox"), Current::Found { .. } | Current::Unknown(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Real network: the latest stable GPL build of ffmpeg and ffprobe from BtbN into a scratch
    /// folder. Run with `HDSYNC_TOOLS_TEST_DIR=<folder> cargo test --release -- --ignored real_download_ffmpeg`.
    #[test]
    #[ignore]
    fn real_download_ffmpeg() {
        let dir = PathBuf::from(std::env::var("HDSYNC_TOOLS_TEST_DIR").expect("HDSYNC_TOOLS_TEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let platform = Platform::current();
        let check = check(platform, &dir, true);
        assert!(check.job_available(0), "{:?}", check.tools[0].error);
        let rows: Vec<Arc<Row>> = NAMES.iter().map(|&n| Arc::new(Row::new(n))).collect();
        let results = check.run_job(0, &rows, &AtomicBool::new(false));
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        let after = check_installed(&dir);
        assert!(matches!(after[0], Current::Found { .. }), "{after:?}");
        assert!(matches!(after[1], Current::Found { .. }), "{after:?}");
    }

    /// Real network: sox from the latest release of pcrlnd/sox-builds (needs that release).
    #[test]
    #[ignore]
    fn real_download_sox() {
        let dir = PathBuf::from(std::env::var("HDSYNC_TOOLS_TEST_DIR").expect("HDSYNC_TOOLS_TEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let platform = Platform::current();
        let check = check(platform, &dir, true);
        let job = check.tools[2].job;
        assert!(check.job_available(job), "{:?}", check.tools[2].error);
        let rows: Vec<Arc<Row>> = NAMES.iter().map(|&n| Arc::new(Row::new(n))).collect();
        let results = check.run_job(job, &rows, &AtomicBool::new(false));
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert!(matches!(installed(&dir, "sox"), Current::Found { .. }));
    }

    fn check_installed(dir: &Path) -> Vec<Current> {
        NAMES.iter().map(|n| installed(dir, n)).collect()
    }
}
