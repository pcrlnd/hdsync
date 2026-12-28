//! Lucide icon glyphs (from the bundled `lucide.ttf`) and the colours used for them.
#![allow(dead_code)] // not every Lucide glyph is used yet

use eframe::egui::{Color32, FontData, FontDefinitions, FontFamily, RichText};
use crate::config::{FontChoice, IconStyle};
use crate::i18n::{tr, Lang};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

pub const VOLUME_2: &str = "\u{e1ab}";
pub const VOLUME_X: &str = "\u{e1ac}";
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
pub const EYE: &str = "\u{e0ba}";
pub const EYE_OFF: &str = "\u{e0bb}";
pub const RULER: &str = "\u{e14b}";
pub const LOADER: &str = "\u{e10a}";
pub const REPEAT: &str = "\u{e146}";
pub const SHUFFLE: &str = "\u{e15e}";
pub const CHART_COLUMN: &str = "\u{e068}";
pub const SCALING: &str = "\u{e2ec}";
pub const GIT_COMPARE: &str = "\u{e553}";
pub const SCROLL_TEXT: &str = "\u{e45f}";
pub const CIRCLE_X: &str = "\u{e084}";
pub const TERMINAL: &str = "\u{e181}";
pub const COPY: &str = "\u{e09e}";
/// Lucide `music-4` (a note).
pub const MUSIC: &str = "\u{e34c}";
pub const SLIDERS: &str = "\u{e29a}";
pub const TYPE: &str = "\u{e198}";
pub const PAINTBRUSH: &str = "\u{e2e7}";
/// Lucide `search` (a magnifier).
pub const SEARCH: &str = "\u{e151}";
/// Lucide `mouse-pointer-click`.
pub const MOUSE_POINTER_CLICK: &str = "\u{e120}";
pub const SCISSORS: &str = "\u{e14e}";
pub const FILE_OUTPUT: &str = "\u{e0c8}";
pub const FILE_INPUT: &str = "\u{e0c5}";
pub const ERASER: &str = "\u{e28f}";
pub const MOVE_HORIZONTAL: &str = "\u{e1c6}";
pub const PLAY: &str = "\u{e13c}";
pub const SQUARE: &str = "\u{e167}";
pub const HEADPHONES: &str = "\u{e0f1}";
pub const LANGUAGES: &str = "\u{e0fe}";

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

static ICON_STYLE: AtomicU8 = AtomicU8::new(0);

pub fn set_icon_style(style: IconStyle) {
    let v = match style {
        IconStyle::Colored => 0,
        IconStyle::Monochrome => 1,
        IconStyle::None => 2,
    };
    ICON_STYLE.store(v, Ordering::Relaxed);
}

fn colored() -> bool {
    ICON_STYLE.load(Ordering::Relaxed) == 0
}

/// False with "No icons": decorative glyphs in front of text are left out.
pub fn icons_shown() -> bool {
    ICON_STYLE.load(Ordering::Relaxed) != 2
}

/// `"{glyph}  {text}"` when icons are shown, else just `text`.
pub fn prefixed(glyph: &str, text: &str) -> String {
    if icons_shown() { format!("{glyph}  {text}") } else { text.to_owned() }
}

/// `color` when icon colours are on, otherwise `text_color`.
pub fn icon_color(color: Color32, text_color: Color32) -> Color32 {
    if colored() { color } else { text_color }
}

pub fn icon(glyph: &str, color: Color32) -> RichText {
    if colored() {
        RichText::new(glyph).color(color)
    } else {
        RichText::new(glyph)
    }
}

/// Makes the Small text style 0.9 x the Body size, in the dark and the light style.
pub fn apply_small_text(ctx: &eframe::egui::Context) {
    use eframe::egui::{FontId, TextStyle};
    ctx.all_styles_mut(|style| {
        let body = style.text_styles.get(&TextStyle::Body).map_or(14.0, |f| f.size);
        style.text_styles.insert(TextStyle::Small, FontId::new(body * 0.9, FontFamily::Proportional));
    });
}

