//! Menu bar, toolbar, status line, welcome box, message bar and small rich-text helpers.

use super::canvas::{format_step, format_time};
use super::changelog::newer_version;
use super::{ChangelogState, PitchApp, VERSION};
use crate::config::{ColorScheme, Envelope, FontChoice, IconStyle, NoteMarks, StretchMode, Theme};
use crate::fps;
use crate::icons::{self, icon};
use crate::source;
use eframe::egui::{self, Align, Align2, Color32, Layout, Pos2, RichText, Sense, Vec2, WidgetText, text::LayoutJob};
use std::time::Duration;

/// `m:ss`, or `h:mm:ss` from an hour on.
fn format_eta(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub(super) fn rich(glyph: &str, color: Color32, text: &str, ui: &egui::Ui) -> WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut job = LayoutJob::default();
    if icons::icons_shown() {
        job.append(glyph, 0.0, egui::TextFormat::simple(font.clone(), icons::icon_color(color, ui.visuals().text_color())));
        job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
    } else {
        job.append(text, 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
    }
    job.into()
}

/// Top-level menu title: glyph and text, or only the text when icons are hidden.
fn menu_title(glyph: &str, color: Color32, text: &str) -> egui::Atoms<'static> {
    if icons::icons_shown() {
        egui::Atoms::new((icon(glyph, color), text.to_owned()))
    } else {
        egui::Atoms::new(text.to_owned())
    }
}

impl PitchApp {
    /// Contents of the View > Comparison colors submenu.
    pub(super) fn color_scheme_menu(&mut self, ui: &mut egui::Ui) {
        let light = !ui.visuals().dark_mode;
        for (scheme, text) in [
            (ColorScheme::HdaudioTools, "hdaudio-tools: red / green, yellow where equal"),
            (ColorScheme::HdaudioToolsImproved, "hdaudio-tools improved: red / green, darker yellow where equal"),
            (ColorScheme::Hdsync, "hdsync: orange / blue, neutral where equal"),
            (ColorScheme::Custom, "Custom..."),
        ] {
            // Samples: original, overlap, second track.
            let font = egui::TextStyle::Button.resolve(ui.style());
            let mut job = LayoutJob::default();
            for c in self.sample_colors(scheme, light) {
                job.append("\u{25A0}", 0.0, egui::TextFormat::simple(font.clone(), c));
            }
            job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
            if scheme == ColorScheme::Custom {
                if ui.radio(self.cfg.color_scheme == scheme, job).clicked() {
                    self.cfg.color_scheme = scheme;
                    self.show_custom_colors = true;
                }
            } else {
                ui.radio_value(&mut self.cfg.color_scheme, scheme, job);
            }
        }
    }

