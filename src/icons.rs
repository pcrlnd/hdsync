//! Lucide icon glyphs (from the bundled `lucide.ttf`) and the colours used for them.
#![allow(dead_code)] // not every Lucide glyph is used yet

use eframe::egui::{Color32, FontData, FontDefinitions, FontFamily, RichText};
use std::sync::Arc;

pub const FOLDER_OPEN: &str = "\u{e247}";
pub const FILE_MUSIC: &str = "\u{e55e}";
pub const AUDIO_WAVEFORM: &str = "\u{e55b}";
pub const AUDIO_LINES: &str = "\u{e55a}";
pub const SUN: &str = "\u{e178}";
pub const MOON: &str = "\u{e11e}";
pub const MONITOR: &str = "\u{e11d}";
pub const SUN_MOON: &str = "\u{e2b2}";
pub const ZOOM_IN: &str = "\u{e1b6}";
pub const ZOOM_OUT: &str = "\u{e1b7}";
pub const SCAN_SEARCH: &str = "\u{e537}";
pub const CIRCLE_HELP: &str = "\u{e082}";
pub const INFO: &str = "\u{e0f9}";
pub const KEYBOARD: &str = "\u{e284}";
pub const TRASH: &str = "\u{e18e}";
pub const GAUGE: &str = "\u{e1bf}";
pub const ACTIVITY: &str = "\u{e038}";
pub const ARROW_RIGHT: &str = "\u{e049}";
pub const MINUS: &str = "\u{e11c}";
pub const PLUS: &str = "\u{e13d}";
pub const ARROW_RIGHT_LEFT: &str = "\u{e417}";
pub const TIMER: &str = "\u{e1e0}";
pub const CLOCK: &str = "\u{e087}";
pub const HARD_DRIVE: &str = "\u{e0ed}";
pub const ZAP: &str = "\u{e1b4}";
pub const TRIANGLE_ALERT: &str = "\u{e193}";
pub const WAVES: &str = "\u{e283}";
pub const PALETTE: &str = "\u{e1dd}";
pub const LOG_OUT: &str = "\u{e10e}";
pub const FILE_X: &str = "\u{e0cd}";
pub const ROTATE_CCW: &str = "\u{e148}";
pub const CONTRAST: &str = "\u{e09d}";
pub const RULER: &str = "\u{e14b}";
pub const LOADER: &str = "\u{e10a}";
pub const REPEAT: &str = "\u{e146}";
pub const SHUFFLE: &str = "\u{e15e}";
pub const CHART_COLUMN: &str = "\u{e068}";
pub const SCALING: &str = "\u{e2ec}";
pub const GIT_COMPARE: &str = "\u{e553}";
pub const SCROLL_TEXT: &str = "\u{e45f}";
pub const CIRCLE_X: &str = "\u{e084}";
pub const SLIDERS: &str = "\u{e29a}";

// A bright palette. Each icon keeps its colour in both themes,
// so the shades are picked to read on dark and on light backgrounds.
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
pub const ORANGE: Color32 = Color32::from_rgb(0xF9, 0x73, 0x16);
pub const RED: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);
pub const ROSE: Color32 = Color32::from_rgb(0xF4, 0x3F, 0x5E);
pub const PINK: Color32 = Color32::from_rgb(0xEC, 0x48, 0x99);
pub const VIOLET: Color32 = Color32::from_rgb(0x8B, 0x5C, 0xF6);
pub const INDIGO: Color32 = Color32::from_rgb(0x63, 0x66, 0xF1);
pub const BLUE: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
pub const SKY: Color32 = Color32::from_rgb(0x0E, 0xA5, 0xE9);
pub const CYAN: Color32 = Color32::from_rgb(0x06, 0xB6, 0xD4);
pub const TEAL: Color32 = Color32::from_rgb(0x14, 0xB8, 0xA6);
pub const GREEN: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
pub const LIME: Color32 = Color32::from_rgb(0x84, 0xCC, 0x16);
pub const YELLOW: Color32 = Color32::from_rgb(0xEA, 0xB3, 0x08);
pub const SLATE: Color32 = Color32::from_rgb(0x94, 0xA3, 0xB8);

/// Track colours, matching compare2: red = original, green = second track.
pub const TRACK1: Color32 = Color32::from_rgb(0xFF, 0x3B, 0x3B);
pub const TRACK2: Color32 = Color32::from_rgb(0x2E, 0xE6, 0x2E);

pub fn icon(glyph: &str, color: Color32) -> RichText {
    RichText::new(glyph).color(color)
}

/// Registers the Lucide font as a fallback for the proportional and monospace
/// families, so icon codepoints (Private Use Area) render inside normal text.
pub fn install_fonts(ctx: &eframe::egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut data = FontData::from_static(include_bytes!("../assets/fonts/lucide.ttf"));
    // Lucide glyphs fill 0..1 em above the baseline; this moves their centre to ~0.36 em, the middle of Ubuntu's cap height and of the text row.
    data.tweak.y_offset_factor = 0.16;
    data.tweak.scale = 1.05;
    fonts.font_data.insert("lucide".to_owned(), Arc::new(data));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("lucide".to_owned());
    }
    ctx.set_fonts(fonts);
}
