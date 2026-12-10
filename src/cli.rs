//! The command line: parsing and the colored help.

use crate::{console, markup};
use std::ffi::OsString;
use std::path::PathBuf;

pub struct Args {
    pub files: Vec<PathBuf>,
    pub get_tools: bool,
    pub force: bool,
    /// -wb: overrides WGPU_BACKEND and hdsync's default.
    pub backends: Option<eframe::wgpu::Backends>,
    /// -wp: overrides WGPU_POWER_PREF.
    pub power: Option<eframe::wgpu::PowerPreference>,
    /// -wd (Windows only): overrides WGPU_DX12_PRESENTATION_SYSTEM.
    #[cfg(windows)]
    pub dx12_present: Option<eframe::wgpu::Dx12SwapchainKind>,
}

/// The graphics backends that can be chosen with -wb on this OS.
#[cfg(windows)]
const BACKEND_NAMES: &[&str] = &["dx12", "vulkan", "gl"];
#[cfg(target_os = "macos")]
const BACKEND_NAMES: &[&str] = &["metal"];
#[cfg(not(any(windows, target_os = "macos")))]
const BACKEND_NAMES: &[&str] = &["vulkan", "gl"];

fn backend_from_name(name: &str) -> Option<eframe::wgpu::Backends> {
    use eframe::wgpu::Backends;
    if !BACKEND_NAMES.contains(&name) {
        return None;
    }
    Some(match name {
        "dx12" => Backends::DX12,
        "vulkan" => Backends::VULKAN,
        "metal" => Backends::METAL,
        "gl" => Backends::GL,
        _ => return None,
    })
}

fn invalid_choice(opt: &str, value: &str, choices: &str) -> ! {
    usage_error(&format!(
        "argument {opt}: invalid choice: '{}' (choose from {choices})",
        markup::escape(value)
    ))
}

fn parse_backends(value: &str) -> eframe::wgpu::Backends {
    const OPT: &str = "-wb/--wgpu-backend";
    let mut backends = eframe::wgpu::Backends::empty();
    for item in value.split(',') {
        match backend_from_name(&item.trim().to_lowercase()) {
            Some(b) => backends |= b,
            None => invalid_choice(OPT, item.trim(), &BACKEND_NAMES.join(", ")),
        }
    }
    backends
}

fn parse_power(value: &str) -> eframe::wgpu::PowerPreference {
    use eframe::wgpu::PowerPreference;
    match value.to_lowercase().as_str() {
        "low" => PowerPreference::LowPower,
        "high" => PowerPreference::HighPerformance,
        "none" => PowerPreference::None,
        _ => invalid_choice("-wp/--wgpu-power", value, "low, high, none"),
    }
}

#[cfg(windows)]
fn parse_dx12_present(value: &str) -> eframe::wgpu::Dx12SwapchainKind {
    use eframe::wgpu::Dx12SwapchainKind;
    match value.to_lowercase().as_str() {
        "visual" => Dx12SwapchainKind::DxgiFromVisual,
        "hwnd" => Dx12SwapchainKind::DxgiFromHwnd,
        _ => invalid_choice("-wd/--wgpu-dx12-present", value, "visual, hwnd"),
    }
}

fn is_value_option(name: &str) -> bool {
    match name {
        "-wb" | "--wgpu-backend" | "-wp" | "--wgpu-power" => true,
        #[cfg(windows)]
        "-wd" | "--wgpu-dx12-present" => true,
        _ => false,
    }
}

/// The value of an option: the part after `=`, else the next argument.
fn take_value(
    inline: Option<String>,
    rest: &mut impl Iterator<Item = OsString>,
    opt: &str,
) -> String {
    if let Some(v) = inline {
        return v;
    }
    match rest.next() {
        Some(v) => v.to_string_lossy().into_owned(),
        None => usage_error(&format!("argument {opt}: expected one argument")),
    }
}