    pub(super) fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let [tc1, _, tc2] = self.sample_colors(self.cfg.color_scheme, !ui.visuals().dark_mode);
        egui::MenuBar::new()
            .config(egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
            ui.menu_button(menu_title(icons::FOLDER_OPEN, icons::AMBER, "File"), |ui| {
                if ui.button(rich(icons::FILE_MUSIC, tc1, "Open original...    Ctrl+O", ui)).clicked() {
                    ui.close();
                    self.open_dialog(0);
                }
                if ui.button(rich(icons::FILE_MUSIC, tc2, "Open second...    Ctrl+Shift+O", ui)).clicked() {
                    ui.close();
                    self.open_dialog(1);
                }
                if ui.button(rich(icons::FOLDER_OPEN, icons::AMBER, "Open project...", ui)).clicked() {
                    ui.close();
                    self.open_project_dialog();
                }
                ui.separator();
                let can_export = self.tracks[1].is_some() && self.exporting.is_none();
                let label = "Export audio and project...    Ctrl+E";
                if ui.add_enabled(can_export, egui::Button::new(rich(icons::FILE_INPUT, icons::AMBER, label, ui))).clicked() {
                    ui.close();
                    self.export_dialog();
                }
                let label = "Export project only...    Ctrl+Shift+E";
                if ui.add_enabled(self.tracks[1].is_some(), egui::Button::new(rich(icons::FILE_OUTPUT, icons::AMBER, label, ui))).clicked() {
                    ui.close();
                    self.export_project_dialog();
                }
                if ui.add_enabled(!self.edit.cuts.is_empty() || self.edit.head.is_some() || self.edit.tail.is_some(), egui::Button::new(rich(icons::ERASER, icons::ROSE, "Clear cut points", ui))).clicked() {
                    self.record_new(crate::history::Kind::ClearCuts);
                    self.clear_cuts();
                    self.info("Cut points cleared");
                    ui.close();
                }
                ui.separator();
                let both = self.tracks.iter().all(Option::is_some);
                if ui.add_enabled(both, egui::Button::new(rich(icons::SHUFFLE, icons::VIOLET, "Swap tracks", ui))).clicked() {
                    self.tracks.swap(0, 1);
                    self.video_swap();
                    self.fill_downmix = None;
                    self.refresh_sources();
                    self.offset = 0.0;
                    self.clear_cuts();
                    self.history.clear();
                    ui.close();
                }
                let any = self.tracks.iter().any(Option::is_some);
                if ui.add_enabled(any, egui::Button::new(rich(icons::FILE_X, icons::ROSE, "Close tracks", ui))).clicked() {
                    self.close_all();
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::LOG_OUT, icons::SLATE, "Quit", ui)).clicked() {
                    ui.close();
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

            ui.menu_button(menu_title(icons::ROTATE_CCW, icons::ORANGE, "Edit"), |ui| {
                let undo = match self.history.undo_kind() {
                    Some(k) => format!("Undo {}    Ctrl+Z", k.label()),
                    None => "Undo    Ctrl+Z".to_owned(),
                };
                if ui.add_enabled(self.history.can_undo(), egui::Button::new(undo)).clicked() {
                    ui.close();
                    self.undo();
                }
                let redo = match self.history.redo_kind() {
                    Some(k) => format!("Redo {}    Ctrl+Y", k.label()),
                    None => "Redo    Ctrl+Y".to_owned(),
                };
                if ui.add_enabled(self.history.can_redo(), egui::Button::new(redo)).clicked() {
                    ui.close();
                    self.redo();
                }
                ui.separator();
                // The menu actions use the position line (the mouse is over the menu).
                let can_delete = self.can_delete_segment();
                if ui.add_enabled(can_delete, egui::Button::new("Delete segment    Del")).clicked() {
                    ui.close();
                    self.delete_segment(false, false);
                }
                if ui.add_enabled(can_delete, egui::Button::new("Delete segment and close the gap    Shift+Del")).clicked() {
                    ui.close();
                    self.delete_segment(true, false);
                }
                if ui.add_enabled(self.nearest_cut().is_some(), egui::Button::new("Remove cut    Ctrl+Del")).clicked() {
                    ui.close();
                    self.delete_cut();
                }
            });

            ui.menu_button(menu_title(icons::SLIDERS, icons::VIOLET, "View"), |ui| {
                ui.menu_button(rich(icons::PALETTE, icons::PINK, "Theme", ui), |ui| {
                    ui.radio_value(&mut self.cfg.theme, Theme::System, rich(icons::MONITOR, icons::SKY, "System", ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Dark, rich(icons::MOON, icons::INDIGO, "Dark", ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Light, rich(icons::SUN, icons::AMBER, "Light", ui));
                });
                ui.menu_button(rich(icons::PALETTE, icons::PINK, "Comparison colors", ui), |ui| self.color_scheme_menu(ui));
                ui.menu_button(rich(icons::ZOOM_IN, icons::SKY, "Scaling", ui), |ui| {
                    for pct in (80..=150).step_by(10) {
                        ui.radio_value(&mut self.cfg.ui_scale, pct, format!("{pct}%"));
                    }
                });
                ui.menu_button(rich(icons::TYPE, icons::TEAL, "Font", ui), |ui| {
                    for font in FontChoice::ALL {
                        ui.radio_value(&mut self.cfg.font, font, font.label());
                    }
                });
                ui.menu_button(rich(icons::PAINTBRUSH, icons::PINK, "Icons", ui), |ui| {
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Colored, "Icons with colors");
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Monochrome, "Monochrome icons");
                    ui.radio_value(&mut self.cfg.icons, IconStyle::None, "No icons");
                });
                ui.menu_button(rich(icons::CHART_COLUMN, icons::GREEN, "Level meter (E)", ui), |ui| {
                    for e in [Envelope::Rms, Envelope::Peak] {
                        ui.radio_value(&mut self.cfg.envelope, e, e.label());
                    }
                });
                ui.menu_button(rich(icons::AUDIO_LINES, icons::VIOLET, "Note marks", ui), |ui| {
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::A440, "A = 440 Hz");
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::A432, "A = 432 Hz");
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::Off, "Off");
                });
                ui.menu_button(rich(icons::TIMER, icons::TEAL, "FFT window", ui), |ui| {
                    for ms in [21.0f32, 32.0, 43.0, 64.0, 85.0, 128.0] {
                        ui.radio_value(&mut self.cfg.fft_window_ms, ms, format!("{ms:.0} ms"));
                    }
                    ui.label(RichText::new("Longer windows separate close frequencies better.").small().weak());
                });
                ui.checkbox(&mut self.cfg.show_position_line, rich(icons::RULER, icons::CYAN, "Position line", ui))
                    .on_hover_text("The position shown in the toolbar is at this line");
                for (i, text) in [(0usize, "Original track (H)"), (1, "Second track")] {
                    let mut on = self.is_shown(i);
                    let allowed = !on || self.can_hide(i);
                    if ui.add_enabled(allowed, egui::Checkbox::new(&mut on, rich(icons::EYE, icons::SLATE, text, ui))).changed() {
                        self.toggle_shown(i);
                    }
                }
                {
                    let available = self.video_available();
                    let mut on = self.cfg.video_preview;
                    let check = egui::Checkbox::new(&mut on, rich(icons::MONITOR, icons::SKY, "Video preview (V)", ui));
                    let r = ui.add_enabled(available || self.cfg.video_preview, check);
                    let r = if available || self.cfg.video_preview {
                        r.on_hover_text("The picture of the video in mpv (or the built-in window), moving in sync with the sound while playing; the player is chosen in Tools setup")
                    } else {
                        r.on_disabled_hover_text("No open file has video")
                    };
                    if r.changed() {
                        self.set_video_preview(on);
                    }
                }
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, "Reset delay    Shift+0", ui)).clicked() {
                    self.record_new(crate::history::Kind::Reset(self.active));
                    self.offset = 0.0;
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, "Reset to defaults", ui)).clicked() {
                    self.reset_to_defaults();
                    ui.close();
                }
            });

            ui.menu_button(menu_title(icons::HARD_DRIVE, icons::TEAL, "Tools"), |ui| {
                if ui
                    .button(rich(icons::FILE_INPUT, icons::LIME, "Tools setup…", ui))
                    .on_hover_text("Find, choose or download ffmpeg, ffprobe and sox")
                    .clicked()
                {
                    self.open_tools_window(&ctx);
                    ui.close();
                }
                let in_use = self.tools.as_ref().map_or("ffmpeg: not found".to_owned(), |t| t.ffmpeg.display().to_string());
                ui.label(RichText::new(in_use).small().weak());
                ui.separator();
                if ui.button(rich(icons::TRASH, icons::ROSE, "Clear cache folder", ui)).clicked() {
                    self.clear_cache();
                    ui.close();
                }
                ui.label(RichText::new(source::cache_dir().display().to_string()).small().weak());
            });

            ui.menu_button(menu_title(icons::CIRCLE_HELP, icons::BLUE, "Help"), |ui| {
                if ui.button(rich(icons::KEYBOARD, icons::VIOLET, "Keyboard shortcuts    F1", ui)).clicked() {
                    self.show_shortcuts = true;
                    ui.close();
                }
                if ui.button(rich(icons::SCROLL_TEXT, icons::AMBER, "Changelog", ui)).clicked() {
                    self.show_changelog = true;
                    if matches!(self.changelog, ChangelogState::Idle | ChangelogState::Failed(_)) {
                        self.start_changelog_fetch();
                    }
                    ui.close();
                }
                if ui.button(rich(icons::INFO, icons::SKY, "About hdsync", ui)).clicked() {
                    self.show_about = true;
                    ui.close();
                }
            });

            if let ChangelogState::Loaded(text) = &self.changelog {
                if let Some(v) = newer_version(text) {
                    let label = RichText::new(format!("New update available! ({v}) click here to update")).color(icons::AMBER);
                    if ui.button(label).clicked() {
                        self.show_update = true;
                        ui.close();
                    }
                }
            }
        });
    }

    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        let [stretch_w, edit_w, status_w] = self.toolbar_widths;
        let avail = ui.available_width();
        let gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
        // Every line is one row of this fixed height (as tall as an fps editor: 2 px inner margin + 1 px
        // stroke on each side), so all items centre on the same line.
        let row_h = ui.spacing().interact_size.y + 6.0;
        let mut widths = [0.0_f32; 3];
        if stretch_w + gap + edit_w + 16.0 + status_w <= avail {
            // One line: stretch, edit, status on the right.
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line1", Layout::left_to_right(Align::Center));
            widths[0] = Self::measured(&mut left, self, Self::stretch_controls);
            left.separator();
            widths[1] = Self::measured(&mut left, self, Self::edit_controls);
            let mut right = toolbar_ui(ui, rect, "tb_status", Layout::right_to_left(Align::Center));
            widths[2] = Self::measured(&mut right, self, Self::status);
        } else if stretch_w + gap + edit_w <= avail {
            // Stretch and edit on line 1, status on line 2.
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line1", Layout::left_to_right(Align::Center));
            widths[0] = Self::measured(&mut left, self, Self::stretch_controls);
            left.separator();
            widths[1] = Self::measured(&mut left, self, Self::edit_controls);
            let rect = toolbar_row(ui, row_h);
            let mut right = toolbar_ui(ui, rect, "tb_status", Layout::right_to_left(Align::Center));
            widths[2] = Self::measured(&mut right, self, Self::status);
        } else if edit_w + 16.0 + status_w <= avail {
            // Line 1: stretch; line 2: edit on the left, status on the right.
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line1", Layout::left_to_right(Align::Center));
            widths[0] = Self::measured(&mut left, self, Self::stretch_controls);
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line2", Layout::left_to_right(Align::Center));
            widths[1] = Self::measured(&mut left, self, Self::edit_controls);
            let mut right = toolbar_ui(ui, rect, "tb_status", Layout::right_to_left(Align::Center));
            widths[2] = Self::measured(&mut right, self, Self::status);
        } else {
            // Stretch, edit, then status (right-aligned), each on its own line.
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line1", Layout::left_to_right(Align::Center));
            widths[0] = Self::measured(&mut left, self, Self::stretch_controls);
            let rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, "tb_line2", Layout::left_to_right(Align::Center));
            widths[1] = Self::measured(&mut left, self, Self::edit_controls);
            let rect = toolbar_row(ui, row_h);
            let mut right = toolbar_ui(ui, rect, "tb_status", Layout::right_to_left(Align::Center));
            widths[2] = Self::measured(&mut right, self, Self::status);
        }
        if (0..3).any(|i| (widths[i] - self.toolbar_widths[i]).abs() > 0.5) {
            self.toolbar_widths = widths;
            ui.ctx().request_repaint();
        }
    }

    /// Draws a group of controls in `ui` and returns its width (without trailing spacing).
    fn measured(ui: &mut egui::Ui, this: &mut Self, f: fn(&mut Self, &mut egui::Ui)) -> f32 {
        let layout = *ui.layout();
        let start = if layout.prefer_right_to_left() {
            ui.cursor().max.x
        } else {
            ui.cursor().min.x
        };
        f(this, ui);
        let r = ui.min_rect();
        if layout.prefer_right_to_left() { (start - r.left()).max(0.0) } else { (r.right() - start).max(0.0) }
    }

    fn stretch_controls(&mut self, ui: &mut egui::Ui) {
        let (glyph, color) = match self.cfg.stretch_mode {
            StretchMode::Resample => (icons::GAUGE, icons::PINK),
            StretchMode::TimeStretch => (icons::TIMER, icons::SKY),
            StretchMode::Untouched => (icons::CIRCLE_X, icons::SLATE),
        };
        egui::ComboBox::from_id_salt("mode")
            .selected_text(rich(glyph, color, self.cfg.stretch_mode.label(), ui))
            .width(132.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::Resample, rich(icons::GAUGE, icons::PINK, "Resample", ui));
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::TimeStretch, rich(icons::TIMER, icons::SKY, "Time-stretch", ui));
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::Untouched, rich(icons::CIRCLE_X, icons::SLATE, "Untouched", ui));
            })
            .response
            .on_hover_text("R cycles: resample, time-stretch, untouched");

        let changed_in = fps_editor(ui, "in", "from", &mut self.cfg.input_fps, "Frame rate the second track was made for");
        let font = egui::TextStyle::Button.resolve(ui.style());
        let arrow_color = icons::icon_color(icons::ORANGE, ui.visuals().text_color());
        // Lucide arrow-right drawn as lines (24x24 viewBox), so it is centred on the row with any font.
        let s = font.size * 1.05;
        let editor_h = ui.spacing().interact_size.y + 6.0;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(s, editor_h), Sense::hover());
        let k = s / 24.0;
        let c = rect.center();
        let pt = |x: f32, y: f32| c + egui::vec2((x - 12.0) * k, (y - 12.0) * k);
        let width = (2.0 * k).max(1.0);
        let stroke = egui::Stroke::new(width, arrow_color);
        let painter = ui.painter();
        painter.line_segment([pt(5.0, 12.0), pt(19.0, 12.0)], stroke);
        painter.line(vec![pt(12.0, 5.0), pt(19.0, 12.0), pt(12.0, 19.0)], stroke);
        for p in [pt(5.0, 12.0), pt(19.0, 12.0), pt(12.0, 5.0), pt(12.0, 19.0)] {
            painter.circle_filled(p, width / 2.0, arrow_color);
        }
        resp.on_hover_text("input fps -> output fps");
        let changed_out = fps_editor(ui, "out", "to", &mut self.cfg.output_fps, "Frame rate of the original");
        if changed_in || changed_out {
            self.update_ratio();
        }
        let valid = fps::parse(&self.cfg.input_fps).is_some() && fps::parse(&self.cfg.output_fps).is_some();
        let ratio_text = RichText::new(format!("x{:.6}", self.ratio)).text_style(egui::TextStyle::Button);
        ui.label(if valid { ratio_text } else { ratio_text.color(icons::RED) })
            .on_hover_text("Speed factor of the second track (output / input)");
        for text in [&self.cfg.input_fps, &self.cfg.output_fps] {
            if let Some(w) = fps::warning(text) {
                ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, &format!("{} is not NTSC", text.trim()))).color(icons::ORANGE))
                    .on_hover_text(w);
            }
        }
    }

    fn edit_controls(&mut self, ui: &mut egui::Ui) {
        let n = self.edit.cuts.len();
        let text = match n {
            0 => "Export".to_owned(),
            1 => "Export (1 cut)".to_owned(),
            n => format!("Export ({n} cuts)"),
        };
        let can_export = self.tracks[1].is_some() && self.exporting.is_none();
        let how = match self.cfg.stretch_mode {
            StretchMode::Resample => format!("stretched with sox speed {:.6}", self.ratio),
            StretchMode::TimeStretch => format!("stretched with sox tempo {:.6}", self.ratio),
            StretchMode::Untouched => "not stretched".to_owned(),
        };
        let by_position = self.cfg.cut_at == crate::config::CutAt::Position;
        let cut_btn = egui::Button::new(rich(icons::SCISSORS, icons::AMBER, "Cut", ui)).selected(self.cut_mode);
        let tip = if by_position {
            "C: cuts the second track at the position line, into segments that can be moved separately"
        } else {
            "C: cut mode. Click in the comparison to cut the second track there into segments that can be moved separately (Esc leaves cut mode)"
        };
        if ui.add_enabled(self.tracks[1].is_some(), cut_btn).on_hover_text(tip).clicked() {
            self.toggle_cut_mode();
        }
        // Stays open while you edit things in it; closes on a click outside, Esc or the button again.
        let stay_open = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        egui::containers::menu::MenuButton::new(icon(icons::SLIDERS, icons::AMBER)).config(stay_open).ui(ui, |ui| {
            ui.radio_value(&mut self.cfg.cut_at, crate::config::CutAt::Click, "Cut where you click")
                .on_hover_text("C or the scissors button switch to the cut tool; one click cuts there");
            ui.radio_value(&mut self.cfg.cut_at, crate::config::CutAt::Position, "Cut at the position line")
                .on_hover_text("C or the scissors button cut at once at the position line");
            if self.cfg.cut_at == crate::config::CutAt::Position {
                self.cut_mode = false;
            }
            ui.separator();
            ui.label(RichText::new("New gaps default").strong())
                .on_hover_text("How the gaps of new cuts are filled; each gap can be changed by clicking its label");
            let last = self.cfg.gap_default == crate::config::GapDefault::Last;
            let mut fill = self.cfg.gap_menu_fill();
            if super::gaps::gap_controls(ui, &mut fill, !last, None) {
                self.cfg.set_gap_menu_fill(&fill);
            }
            super::gaps::light_separator(ui);
            ui.radio_value(&mut self.cfg.gap_default, crate::config::GapDefault::Last, "Same as the last cut or edited gap")
                .on_hover_text("A new cut gets the settings of the gap that was created or edited last");
            ui.indent("gap_last_indent", |ui| {
                ui.label(RichText::new(self.cfg.gap_last_summary()).weak());
            });
        })
        .0
        .on_hover_text("How C and the scissors button cut");
        let hover = format!(
            "Audio and project (Ctrl+E): writes the second track from its original file, {how}, with its segments placed as shown (gaps are filled as set for each gap, overlaps are crossfaded), in the format set in the export window (WAV, FLAC, AC-3, E-AC-3, AAC or Opus, optionally normalized), with a .hdsync project file next to it. Project only (Ctrl+Shift+E): writes just the project file, which can be opened again"
        );
        ui.add_enabled_ui(self.tracks[1].is_some(), |ui| {
            ui.menu_button(rich(icons::FILE_INPUT, icons::AMBER, &text, ui), |ui| {
                if ui.add_enabled(can_export, egui::Button::new("Audio and project...    Ctrl+E")).clicked() {
                    ui.close();
                    self.export_dialog();
                }
                if ui.button("Project only...    Ctrl+Shift+E").clicked() {
                    ui.close();
                    self.export_project_dialog();
                }
            })
            .response
            .on_hover_text(hover);
        });
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        // Right-to-left: the first item ends up rightmost.
        let font = egui::TextStyle::Button.resolve(ui.style());
        let color = ui.visuals().text_color();
        let h = ui.spacing().interact_size.y;
        // Fixed-width slot (widest expected text) with right-aligned text, so values do not jitter.
        let slot = |ui: &mut egui::Ui, widest: &str, text: String| -> egui::Response {
            let w = ui.painter().layout_no_wrap(widest.to_owned(), font.clone(), color).size().x.ceil();
            ui.allocate_ui_with_layout(Vec2::new(w, h), Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(text).text_style(egui::TextStyle::Button));
            })
            .response
        };
        slot(ui, "39.063 µs/px", format_step(self.step()));
        if icons::icons_shown() {
            ui.label(icon(icons::RULER, icons::CYAN)).on_hover_text("Zoom (+ / -)");
        }
        ui.add_space(6.0);
        let delay_ms = -self.offset * 1000.0;
        slot(ui, "+00000.000 ms", format!("{delay_ms:+.3} ms"))
            .on_hover_text("Delay of the selected segment of the second track (the one under the mouse, or at the position line), after stretching (Shift + arrows, S to search)");
        if icons::icons_shown() {
            ui.label(icon(icons::ARROW_RIGHT_LEFT, icons::ORANGE));
        }
        ui.add_space(6.0);
        slot(ui, "00:00:00.000", format_time(self.pos, true)).on_hover_text("Position at the centre line");
        if icons::icons_shown() {
            ui.label(icon(icons::CLOCK, icons::TEAL));
        }
    }

    /// Start box shown over the empty canvas while no track is loaded.
    pub(super) fn welcome(&mut self, ctx: &egui::Context, center: Pos2) {
        egui::Area::new(egui::Id::unique("welcome_box"))
            .order(egui::Order::Middle)
            .pivot(Align2::CENTER_CENTER)
            .fixed_pos(center)
            .show(ctx, |ui| {
                let style = ctx.global_style();
                let frame = egui::Frame::popup(&style).corner_radius(10.0).inner_margin(20.0);
                frame.show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.with_layout(Layout::top_down(Align::Center), |ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(112.0))));
                        }
                        ui.add_space(10.0);
                        ui.label(RichText::new(format!("hdsync {VERSION}")).size(22.0).strong());
                        ui.label(RichText::new("Compare the pitch and speed of two audio tracks").weak());
                        ui.add_space(18.0);
                        let [tc1, _, tc2] = self.sample_colors(self.cfg.color_scheme, !ui.visuals().dark_mode);
                        let bw = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
                        ui.horizontal(|ui| {
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc1, "Open original", ui))).clicked() {
                                self.open_dialog(0);
                            }
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc2, "Open second track", ui))).clicked() {
                                self.open_dialog(1);
                            }
                        });
                        ui.add_space(10.0);
                        ui.add(egui::Label::new(RichText::new("or drop files onto the window: the first one becomes the original").weak()).wrap());
                        if self.tools_missing() {
                            ui.add_space(16.0);
                            ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, "Tools were not found")).color(icons::ORANGE));
                            ui.add_space(6.0);
                            if ui.button(rich(icons::FILE_INPUT, icons::LIME, "Tools setup", ui)).clicked() {
                                self.open_tools_window(ctx);
                            }
                        }
                    });
                });
            });
    }

    pub(super) fn message_bar(&mut self, ui: &mut egui::Ui) {
        if let Some((_, is_error, at)) = &self.message {
            if at.elapsed() > Duration::from_secs(if *is_error { 12 } else { 5 }) {
                self.message = None;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if self.searching.is_some() {
                ui.add_space(8.0);
                ui.label("searching");
                ui.spinner();
            }
            let mut cancel = false;
            let mut open_tools = false;
            if let Some(job) = &self.exporting {
                ui.add_space(8.0);
                cancel = ui.small_button("Cancel").clicked();
                // Right-to-left: the ETA ends up rightmost, then the percentage, the bar and the label.
                let fraction = job.fraction();
                let eta = job.eta().map(format_eta);
                let mono = |text: String| RichText::new(text).text_style(egui::TextStyle::Monospace);
                if let Some(eta) = eta {
                    ui.label(mono(format!("ETA {eta:>7}")));
                }
                ui.label(mono(match fraction {
                    Some(f) => format!("{:5.1}%", f * 100.0),
                    None => "  ...%".to_owned(),
                }));
                ui.add(egui::ProgressBar::new(fraction.unwrap_or(0.0)).desired_width(140.0));
                ui.label(mono(job.label().to_owned()));
            }
            if cancel {
                self.cancel_export();
            }
            // While files open, "Opening <name>..." takes the place of an info message (not of an error).
            let opening = self.opening_text().filter(|_| !self.message.as_ref().is_some_and(|m| m.1));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| match (&opening, &self.message) {
                (Some(text), _) => {
                    if icons::icons_shown() {
                        ui.label(icon(icons::INFO, icons::SKY));
                    }
                    ui.label(text.as_str());
                }
                (None, Some((text, is_error, _))) => {
                    let (glyph, color) = if *is_error { (icons::TRIANGLE_ALERT, icons::ORANGE) } else { (icons::INFO, icons::SKY) };
                    if icons::icons_shown() {
                        ui.label(icon(glyph, color));
                    }
                    ui.label(text.as_str());
                    if self.message_download && ui.small_button("Tools setup").clicked() {
                        open_tools = true;
                    }
                }
                (None, None) => {
                    ui.label(RichText::new("F1: keyboard shortcuts").weak());
                }
            });
            if open_tools {
                let ctx = ui.ctx().clone();
                self.open_tools_window(&ctx);
            }
        });
        if self.message.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
}

