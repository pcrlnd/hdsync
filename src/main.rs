// A console program also on Windows, so a shell waits for it and shows its log
// (its manifest keeps Windows 11 24H2+ from opening a console from Explorer).

mod app;
mod config;
mod console;
mod cut;
mod export;
mod ffmpeg;
mod fps;
mod history;
mod icons;
mod loudness;
mod playback;
mod project;
mod render;
mod search;
mod source;
mod spectrum;
mod tools;
mod update;
#[cfg(test)]
mod testutil;

use eframe::egui;
use std::path::PathBuf;

const USAGE: &str = "usage: hdsync [original] [second track]
       hdsync file.hdsync
       hdsync --get-tools [--force]

Opens the files given (the first is the original, the second is compared
with it). A project file written by Export can be given instead of the two
tracks: it opens both tracks and restores the cuts. Ctrl+C in the console
closes the window.

-gt, --get-tools   Download ffmpeg, ffprobe and sox next to hdsync (inside an
                   app bundle on macOS: ~/Library/Application Support/hdsync/tools),
                   the ones that are missing or out of date, then exit.
    --force        With --get-tools: download all of them again.
-h, --help         Show this help.
-V, --version      Show the version.";

fn main() -> eframe::Result {
    console::init();
    source::migrate_legacy_cache();
    let mut files: Vec<PathBuf> = Vec::new();
    let (mut get_tools, mut force) = (false, false);
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("-h" | "--help" | "/?") => {
                console::log(USAGE);
                return Ok(());
            }
            Some("-V" | "--version") => {
                console::log(format!("hdsync {}", app::VERSION));
                return Ok(());
            }
            Some("-gt" | "--get-tools") => get_tools = true,
            Some("--force") => force = true,
            // Added by macOS when started from Finder.
            Some(a) if a.starts_with("-psn_") => {}
            Some(a) if a.starts_with('-') && a.len() > 1 => {
                console::log(format!("unknown option: {a}

{USAGE}"));
                std::process::exit(2);
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }
    if get_tools {
        if !files.is_empty() {
            console::log(format!("--get-tools takes no files

{USAGE}"));
            std::process::exit(2);
        }
        std::process::exit(tools::run_cli(force));
    }
    if force {
        console::log(format!("--force only works with --get-tools

{USAGE}"));
        std::process::exit(2);
    }
    if files.len() > 2 {
        console::log(format!("too many files

{USAGE}"));
        std::process::exit(2);
    }
    console::log(format!("hdsync {} (Ctrl+C to quit)", app::VERSION));
    let cfg = config::Config::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("hdsync {}", app::VERSION))
        .with_app_id("hdsync")
        .with_inner_size([cfg.window_width.max(640.0), cfg.window_height.max(400.0)])
        .with_min_inner_size([640.0, 400.0])
        .with_drag_and_drop(true);
    // On macOS the icon comes from the app bundle (Assets.car / AppIcon.icns).
    // Setting a PNG would replace the adaptive light/dark/clear/tinted Dock
    // icon with a fixed picture, and setting no icon makes eframe use the egui
    // logo, so an empty icon is set, which leaves the bundle's icon alone.
    #[cfg(not(target_os = "macos"))]
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    #[cfg(target_os = "macos")]
    {
        viewport = viewport.with_icon(egui::IconData::default());
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    // Vulkan (wgpu's first choice on Windows) leaves the window blank white over
    // remote desktop tools such as RustDesk; DX12 works. WGPU_BACKEND still overrides.
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) =
            &mut options.wgpu_options.wgpu_setup
        {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        }
    }
    eframe::run_native(
        "hdsync",
        options,
        Box::new(|cc| Ok(Box::new(app::PitchApp::new(cc, files)))),
    )
}