/// Reads the command line. Prints help and the version and exits itself, and
/// exits with 2 on a usage error.
pub fn parse() -> Args {
    let mut args = Args {
        files: Vec::new(),
        get_tools: false,
        force: false,
        backends: None,
        power: None,
        #[cfg(windows)]
        dx12_present: None,
    };
    let mut rest = std::env::args_os().skip(1);
    while let Some(arg) = rest.next() {
        let Some(a) = arg.to_str() else {
            args.files.push(PathBuf::from(arg));
            continue;
        };
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if is_value_option(n) => (n, Some(v.to_string())),
            _ => (a, None),
        };
        match name {
            "-h" | "--help" | "/?" => {
                print_help();
                std::process::exit(0);
            }
            "-v" | "--version" => {
                console::log(format!("hdsync {}", crate::app::VERSION));
                std::process::exit(0);
            }
            "-gt" | "--get-tools" => args.get_tools = true,
            "--force" => args.force = true,
            "-wb" | "--wgpu-backend" => {
                let v = take_value(inline, &mut rest, "-wb/--wgpu-backend");
                args.backends = Some(parse_backends(&v));
            }
            "-wp" | "--wgpu-power" => {
                let v = take_value(inline, &mut rest, "-wp/--wgpu-power");
                args.power = Some(parse_power(&v));
            }
            #[cfg(windows)]
            "-wd" | "--wgpu-dx12-present" => {
                let v = take_value(inline, &mut rest, "-wd/--wgpu-dx12-present");
                args.dx12_present = Some(parse_dx12_present(&v));
            }
            // Added by macOS when started from Finder.
            _ if a.starts_with("-psn_") => {}
            _ if a.starts_with('-') && a.len() > 1 => {
                usage_error(&format!("unrecognized arguments: {}", markup::escape(a)));
            }
            _ => args.files.push(PathBuf::from(a)),
        }
    }
    if args.get_tools {
        if !args.files.is_empty() {
            usage_error("-gt/--get-tools takes no files");
        }
    } else if args.force {
        usage_error("--force only works with -gt/--get-tools");
    }
    if args.files.len() > 2 {
        usage_error("too many files (at most 2)");
    }
    args
}

/// `[bold color(231)]text[/bold color(231)]`: a metavar or literal value.
fn m(text: &str) -> String {
    format!("[bold color(231)]{text}[/bold color(231)]")
}

/// `[green]text[/green]`: a flag.
fn g(text: &str) -> String {
    format!("[green]{text}[/green]")
}

/// Description column of the FILES and FLAGS sections.
const DESC_COL: usize = 28;

/// One row: `head` (markup, `width` visible columns) and the description
/// lines. A long head puts the description on the next line.
fn row(head: &str, width: usize, desc: &[String]) -> String {
    let indent = " ".repeat(DESC_COL);
    let body = desc.join(&format!("\n{indent}"));
    if width >= DESC_COL - 2 {
        format!("  {head}\n{indent}{body}")
    } else {
        format!("  {head}{}{body}", " ".repeat(DESC_COL - 2 - width))
    }
}

fn options_line(names: &[&str]) -> String {
    let list: Vec<String> = names.iter().map(|n| m(n)).collect();
    format!(
        "[underline magenta]options:[/underline magenta] {}",
        list.join(" / ")
    )
}

fn default_line(value: &str) -> String {
    format!("[underline magenta]default:[/underline magenta] {value}")
}

/// The title and the USAGE lines.
fn usage() -> String {
    let wd = if cfg!(windows) {
        format!(" [{} {}]", g("-wd"), m("MODE"))
    } else {
        String::new()
    };
    format!(
        "[bold cyan]hdsync[/bold cyan] {ver}\n\n\
         [yellow]USAGE[/yellow]: [bold cyan]hdsync[/bold cyan] [{h}] [{v}] [{gt} [{force}]] \
         [{wb} {backend}] [{wp} {pref}]{wd}\n\
         {pad}[{original} [{second}] | {project}]",
        ver = crate::app::VERSION,
        h = g("-h"),
        v = g("-v"),
        gt = g("-gt"),
        force = g("--force"),
        wb = g("-wb"),
        backend = m("BACKEND"),
        wp = g("-wp"),
        pref = m("PREF"),
        pad = " ".repeat(14),
        original = m("ORIGINAL"),
        second = m("SECOND"),
        project = m("PROJECT"),
    )
}