fn fps_editor(ui: &mut egui::Ui, id: &str, caption: &str, text: &mut String, hint: &str) -> bool {
    let mut changed = false;
    ui.label(RichText::new(caption).weak());
    let frame = egui::Frame::new()
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(ui.visuals().widgets.inactive.corner_radius)
        .fill(ui.visuals().extreme_bg_color)
        .inner_margin(2.0);
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let current = fps::preset_name(text).unwrap_or("Custom");
            egui::ComboBox::from_id_salt(("fps", id))
                .selected_text(current)
                .width(62.0)
                .show_ui(ui, |ui| {
                    for p in fps::PRESETS {
                        let label = format!("{}  ({})", p.name, p.value);
                        if ui.selectable_label(current == p.name, label).clicked() {
                            *text = p.value.to_owned();
                            changed = true;
                        }
                    }
                })
                .response
                .on_hover_text(hint);
            let valid = fps::parse(text).is_some();
            let h = ui.spacing().interact_size.y;
            let mut edit = egui::TextEdit::singleline(text)
                .desired_width(82.0)
                .font(egui::TextStyle::Button)
                .min_size(egui::vec2(0.0, h))
                .margin(egui::Margin::symmetric(4, 2))
                .align(egui::Align2::LEFT_CENTER);
            if !valid {
                edit = edit.text_color(icons::RED);
            }
            if ui.add(edit).on_hover_text(format!("{hint}. Type a number or a fraction like 24000/1001.")).changed() {
                changed = true;
            }
        });
    });
    changed
}

/// Allocates a full-width toolbar row of fixed height.
fn toolbar_row(ui: &mut egui::Ui, row_h: f32) -> egui::Rect {
    ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::hover()).0
}

/// A ui filling `rect`, whose items centre on the rect's middle.
fn toolbar_ui(ui: &mut egui::Ui, rect: egui::Rect, salt: &str, layout: Layout) -> egui::Ui {
    ui.new_child(egui::UiBuilder::new().id_salt(salt).max_rect(rect).layout(layout))
}