/// Registers the Lucide font as a fallback for the proportional and monospace
/// families, so icon codepoints (Private Use Area) render inside normal text.
/// With `FontChoice::System` the system UI and monospace fonts go in front of egui's
/// own fonts. Returns a message if a system font could not be found.
///
/// `lang` decides the rest: a choice without its characters is replaced by Inter + JetBrains Mono, the bundled
/// Noto CJK subsets are fallbacks (the language's own first), and for Japanese, Korean and Chinese the system's
/// font comes last, for file names with other characters.
pub fn install_fonts(ctx: &eframe::egui::Context, choice: FontChoice, lang: Lang) -> Option<String> {
    let choice = choice.effective(lang);
    let mut fonts = FontDefinitions::default();
    let mut problem = None;
    match choice {
        FontChoice::Egui => {}
        FontChoice::System => {
            let (ui_font, mono_font) = system_fonts();
            for (name, data, family) in [
                ("system-ui", ui_font, FontFamily::Proportional),
                ("system-mono", mono_font, FontFamily::Monospace),
            ] {
                match data {
                    Some(data) => prepend_font(&mut fonts, name, data, family),
                    None => problem = Some(tr("System font not found, using egui's font").to_owned()),
                }
            }
        }
        FontChoice::Fira => install_pair(
            &mut fonts,
            FontData::from_static(include_bytes!("../assets/fonts/FiraSans-Regular.ttf")),
            FontData::from_static(include_bytes!("../assets/fonts/FiraCode-Regular.ttf")),
        ),
        FontChoice::Plex => install_pair(
            &mut fonts,
            FontData::from_static(include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf")),
            FontData::from_static(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        ),
        FontChoice::InterJetBrains => install_pair(
            &mut fonts,
            FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
            FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")),
        ),
        FontChoice::Geist => install_pair(
            &mut fonts,
            FontData::from_static(include_bytes!("../assets/fonts/Geist-Regular.ttf")),
            FontData::from_static(include_bytes!("../assets/fonts/GeistMono-Regular.ttf")),
        ),
    }
    // Inter behind the other choices, for language names in the menu that they lack.
    if choice != FontChoice::InterJetBrains {
        append_font(&mut fonts, "fallback-inter", FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")));
    }
    for (name, data) in cjk_subsets(lang) {
        append_font(&mut fonts, name, FontData::from_static(data));
    }
    let mut data = FontData::from_static(include_bytes!("../assets/fonts/lucide.ttf"));
    // Lucide glyphs fill 0..1 em above the baseline; this moves their centre to ~0.36 em, the middle of Ubuntu's cap height and of the text row.
    data.tweak.y_offset_factor = 0.16;
    data.tweak.scale = 1.05;
    append_font(&mut fonts, "lucide", data);
    // After lucide: system CJK fonts have glyphs of their own in the Private Use Area.
    if let Some(data) = system_cjk_font(lang) {
        append_font(&mut fonts, "system-cjk", data);
    }
    ctx.set_fonts(fonts);
    apply_small_text(ctx);
    problem
}

/// Puts a font at the front of a family, keeping egui's fonts as fallbacks.
fn prepend_font(fonts: &mut FontDefinitions, name: &str, data: FontData, family: FontFamily) {
    fonts.font_data.insert(name.to_owned(), Arc::new(data));
    fonts.families.entry(family).or_default().insert(0, name.to_owned());
}

/// Puts a font at the end of the proportional and the monospace family.
fn append_font(fonts: &mut FontDefinitions, name: &str, data: FontData) {
    fonts.font_data.insert(name.to_owned(), Arc::new(data));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push(name.to_owned());
    }
}

/// The bundled Noto CJK subsets, the one of `lang` first: the same codepoint looks different per language.
fn cjk_subsets(lang: Lang) -> Vec<(&'static str, &'static [u8])> {
    let mut subsets: Vec<(&str, &[u8])> = vec![
        ("noto-sc", include_bytes!("../assets/fonts/NotoSansSC-Subset.otf")),
        ("noto-tc", include_bytes!("../assets/fonts/NotoSansTC-Subset.otf")),
        ("noto-jp", include_bytes!("../assets/fonts/NotoSansJP-Subset.otf")),
        ("noto-kr", include_bytes!("../assets/fonts/NotoSansKR-Subset.otf")),
    ];
    let first = match lang {
        Lang::ZhHant => 1,
        Lang::Ja => 2,
        Lang::Ko => 3,
        _ => 0,
    };
    let own = subsets.remove(first);
    subsets.insert(0, own);
    subsets
}

/// Puts a bundled sans font and monospace font in front of egui's fonts.
fn install_pair(fonts: &mut FontDefinitions, sans: FontData, mono: FontData) {
    prepend_font(fonts, "bundled-sans", sans, FontFamily::Proportional);
    prepend_font(fonts, "bundled-mono", mono, FontFamily::Monospace);
}

/// The system's UI font and monospace font (normal weight, style and width), if found.
fn system_fonts() -> (Option<FontData>, Option<FontData>) {
    use fontique::{Collection, CollectionOptions, GenericFamily, QueryFamily, SourceCache, SourceCacheOptions};
    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: true });
    let mut source_cache = SourceCache::new(SourceCacheOptions::default());
    let mut first = |generic: GenericFamily| {
        let mut query = collection.query(&mut source_cache);
        query.set_families([QueryFamily::Generic(generic)]);
        query.set_attributes(fontique::Attributes::default());
        first_font(&mut query)
    };
    let ui = first(GenericFamily::SystemUi).or_else(|| first(GenericFamily::SansSerif));
    let mono = first(GenericFamily::Monospace);
    (ui, mono)
}

/// The system's fallback font for the script of a CJK language, if found; None for other languages.
fn system_cjk_font(lang: Lang) -> Option<FontData> {
    use fontique::{Collection, CollectionOptions, Script, SourceCache, SourceCacheOptions};
    let (script, locale) = match lang {
        Lang::Ja => (b"Hani", "ja"),
        Lang::Ko => (b"Hang", "ko"),
        Lang::ZhHans => (b"Hani", "zh-CN"),
        Lang::ZhHant => (b"Hani", "zh-TW"),
        _ => return None,
    };
    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: true });
    let mut source_cache = SourceCache::new(SourceCacheOptions::default());
    let mut query = collection.query(&mut source_cache);
    query.set_fallbacks((Script::from_bytes(*script), locale));
    query.set_attributes(fontique::Attributes::default());
    first_font(&mut query)
}

/// The first font that matches the query.
fn first_font(query: &mut fontique::Query<'_>) -> Option<FontData> {
    let mut found = None;
    query.matches_with(|font| {
        found = Some(font.clone());
        fontique::QueryStatus::Stop
    });
    found.map(|font| {
        let (blob, _id) = font.blob.into_raw_parts();
        FontData::from_blob(blob, font.index)
    })
}