/// The whole help in markup (without the outer `[not bold white]`).
fn help() -> String {
    let files = [
        row(&m("ORIGINAL"), 8, &["the original track".to_string()]),
        row(
            &m("SECOND"),
            6,
            &["the second track, compared with the original".to_string()],
        ),
        row(
            &m("PROJECT"),
            7,
            &[
                "a .hdsync project file written by Export: opens".to_string(),
                "both tracks and restores the cuts".to_string(),
            ],
        ),
    ]
    .join("\n");

    #[cfg(windows)]
    let backend_default = m("dx12");
    #[cfg(target_os = "macos")]
    let backend_default = m("metal");
    #[cfg(not(any(windows, target_os = "macos")))]
    let backend_default = format!("wgpu's choice ({}, else {})", m("vulkan"), m("gl"));

    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut flags = vec![
        row(
            &format!("{}, {}", g("-h"), g("--help")),
            10,
            &["show this help message.".to_string()],
        ),
        row(
            &format!("{}, {}", g("-v"), g("--version")),
            13,
            &["show the version.".to_string()],
        ),
        row(
            &format!("{}, {}", g("-gt"), g("--get-tools")),
            16,
            &[
                "download ffmpeg, ffprobe and sox, only what is".to_string(),
                "missing or out of date, then exit; Linux: the".to_string(),
                "tools folder next to hdsync; the macOS app:".to_string(),
                "~/Library/Application Support/hdsync/tools".to_string(),
            ],
        ),
        row(
            &g("--force"),
            7,
            &[format!("with {}: download all of them again", g("-gt"))],
        ),
        row(
            &format!("{}, {} {}", g("-wb"), g("--wgpu-backend"), m("BACKEND")),
            27,
            &[
                options_line(BACKEND_NAMES),
                default_line(&backend_default),
                "graphics backend, several separated by commas let".to_string(),
                format!("wgpu choose, overrides {}", m("WGPU_BACKEND")),
            ],
        ),
        row(
            &format!("{}, {} {}", g("-wp"), g("--wgpu-power"), m("PREF")),
            22,
            &[
                options_line(&["low", "high", "none"]),
                default_line(&m("high")),
                format!(
                    "which GPU to use: {} prefers the integrated one,",
                    m("low")
                ),
                format!(
                    "{} the dedicated one, overrides {}",
                    m("high"),
                    m("WGPU_POWER_PREF")
                ),
            ],
        ),
    ];
    #[cfg(windows)]
    flags.push(row(
        &format!(
            "{}, {} {}",
            g("-wd"),
            g("--wgpu-dx12-present"),
            m("MODE")
        ),
        29,
        &[
            options_line(&["visual", "hwnd"]),
            default_line(&m("visual")),
            "how DX12 shows its frames".to_string(),
            format!("{}: DirectComposition, the window stays", m("visual")),
            "steady while it is resized".to_string(),
            format!("{}: the older swap chain, stretches the window", m("hwnd")),
            "contents while it is resized".to_string(),
            format!("overrides {}", m("WGPU_DX12_PRESENTATION_SYSTEM")),
        ],
    ));

    format!(
        "{usage}\n\n[yellow]FILES[/yellow]:\n{files}\n\n[yellow]FLAGS[/yellow]:\n{flags}\n\n\
         Ctrl+C in the console closes the window.",
        usage = usage(),
        flags = flags.join("\n"),
    )
}

/// Prints the help and returns.
pub fn print_help() {
    crate::rprintln!("[not bold white]{}[/not bold white]", help());
}

/// Prints the usage block and `hdsync: error: <message>`, then exits with 2.
/// `msg` is markup: escape any user-provided text in it.
fn usage_error(msg: &str) -> ! {
    crate::rprintln!("[not bold white]{}[/not bold white]", usage());
    crate::rprintln!("[not bold white]hdsync: error: {msg}[/not bold white]");
    std::process::exit(2);
}
