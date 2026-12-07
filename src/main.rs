#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod ffmpeg;
mod fps;
mod icons;
mod loudness;
mod render;
mod search;
mod source;
mod spectrum;
mod update;
#[cfg(test)]
mod testutil;

use eframe::egui;

fn main() -> eframe::Result {
    let cfg = config::Config::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("pitchcompare {}", app::VERSION))
        .with_app_id("pitchcompare")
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
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "pitchcompare",
        options,
        Box::new(|cc| Ok(Box::new(app::PitchApp::new(cc)))),
    )
}
