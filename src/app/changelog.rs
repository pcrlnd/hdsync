//! Changelog and update-check helpers: version parsing, fetching and the markdown view.

use crate::config::FontChoice;
use crate::icons;
use eframe::egui::{self, Color32, RichText, text::LayoutJob};
use std::time::Duration;

fn changelog_raw_url() -> String {
    let repo = env!("CARGO_PKG_REPOSITORY");
    let path = repo.strip_prefix("https://github.com/").unwrap_or(repo);
    format!("https://raw.githubusercontent.com/{path}/main/changelog.md")
}

pub(super) fn changelog_page_url() -> String {
    format!("{}/blob/main/changelog.md", env!("CARGO_PKG_REPOSITORY"))
}

pub(super) fn releases_url() -> String {
    format!("{}/releases/latest", env!("CARGO_PKG_REPOSITORY"))
}

fn parse_version(s: &str) -> Option<[u64; 3]> {
    let mut it = s.trim().trim_start_matches('v').split('.');
    let mut v = [0u64; 3];
    for slot in &mut v {
        *slot = it.next()?.parse().ok()?;
    }
    if it.next().is_some() { None } else { Some(v) }
}

/// Version in a changelog heading like `# hdsync 0.2.0 - 2026.12.06.:`.
fn heading_version(line: &str) -> Option<[u64; 3]> {
    let h = line.strip_prefix("# ")?;
    parse_version(h.split_whitespace().nth(1)?)
}

/// The latest GitHub release: its tag and asset names.
pub(super) struct LatestRelease {
    pub tag: String,
    pub assets: Vec<String>,
}

/// The release tag if it is newer than `current` and has `asset_name` (any asset when None).
pub(super) fn newer_release(tag: &str, assets: &[String], current: &str, asset_name: Option<&str>) -> Option<String> {
    let current = parse_version(current)?;
    if parse_version(tag)? <= current {
        return None;
    }
    if let Some(name) = asset_name {
        if !assets.iter().any(|a| a == name) {
            return None;
        }
    }
    Some(tag.trim().to_owned())
}

/// The version to offer as an update for this build, if any.
pub(super) fn update_version(latest: &LatestRelease) -> Option<String> {
    newer_release(&latest.tag, &latest.assets, env!("CARGO_PKG_VERSION"), crate::update::asset_name())
}

