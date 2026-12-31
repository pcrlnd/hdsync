// A console program also on Windows, so a shell waits for it and shows its log
// (its manifest keeps Windows 11 24H2+ from opening a console from Explorer).

mod app;
mod chunked;
mod cli;
mod config;
mod console;
mod continuous;
mod cut;
mod drc;
mod export;
mod ffmpeg;
mod fps;
mod frame_export;
mod frames;
mod history;
mod i18n;
mod icons;
#[cfg(target_os = "macos")]
mod macos_open;
mod markup;
mod match_fx;
mod pitch;
mod playback;
mod project;
mod render;
mod search;
mod shell_command;
mod source;
mod spectrum;
mod tools;
mod update;
mod mpv;
mod video;
mod wave;
#[cfg(test)]
mod testutil;

use eframe::egui;

fn main() -> eframe::Result {
    #[cfg(target_os = "macos")]
    macos_open::install();
    let args = cli::parse();
    tools::migrate_legacy_tools();
    if args.get_tools {
        std::process::exit(tools::run_cli(args.force));
    }
    // After the command-line-only actions (-h, -v, -gt): only the GUI start may release the console.
    console::init();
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
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        // Vulkan (wgpu's first choice on Windows) leaves the window blank white over
        // remote desktop tools such as RustDesk; DX12 works. WGPU_BACKEND and -wb override.
        if let Some(backends) = args.backends {
            setup.instance_descriptor.backends = backends;
        } else if cfg!(windows) && std::env::var("WGPU_BACKEND").map_or(true, |v| eframe::wgpu::Backends::from_comma_list(&v).is_empty()) {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        }
        if let Some(power) = args.power {
            setup.power_preference = power;
        }
        // The HWND swap chain stretches the last frame while the window is resized,
        // which makes the UI jitter; a DirectComposition swap chain doesn't.
        // WGPU_DX12_PRESENTATION_SYSTEM and -wd override.
        #[cfg(windows)]
        {
            if let Some(kind) = args.dx12_present {
                setup.instance_descriptor.backend_options.dx12.presentation_system = kind;
            } else if std::env::var_os("WGPU_DX12_PRESENTATION_SYSTEM").is_none() {
                setup.instance_descriptor.backend_options.dx12.presentation_system =
                    eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual;
            }
        }
    }
    eframe::run_native(
        "hdsync",
        options,
        Box::new(|cc| Ok(Box::new(app::PitchApp::new(cc, args.files)))),
    )
}