/// Sections with `current < version <= cap` (no upper bound when `cap` is None).
fn changelog_between(text: &str, current: [u64; 3], cap: Option<[u64; 3]>) -> String {
    let mut out = String::new();
    let mut keep = false;
    for line in text.lines() {
        if line.starts_with("# ") {
            keep = heading_version(line).is_some_and(|v| v > current && cap.is_none_or(|c| v <= c));
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The changelog sections newer than this build and not newer than the latest release.
pub(super) fn changelog_since_current(text: &str, latest: Option<&LatestRelease>) -> String {
    let current = parse_version(env!("CARGO_PKG_VERSION")).unwrap_or([0; 3]);
    changelog_between(text, current, latest.and_then(|l| parse_version(&l.tag)))
}

/// Fetches the changelog and the latest release together.
pub(super) fn fetch_all() -> (Result<String, String>, Option<LatestRelease>) {
    (fetch_changelog(), fetch_latest_release().ok())
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent(concat!("hdsync/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build()
        .into()
}

fn latest_release_url() -> String {
    let repo = env!("CARGO_PKG_REPOSITORY");
    let path = repo.strip_prefix("https://github.com/").unwrap_or(repo);
    format!("https://api.github.com/repos/{path}/releases/latest")
}

fn fetch_latest_release() -> Result<LatestRelease, String> {
    let mut resp = agent()
        .get(&latest_release_url())
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.as_u16() != 200 {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let (tag, assets) = crate::tools::parse_release_names(&text)?;
    Ok(LatestRelease { tag, assets })
}

pub(super) fn fetch_changelog() -> Result<String, String> {
    let mut resp = agent().get(&changelog_raw_url()).call().map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.as_u16() != 200 {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    resp.body_mut().read_to_string().map_err(|e| e.to_string())
}

/// Fonts and the ready-made format for `code` spans in the changelog.
struct CodeStyle {
    body: egui::FontId,
    mono: egui::FontId,
    /// Line height that puts the code baseline on the body baseline, if one exists.
    line_height: Option<f32>,
}

impl CodeStyle {
    fn new(ui: &egui::Ui, font: FontChoice) -> Self {
        let body = egui::TextStyle::Body.resolve(ui.style());
        let mut mono = egui::TextStyle::Monospace.resolve(ui.style());
        // Hack (monospace) looks bigger than Ubuntu-Light at the same size, so shrink it.
        // The system fonts already have matching x-heights. For the bundled pairs the factor is
        // x-height(sans) / x-height(mono), from OS/2 sxHeight / unitsPerEm: Fira 0.527/0.5265,
        // Plex 0.516/0.516, Inter 0.5459/JetBrains 0.55, Geist 0.53/0.53.
        mono.size = body.size
            * match font {
                FontChoice::Egui => 0.9,
                FontChoice::System => 1.0,
                FontChoice::Fira => 1.0,
                FontChoice::Plex => 1.0,
                FontChoice::InterJetBrains => 0.99,
                FontChoice::Geist => 1.0,
            };
        // Ascent (baseline offset in a row) and row height of a font.
        let measure = |f: &mut egui::epaint::text::FontsView<'_>, id: &egui::FontId| {
            let galley = f.layout_no_wrap("x".to_owned(), id.clone(), Color32::WHITE);
            let asc = galley.rows.first().and_then(|r| r.row.glyphs.first()).map_or(0.0, |g| g.pos.y);
            (asc, f.row_height(id))
        };
        let ((asc_b, h_b), (asc_m, h_m)) = ui.ctx().fonts_mut(|f| (measure(f, &body), measure(f, &mono)));
        // With valign BOTTOM the line boxes are aligned at the bottom; this line height
        // makes the baselines coincide.
        let l = 2.0 * (asc_m - asc_b + h_b) - h_m;
        let line_height = (l > 0.0 && l <= h_b).then_some(l);
        Self { body, mono, line_height }
    }
}

/// Builds one wrapping layout job for a line, with `code` spans in monospace.
fn markdown_line(text: &str, ui: &egui::Ui, style: &CodeStyle) -> LayoutJob {
    let color = ui.visuals().text_color();
    let mut job = LayoutJob::default();
    for (i, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        let code = i % 2 == 1;
        let (font, col) = if code { (style.mono.clone(), icons::AMBER) } else { (style.body.clone(), color) };
        let mut format = egui::TextFormat::simple(font, col);
        format.valign = egui::Align::BOTTOM;
        if code {
            format.line_height = style.line_height;
        }
        job.append(part, 0.0, format);
    }
    job
}

/// Heading `<name> <version> - <date>` as one coloured strong layout job, or None if it does not match.
fn heading_job(text: &str, ui: &egui::Ui) -> Option<LayoutJob> {
    let (left, date) = text.split_once(" - ")?;
    let (name, version) = left.trim().split_once(' ')?;
    let (name, version, date) = (name.trim(), version.trim(), date.trim());
    if name.is_empty() || version.is_empty() || date.is_empty() {
        return None;
    }
    let mut font = egui::TextStyle::Heading.resolve(ui.style());
    font.size = 16.0;
    let mut job = LayoutJob::default();
    for (part, col) in [
        (name, icons::ORANGE),
        (" ", ui.visuals().strong_text_color()),
        (version, icons::SKY),
        (" - ", ui.visuals().strong_text_color()),
        (date, icons::VIOLET),
    ] {
        job.append(part, 0.0, egui::TextFormat::simple(font.clone(), col));
    }
    Some(job)
}

/// Minimal markdown rendering for the changelog: headings, bullets, nested bullets, code spans.
pub(super) fn changelog_ui(ui: &mut egui::Ui, text: &str, font: FontChoice) {
    let style = CodeStyle::new(ui, font.effective(crate::i18n::current()));
    let mut first_heading = true;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(h) = line.strip_prefix("# ") {
            if !first_heading {
                ui.add_space(12.0);
            }
            first_heading = false;
            let h = h.trim_end().trim_end_matches(':');
            match heading_job(h, ui) {
                Some(job) => ui.label(job),
                None => ui.label(RichText::new(h).size(16.0).strong()),
            };
            ui.add_space(4.0);
            continue;
        }
        let (indent, text) = if let Some(t) = line.strip_prefix("  - ") {
            (18.0, t)
        } else if let Some(t) = line.strip_prefix("- ") {
            (0.0, t)
        } else {
            (0.0, line)
        };
        let is_bullet = text.len() != line.len() || line.starts_with("- ");
        ui.horizontal_top(|ui| {
            ui.add_space(indent + 4.0);
            if is_bullet {
                ui.label("\u{2022}");
            }
            ui.add(egui::Label::new(markdown_line(text, ui, &style)).wrap());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn newer_release_cases() {
        let a = assets(&["hdsync.exe", "other"]);
        assert_eq!(newer_release("0.21.0", &a, "0.20.0", Some("hdsync.exe")), Some("0.21.0".into()));
        assert_eq!(newer_release("0.21.0", &a, "0.20.0", Some("missing")), None);
        assert_eq!(newer_release("0.21.0", &[], "0.20.0", None), Some("0.21.0".into()));
        assert_eq!(newer_release("0.20.0", &a, "0.20.0", Some("hdsync.exe")), None);
        assert_eq!(newer_release("0.19.0", &a, "0.20.0", Some("hdsync.exe")), None);
        assert_eq!(newer_release("v0.21.0", &a, "0.20.0", Some("hdsync.exe")), Some("v0.21.0".into()));
        assert_eq!(newer_release("garbage", &a, "0.20.0", None), None);
    }

    #[test]
    fn changelog_cap_hides_pending() {
        let text = "# hdsync 0.22.0 - 2026.12.20.:\n- pending\n# hdsync 0.21.0 - 2026.12.18.:\n- released\n# hdsync 0.20.0 - 2026.12.10.:\n- old\n";
        let out = changelog_between(text, [0, 20, 0], Some([0, 21, 0]));
        assert!(out.contains("released") && !out.contains("pending") && !out.contains("old"));
        let out = changelog_between(text, [0, 20, 0], None);
        assert!(out.contains("released") && out.contains("pending") && !out.contains("old"));
    }

    #[test]
    fn parses_latest_release_json() {
        let json = r#"{"url":"x","tag_name":"0.20.0","name":"0.20.0","draft":false,
            "assets":[{"name":"hdsync.exe","size":1,"browser_download_url":"https://github.com/o/r/releases/download/0.20.0/hdsync.exe"},
            {"name":"hdsync-linux-x86_64.tar.gz","browser_download_url":"https://example/l"}]}"#;
        let (tag, names) = crate::tools::parse_release_names(json).unwrap();
        assert_eq!(tag, "0.20.0");
        assert_eq!(names, ["hdsync.exe", "hdsync-linux-x86_64.tar.gz"]);
    }
}
