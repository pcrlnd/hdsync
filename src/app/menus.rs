//! Menu bar, toolbar, status line, welcome box, message bar and small rich-text helpers.

use super::canvas::{format_step, format_time, format_window_ms};
use super::{ChangelogState, Pick, PitchApp, VERSION};
use crate::config::{ActionAt, ColorScheme, Envelope, FontChoice, IconStyle, NoteMarks, StretchMode, Theme};
use crate::fps;
use crate::history::Kind as EditKind;
use crate::i18n::{self, Lang, tr, trf};
use crate::icons::{self, icon};
use crate::pitch;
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

/// A button or menu label with a coloured icon. The text has the placeholder colour, so egui paints it with the widget's
/// own text colour (normal, hovered, disabled) like a plain-text button; only a forced text colour is kept.
pub(super) fn rich(glyph: &str, color: Color32, text: &str, ui: &egui::Ui) -> WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text_color = ui.visuals().override_text_color.unwrap_or(Color32::PLACEHOLDER);
    let mut job = LayoutJob::default();
    if icons::icons_shown() {
        job.append(glyph, 0.0, egui::TextFormat::simple(font.clone(), icons::icon_color(color, text_color)));
        job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, text_color));
    } else {
        job.append(text, 0.0, egui::TextFormat::simple(font, text_color));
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

/// The flag textures in the order of `Lang::ALL`; a flag that does not decode is left blank (a test catches it).
/// The pictures are scaled to half size here: egui's renderer makes no mipmaps, and linear filtering alone
/// gets jagged when drawing them at a quarter of their size.
fn load_flags(ctx: &egui::Context) -> Vec<egui::TextureHandle> {
    Lang::ALL
        .into_iter()
        .map(|lang| {
            let image = image::load_from_memory(lang.flag_png()).map_or_else(
                |_| egui::ColorImage::filled([32, 24], Color32::TRANSPARENT),
                |img| {
                    let img = img.resize_exact(32, 24, image::imageops::FilterType::Triangle).to_rgba8();
                    egui::ColorImage::from_rgba_unmultiplied([32, 24], img.as_raw())
                },
            );
            ctx.load_texture(format!("flag-{}", lang.code()), image, egui::TextureOptions::LINEAR)
        })
        .collect()
}

/// A flag in its own colours, with an outline so that white flags stay visible on a light background.
fn flag_atom(texture: egui::TextureId) -> egui::Atom<'static> {
    egui::Atom::paint(Vec2::new(16.0, 12.0), move |ui, args| {
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(texture, args.rect, uv, Color32::WHITE);
        let outline = egui::Stroke::new(1.0, ui.visuals().weak_text_color());
        ui.painter().rect_stroke(args.rect, 0.0, outline, egui::StrokeKind::Outside);
    })
}

impl PitchApp {
    /// Contents of the View > Comparison colors submenu.
    pub(super) fn color_scheme_menu(&mut self, ui: &mut egui::Ui) {
        let light = !ui.visuals().dark_mode;
        for (scheme, text) in [
            (ColorScheme::HdaudioTools, tr("hdaudio-tools: red / green, yellow where equal")),
            (ColorScheme::HdaudioToolsImproved, tr("hdaudio-tools improved: red / green, darker yellow where equal")),
            (ColorScheme::Hdsync, tr("hdsync: orange / blue, neutral where equal")),
            (ColorScheme::Custom, tr("Custom...")),
        ] {
            // Samples: original, overlap, second track.
            let font = egui::TextStyle::Button.resolve(ui.style());
            let mut job = LayoutJob::default();
            for c in self.sample_colors(scheme, light) {
                job.append("\u{25A0}", 0.0, egui::TextFormat::simple(font.clone(), c));
            }
            job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, Color32::PLACEHOLDER));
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
            ui.menu_button(menu_title(icons::FOLDER_OPEN, icons::AMBER, tr("File")), |ui| {
                if ui.button(rich(icons::FILE_MUSIC, tc1, tr("Open original...    Ctrl+O"), ui)).clicked() {
                    ui.close();
                    self.open_dialog(0);
                }
                if ui.button(rich(icons::FILE_MUSIC, tc2, tr("Open second...    Ctrl+Shift+O"), ui)).clicked() {
                    ui.close();
                    self.open_dialog(1);
                }
                if ui.button(rich(icons::FOLDER_OPEN, icons::AMBER, tr("Open project..."), ui)).clicked() {
                    ui.close();
                    self.open_project_dialog();
                }
                let has_original = self.tracks[0].is_some();
                let video = ui.add_enabled(has_original, egui::Button::new(rich(icons::MONITOR, icons::SKY, tr("Open video for preview..."), ui)));
                let video = if has_original {
                    video.on_hover_text(tr("A video file of its own for the preview, when the original's audio and video are separate files"))
                } else {
                    video.on_disabled_hover_text(tr("Open the original first"))
                };
                if video.clicked() {
                    ui.close();
                    self.video_dialog();
                }
                if let Some(name) = self.video_external_name() {
                    if ui.button(rich(icons::FILE_X, icons::ROSE, &trf!("Close external video ({name})", name), ui)).clicked() {
                        self.video_close_external();
                        ui.close();
                    }
                }
                ui.separator();
                let can_export = self.tracks[1].is_some() && self.exporting.is_none();
                let label = tr("Export audio and project...    Ctrl+E");
                if ui.add_enabled(can_export, egui::Button::new(rich(icons::FILE_INPUT, icons::AMBER, label, ui))).clicked() {
                    ui.close();
                    self.export_dialog();
                }
                let label = tr("Export project only...    Ctrl+Shift+E");
                if ui.add_enabled(self.tracks[1].is_some(), egui::Button::new(rich(icons::FILE_OUTPUT, icons::AMBER, label, ui))).clicked() {
                    ui.close();
                    self.export_project_dialog();
                }
                if ui.add_enabled(!self.edit.cuts.is_empty() || self.edit.head.is_some() || self.edit.tail.is_some(), egui::Button::new(rich(icons::ERASER, icons::ROSE, tr("Clear cut points"), ui))).clicked() {
                    self.record_new(crate::history::Kind::ClearCuts);
                    self.clear_cuts();
                    self.info(tr("Cut points cleared"));
                    ui.close();
                }
                ui.separator();
                let both = self.tracks.iter().all(Option::is_some);
                if ui.add_enabled(both, egui::Button::new(rich(icons::SHUFFLE, icons::VIOLET, tr("Swap tracks"), ui))).clicked() {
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
                if ui.add_enabled(any, egui::Button::new(rich(icons::FILE_X, icons::ROSE, tr("Close tracks"), ui))).clicked() {
                    self.close_all();
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::LOG_OUT, icons::SLATE, tr("Quit"), ui)).clicked() {
                    ui.close();
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

            ui.menu_button(menu_title(icons::ROTATE_CCW, icons::ORANGE, tr("Edit")), |ui| {
                let undo = match self.history.undo_kind() {
                    Some(k) => trf!("Undo {step}    Ctrl+Z", step = k.label()),
                    None => tr("Undo    Ctrl+Z").to_owned(),
                };
                if ui.add_enabled(self.history.can_undo(), egui::Button::new(undo)).clicked() {
                    ui.close();
                    self.undo();
                }
                let redo = match self.history.redo_kind() {
                    Some(k) => trf!("Redo {step}    Ctrl+Y", step = k.label()),
                    None => tr("Redo    Ctrl+Y").to_owned(),
                };
                if ui.add_enabled(self.history.can_redo(), egui::Button::new(redo)).clicked() {
                    ui.close();
                    self.redo();
                }
                ui.separator();
                // The menu actions use the position line (the mouse is over the menu).
                let can_delete = self.can_delete_segment();
                if ui.add_enabled(can_delete, egui::Button::new(tr("Delete segment    Del"))).clicked() {
                    ui.close();
                    self.delete_segment(false, false);
                }
                if ui.add_enabled(can_delete, egui::Button::new(tr("Delete segment and close the gap    Shift+Del"))).clicked() {
                    ui.close();
                    self.delete_segment(true, false);
                }
                if ui.add_enabled(self.nearest_cut().is_some(), egui::Button::new(tr("Remove cut    Ctrl+Del"))).clicked() {
                    ui.close();
                    self.delete_cut();
                }
            });

            ui.menu_button(menu_title(icons::SLIDERS, icons::VIOLET, tr("View")), |ui| {
                ui.menu_button(rich(icons::PALETTE, icons::PINK, tr("Theme"), ui), |ui| {
                    ui.radio_value(&mut self.cfg.theme, Theme::System, rich(icons::MONITOR, icons::SKY, tr("System"), ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Dark, rich(icons::MOON, icons::INDIGO, tr("Dark"), ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Light, rich(icons::SUN, icons::AMBER, tr("Light"), ui));
                });
                // The English word stays in the label, so a wrongly chosen language can be changed back.
                let language = match self.cfg.language {
                    Lang::En => i18n::tr("Language").to_owned(),
                    _ => format!("{} (Language)", i18n::tr("Language")),
                };
                ui.menu_button(rich(icons::LANGUAGES, icons::BLUE, &language, ui), |ui| {
                    let flags = self.flags.get_or_insert_with(|| load_flags(ui.ctx()));
                    // The rows scroll when the window is too low for all of them.
                    let height = (ui.ctx().content_rect().height() - 80.0).max(100.0);
                    egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                        for (lang, flag) in Lang::ALL.into_iter().zip(flags) {
                            ui.radio_value(&mut self.cfg.language, lang, (flag_atom(flag.id()), lang.name()));
                        }
                    });
                });
                ui.menu_button(rich(icons::PALETTE, icons::PINK, tr("Comparison colors"), ui), |ui| self.color_scheme_menu(ui));
                ui.menu_button(rich(icons::ZOOM_IN, icons::SKY, tr("Scaling"), ui), |ui| {
                    for pct in (80..=150).step_by(10) {
                        ui.radio_value(&mut self.cfg.ui_scale, pct, format!("{pct}%"));
                    }
                });
                ui.menu_button(rich(icons::TYPE, icons::TEAL, tr("Font"), ui), |ui| {
                    let language = self.cfg.language;
                    let used = self.cfg.font.effective(language);
                    for font in FontChoice::ALL {
                        let radio = egui::RadioButton::new(used == font, font.label());
                        let response = ui
                            .add_enabled(font.supports(language), radio)
                            .on_disabled_hover_text(tr("This font has no characters for the chosen language"));
                        if response.clicked() {
                            self.cfg.font = font;
                        }
                    }
                });
                ui.menu_button(rich(icons::PAINTBRUSH, icons::PINK, tr("Icons"), ui), |ui| {
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Colored, tr("Icons with colors"));
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Monochrome, tr("Monochrome icons"));
                    ui.radio_value(&mut self.cfg.icons, IconStyle::None, tr("No icons"));
                });
                ui.menu_button(rich(icons::CHART_COLUMN, icons::GREEN, tr("Level meter (E)"), ui), |ui| {
                    for e in [Envelope::Rms, Envelope::Peak] {
                        ui.radio_value(&mut self.cfg.envelope, e, e.label());
                    }
                });
                ui.menu_button(rich(icons::AUDIO_LINES, icons::VIOLET, tr("Note marks"), ui), |ui| {
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::A440, "A = 440 Hz");
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::A432, "A = 432 Hz");
                    ui.radio_value(&mut self.cfg.note_marks, NoteMarks::Off, tr("Off"));
                });
                ui.menu_button(rich(icons::TIMER, icons::TEAL, tr("FFT window"), ui), |ui| {
                    ui.horizontal_top(|ui| {
                        for half in crate::config::FFT_WINDOW_CHOICES.chunks(4) {
                            ui.vertical(|ui| {
                                for &ms in half {
                                    ui.radio_value(&mut self.cfg.fft_window_ms, ms, format!("{ms:.0} ms"));
                                }
                            });
                        }
                    });
                    ui.label(RichText::new(tr("Longer windows separate close frequencies better.")).small().weak());
                    ui.checkbox(&mut self.cfg.fft_window_follows_zoom, tr("Shorter FFT window when zoomed in")).on_hover_text(
                        tr("Allow the FFT window to go below the selected choice when the timeline is zoomed in."),
                    );
                    let now = self.effective_window_ms();
                    if now < self.cfg.fft_window_ms {
                        let text = trf!("{window} ms (now {now} ms)", window = format!("{:.0}", self.cfg.fft_window_ms), now = format!("{now:.0}"));
                        ui.label(RichText::new(text).small().weak());
                    }
                });
                ui.checkbox(&mut self.cfg.show_position_line, rich(icons::RULER, icons::CYAN, tr("Position line"), ui))
                    .on_hover_text(tr("The position shown in the toolbar is at this line"));
                for (i, text) in [(0usize, tr("Original track (H)")), (1, tr("Second track"))] {
                    let mut on = self.is_shown(i);
                    let allowed = !on || self.can_hide(i);
                    if ui.add_enabled(allowed, egui::Checkbox::new(&mut on, rich(icons::EYE, icons::SLATE, text, ui))).changed() {
                        self.toggle_shown(i);
                    }
                }
                {
                    let available = self.video_available();
                    let mut on = self.cfg.video_preview;
                    let check = egui::Checkbox::new(&mut on, rich(icons::MONITOR, icons::SKY, tr("Video preview (V)"), ui));
                    let r = ui.add_enabled(available || self.cfg.video_preview, check);
                    let r = if available || self.cfg.video_preview {
                        let text = tr("The picture of the video in mpv (or the built-in window), moving in sync with the sound while playing; the player is chosen in Tools setup");
                        match self.video_external_name() {
                            Some(name) => r.on_hover_text(trf!("{text}\nShowing the external video {name}", text, name)),
                            None => r.on_hover_text(text),
                        }
                    } else {
                        r.on_disabled_hover_text(tr("No open file has video (File > Open video for preview adds a video file for the original)"))
                    };
                    if r.changed() {
                        self.set_video_preview(on);
                    }
                }
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, tr("Reset delay    Shift+0"), ui)).clicked() {
                    self.record_new(crate::history::Kind::Reset(self.active));
                    self.reset_offset();
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, tr("Reset to defaults"), ui)).clicked() {
                    self.reset_to_defaults();
                    ui.close();
                }
            });

            ui.menu_button(menu_title(icons::HARD_DRIVE, icons::TEAL, tr("Tools")), |ui| {
                if ui
                    .button(rich(icons::FILE_INPUT, icons::LIME, tr("Tools setup…"), ui))
                    .on_hover_text(tr("Find, choose or download ffmpeg, ffprobe and sox"))
                    .clicked()
                {
                    self.open_tools_window(&ctx);
                    ui.close();
                }
                let in_use = self.tools.as_ref().map_or(tr("ffmpeg: not found").to_owned(),|t| t.ffmpeg.display().to_string());
                ui.label(RichText::new(in_use).small().weak());
                ui.separator();
                self.refresh_cache_size(&ctx, false);
                let clear_label = match self.cache_size {
                    Some(n) => trf!("Clear cache folder ({size})", size = source::bytes_label(n)),
                    None => tr("Clear cache folder").to_owned(),
                };
                if ui.button(rich(icons::TRASH, icons::ROSE, &clear_label, ui)).clicked() {
                    self.clear_cache();
                    self.refresh_cache_size(&ctx, true);
                    ui.close();
                }
                ui.label(RichText::new(source::cache_dir().display().to_string()).small().weak());
            });

            ui.menu_button(menu_title(icons::CIRCLE_HELP, icons::BLUE, tr("Help")), |ui| {
                if ui.button(rich(icons::KEYBOARD, icons::VIOLET, tr("Keyboard shortcuts    F1"), ui)).clicked() {
                    self.show_shortcuts = true;
                    ui.close();
                }
                if ui.button(rich(icons::SCROLL_TEXT, icons::AMBER, tr("Changelog"), ui)).clicked() {
                    self.show_changelog = true;
                    if matches!(self.changelog, ChangelogState::Idle | ChangelogState::Failed(_) | ChangelogState::Loaded { text: Err(_), .. }) {
                        self.start_changelog_fetch();
                    }
                    ui.close();
                }
                if ui.button(rich(icons::INFO, icons::SKY, tr("About hdsync"), ui)).clicked() {
                    self.show_about = true;
                    ui.close();
                }
            });

            if let Some(v) = self.update_version() {
                let label = RichText::new(trf!("New update available! ({version}) click here to update", version = v)).color(icons::AMBER);
                if ui.button(label).clicked() {
                    self.show_update = true;
                    ui.close();
                }
            }
        });
    }

    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        let [stretch_w, pitch_w, edit_w, status_w] = self.toolbar_widths;
        let avail = ui.available_width();
        let gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
        // Every line is one row of this fixed height (as tall as an fps editor: 2 px inner margin + 1 px
        // stroke on each side), so all items centre on the same line.
        let row_h = ui.spacing().interact_size.y + 6.0;
        let groups: [fn(&mut Self, &mut egui::Ui); 3] = [Self::stretch_controls, Self::pitch_button, Self::edit_controls];
        // The pitch is not used in frame-based editing: its button is not shown then.
        let show_pitch = self.frames().is_none();
        let order: Vec<usize> = if show_pitch { vec![0, 1, 2] } else { vec![0, 2] };
        let all = [stretch_w, pitch_w, edit_w];
        let (lines, status_inline) = flow(&order.iter().map(|&g| all[g]).collect::<Vec<_>>(), status_w, avail, gap);
        let mut widths = [0.0_f32; 4];
        if !show_pitch {
            // Keep the last measure, so the button has its width again the moment it comes back.
            widths[1] = self.toolbar_widths[1];
        }
        let mut rect = egui::Rect::NOTHING;
        for (n, line) in lines.iter().enumerate() {
            rect = toolbar_row(ui, row_h);
            let mut left = toolbar_ui(ui, rect, &format!("tb_line{n}"), Layout::left_to_right(Align::Center));
            for (k, &i) in line.iter().enumerate() {
                let g = order[i];
                if k > 0 {
                    left.separator();
                }
                widths[g] = Self::measured(&mut left, self, groups[g]);
            }
        }
        if !status_inline {
            rect = toolbar_row(ui, row_h);
        }
        let mut right = toolbar_ui(ui, rect, "tb_status", Layout::right_to_left(Align::Center));
        widths[3] = Self::measured(&mut right, self, Self::status);
        if (0..4).any(|i| (widths[i] - self.toolbar_widths[i]).abs() > 0.5) {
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
        let style = |mode| match mode {
            StretchMode::Resample => (icons::GAUGE, icons::PINK),
            StretchMode::TimeStretch => (icons::TIMER, icons::SKY),
            StretchMode::Untouched => (icons::CIRCLE_X, icons::SLATE),
        };
        let current = self.cfg.stretch_mode;
        let (glyph, color) = style(current);
        egui::ComboBox::from_id_salt("mode")
            .selected_text(rich(glyph, color, current.label(), ui))
            .width(190.0)
            .show_ui(ui, |ui| {
                for mode in [StretchMode::Resample, StretchMode::TimeStretch, StretchMode::Untouched] {
                    let (glyph, color) = style(mode);
                    let text = rich(glyph, color, mode.label(), ui);
                    // Tooltip to the right of the list: below the entry it would cover the next one.
                    let response = ui.selectable_value(&mut self.cfg.stretch_mode, mode, text);
                    let mut tip = egui::Tooltip::for_enabled(&response).gap(10.0);
                    tip.popup = tip.popup.align(egui::RectAlign::RIGHT_START);
                    tip.show(|ui| {
                        ui.set_max_width(ui.spacing().tooltip_width);
                        ui.label(mode.tooltip());
                    });
                }
            })
            .response
            .on_hover_text(format!("{}\n{}", current.tooltip(), tr("R cycles: resample, time-stretch, untouched")));
        if self.cfg.stretch_mode == StretchMode::Untouched {
            self.frames_button(ui);
            if self.frames().is_some() {
                self.copy_fills_button(ui);
            }
            // Untouched does not stretch: the frame rates (their values are kept) and the speed factor are not used.
            return;
        }

        let changed_in = fps_editor(ui, "in", tr("from"), &mut self.cfg.input_fps, tr("Frame rate the second track was made for"));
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
        resp.on_hover_text(tr("input fps -> output fps"));
        let changed_out = fps_editor(ui, "out", tr("to"), &mut self.cfg.output_fps, tr("Frame rate of the original"));
        if changed_in || changed_out {
            self.update_ratio();
        }
        let valid = fps::parse(&self.cfg.input_fps).is_some() && fps::parse(&self.cfg.output_fps).is_some();
        let ratio_text = RichText::new(format!("x{:.6}", self.ratio)).text_style(egui::TextStyle::Button);
        ui.label(if valid { ratio_text } else { ratio_text.color(icons::RED) })
            .on_hover_text(tr("Speed factor of the second track (output / input)"));
        for text in [&self.cfg.input_fps, &self.cfg.output_fps] {
            if let Some(w) = fps::warning(text) {
                ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, &trf!("{rate} is not NTSC", rate = text.trim()))).color(icons::ORANGE))
                    .on_hover_text(w);
            }
        }
    }

    /// The Frame-based toggle after the mode (Untouched only): frame-based editing of a compressed second track.
    fn frames_button(&mut self, ui: &mut egui::Ui) {
        use super::FrameGridState;
        let grid = match &self.frame_grid {
            FrameGridState::Ready(g) => Ok(*g),
            FrameGridState::Probing(_) => Err(tr("Reading the second track's frames\u{2026}").to_owned()),
            FrameGridState::Failed(e) => Err(e.clone()),
            FrameGridState::None => Err(tr("Open the second track first").to_owned()),
        };
        let label = rich(icons::CHART_COLUMN, icons::AMBER, tr("Frame-based"), ui);
        let response = ui.add_enabled(grid.is_ok(), egui::Button::selectable(self.cfg.frame_based, label));
        let response = match &grid {
            Ok(g) => response.on_hover_text(trf!(
                "Frame-based editing: delays and cuts move in whole frames of the second track ({codec} frames of {ms} ms), \
                 so the export copies its frames unchanged and re-encodes only gaps, fades, crossfades and fills",
                codec = super::frame_edit::codec_label(g.codec),
                ms = format!("{:.2}", g.duration() * 1000.0),
            )),
            Err(why) => response.on_disabled_hover_text(why),
        };
        if response.clicked() {
            self.set_frame_based(!self.cfg.frame_based);
        }
    }

    /// The Copy fills toggle after the Frame-based button (frame mode only): the fills from the original are copied frame for
    /// frame from its stream. Greyed out, with the reason as hover text, while that is not possible; it can still be
    /// switched off when it is on.
    fn copy_fills_button(&mut self, ui: &mut egui::Ui) {
        let blocker = self.fill_copy_blocker();
        let label = rich(icons::COPY, icons::GREEN, tr("Copy fills"), ui);
        let response = ui.add_enabled(blocker.is_none() || self.cfg.frame_copy_fills, egui::Button::selectable(self.cfg.frame_copy_fills, label));
        let response = match &blocker {
            None => response.on_hover_text(tr(
                "Fills from the original are copied frame for frame from the original track (no re-encoding; only the crossfades \
                 into and out of a fill are re-encoded). The original's gain and compressor are not used then",
            )),
            Some(why) if self.cfg.frame_copy_fills => response.on_hover_text(trf!("Not in effect: {why}", why)),
            Some(why) => response.on_disabled_hover_text(why),
        };
        if response.clicked() {
            self.set_frame_copy_fills(!self.cfg.frame_copy_fills);
        }
    }

    /// The pitch button after the ratio: shows the pitch setting of the second track and opens a popup (it stays open
    /// while you edit in it and closes on a click outside, Esc or the button again). Greyed out in Time-stretch mode,
    /// which keeps the pitch.
    fn pitch_button(&mut self, ui: &mut egui::Ui) {
        let (mode, cents) = (self.cfg.stretch_mode, self.edit.pitch_cents);
        let (fps_in, fps_out) = (&self.cfg.input_fps, &self.cfg.output_fps);
        let text = pitch::button_text(mode, cents, self.ratio);
        let tip = pitch::hover_text(mode, cents, self.ratio, fps_in, fps_out);
        let stay_open = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        ui.add_enabled_ui(mode != StretchMode::TimeStretch, |ui| {
            egui::containers::menu::MenuButton::new(rich(icons::MUSIC, icons::VIOLET, &text, ui))
                .config(stay_open)
                .ui(ui, |ui| self.pitch_popup(ui))
                .0
                .on_hover_text(&tip)
                .on_disabled_hover_text(&tip);
        });
    }

    /// The contents of the pitch popup: the setting as cents and as percentages (all edit the same value), Reset and
    /// Match pitch to original.
    fn pitch_popup(&mut self, ui: &mut egui::Ui) {
        let resample = self.cfg.stretch_mode == StretchMode::Resample;
        let ratio = self.ratio;
        let cents = self.edit.pitch_cents;
        let mut new = cents;
        ui.label(RichText::new(tr("Pitch of second track")).strong());
        if self.frames().is_some() {
            ui.label(RichText::new(tr("Pitch is not used in frame-based editing")).weak());
            ui.disable();
        }
        let grid = egui::Grid::new("pitch_grid").num_columns(2).show(ui, |ui| {
            let limit = pitch::LIMIT_CENTS;
            let mut c = cents;
            ui.label("sox pitch");
            if ui.add(egui::DragValue::new(&mut c).speed(0.1).fixed_decimals(2).range(-limit..=limit).suffix(format!(" {}", tr("cents")))).changed() {
                new = pitch::clamp_cents(c);
            }
            ui.end_row();
            let (lo, hi) = (pitch::percent(-limit), pitch::percent(limit));
            let mut p = pitch::percent(cents);
            ui.label(if resample { tr("% compared to the resampled sound") } else { tr("% change") });
            if ui.add(egui::DragValue::new(&mut p).speed(0.01).fixed_decimals(2).range(lo..=hi).suffix("%")).changed() {
                new = pitch::cents_from_percent(p);
            }
            ui.end_row();
            if resample {
                let (lo, hi) = (pitch::total_percent(-limit, ratio), pitch::total_percent(limit, ratio));
                let mut t = pitch::total_percent(cents, ratio);
                ui.label(tr("% compared to original speed"));
                if ui.add(egui::DragValue::new(&mut t).speed(0.01).fixed_decimals(2).range(lo..=hi).suffix("%")).changed() {
                    new = pitch::cents_from_total_percent(t, ratio);
                }
                ui.end_row();
            }
        });
        if pitch::suggests_time_stretch(self.cfg.stretch_mode, new, ratio) {
            // Wraps to the width of the grid, so the popup does not grow for it.
            ui.scope(|ui| {
                ui.set_max_width(grid.response.rect.width());
                let note = icons::prefixed(icons::TRIANGLE_ALERT, tr("About the original pitch: you should probably switch to Time-stretch"));
                ui.add(egui::Label::new(RichText::new(note).color(icons::YELLOW)).wrap());
            });
        }
        if super::canvas::popup_button(ui, tr("Reset").into(), cents != 0.0).on_hover_text(tr("Sets the pitch back to 0")).clicked() {
            self.record_new(EditKind::Pitch);
            self.edit.pitch_cents = 0.0;
        } else if new != cents {
            // A drag is one undo step, a typed value or a click on its own.
            if ui.ctx().input(|i| i.pointer.any_down()) {
                self.record_held(EditKind::Pitch);
            } else {
                self.record_new(EditKind::Pitch);
            }
            self.edit.pitch_cents = new;
        }
        if ui.ctx().input(|i| i.pointer.any_released()) {
            self.end_gesture();
        }
        ui.separator();
        self.match_pitch_button(ui);
    }

    /// "Match pitch to original (T)" at the bottom of the pitch popup. The popup stays open.
    fn match_pitch_button(&mut self, ui: &mut egui::Ui) {
        let blocker = self.pitch_blocker();
        let text = if self.pitch_matching.is_some() { tr("Matching pitch\u{2026}") } else { tr("Match pitch to original (T)") };
        let response = super::canvas::popup_button(ui, rich(icons::MUSIC, icons::VIOLET, text, ui), blocker.is_none());
        let response = match blocker {
            Some(why) => response.on_disabled_hover_text(why),
            None => response.on_hover_text(tr(
                "Measures the pitch difference of the two tracks around a time (where you click, the mouse or the position line, \
                 see the Mode button), over the range a search looks at, and sets the pitch of the second track to match the original",
            )),
        };
        if response.clicked() {
            self.press_pick(Pick::MatchPitch);
        }
    }

    /// The "Mode" popup: where C, S and T act. Stays open while you choose.
    fn mode_button(&mut self, ui: &mut egui::Ui) {
        egui::containers::menu::MenuButton::new(rich(icons::MOUSE_POINTER_CLICK, icons::AMBER, tr("Mode"), ui)).config(stay_open_menu()).ui(ui, |ui| {
            let at = &mut self.cfg.action_at;
            ui.radio_value(at, ActionAt::Click, tr("Action where you click"))
                .on_hover_text(tr("C, S and T: click in the comparison where to cut, search or match the pitch (Esc cancels)"));
            ui.radio_value(at, ActionAt::Mouse, tr("Action at mouse position"))
                .on_hover_text(tr("C, S and T act at once at the mouse (at the position line when the mouse is not over the comparison)"));
            ui.radio_value(at, ActionAt::Position, tr("Action at position line"))
                .on_hover_text(tr("C, S and T act at once at the position line"));
            if *at != ActionAt::Click && !matches!(self.pick, Some(Pick::MatchFx { .. })) {
                self.pick = None;
            }
        })
        .0
        .on_hover_text(tr("Where C, S and T act"));
    }

    fn edit_controls(&mut self, ui: &mut egui::Ui) {
        let n = self.edit.cuts.len();
        let text = match n {
            0 => tr("Export").to_owned(),
            1 => tr("Export (1 cut)").to_owned(),
            n => trf!("Export ({count} cuts)", count = n),
        };
        let can_export = self.tracks[1].is_some() && self.exporting.is_none();
        let applied = pitch::applied_cents(self.cfg.stretch_mode, self.edit.pitch_cents);
        let ratio = format!("{:.6}", self.ratio);
        let pitch = format!("{applied:+.2}");
        let how = match self.cfg.stretch_mode {
            StretchMode::Resample if applied != 0.0 => trf!("stretched with sox speed {ratio}, pitch {pitch}", ratio, pitch),
            StretchMode::Resample => trf!("stretched with sox speed {ratio}", ratio),
            StretchMode::TimeStretch => trf!("stretched with sox tempo {ratio}", ratio),
            StretchMode::Untouched if applied != 0.0 => trf!("not stretched, pitch shifted with sox pitch {pitch}", pitch),
            StretchMode::Untouched => tr("not stretched").to_owned(),
        };
        // The scissors button holds the cut settings; it shows as selected while C waits for a click.
        let cut_btn = egui::Button::new(icon(icons::SCISSORS, icons::AMBER)).selected(self.pick == Some(Pick::Cut));
        egui::containers::menu::MenuButton::from_button(cut_btn).config(stay_open_menu()).ui(ui, |ui| {
            ui.label(RichText::new(tr("New gaps default")).strong())
                .on_hover_text(tr("How the gaps of new cuts are filled; each gap can be changed by clicking its label"));
            let last = self.cfg.gap_default == crate::config::GapDefault::Last;
            let mut fill = self.cfg.gap_menu_fill();
            if super::gaps::gap_controls(ui, &mut fill, !last, None) {
                self.cfg.set_gap_menu_fill(&fill);
            }
            super::gaps::light_separator(ui);
            ui.radio_value(&mut self.cfg.gap_default, crate::config::GapDefault::Last, tr("Same as the last cut or edited gap"))
                .on_hover_text(tr("A new cut gets the settings of the gap that was created or edited last"));
            ui.indent("gap_last_indent", |ui| {
                ui.label(RichText::new(self.cfg.gap_last_summary()).weak());
            });
        })
        .0
        .on_hover_text(tr("Cut settings (C cuts; how it cuts is set with Mode)"));
        self.mode_button(ui);
        let hover = trf!(
            "Audio and project (Ctrl+E): writes the second track from its original file, {how}, with its segments placed as shown (gaps are filled as set for each gap, overlaps are crossfaded), in the format set in the export window (WAV, FLAC, AC-3, E-AC-3, AAC or Opus, optionally normalized), with a .hdsync project file next to it. Project only (Ctrl+Shift+E): writes just the project file, which can be opened again",
            how,
        );
        ui.add_enabled_ui(self.tracks[1].is_some(), |ui| {
            ui.menu_button(rich(icons::FILE_INPUT, icons::AMBER, &text, ui), |ui| {
                if ui.add_enabled(can_export, egui::Button::new(tr("Audio and project...    Ctrl+E"))).clicked() {
                    ui.close();
                    self.export_dialog();
                }
                if ui.button(tr("Project only...    Ctrl+Shift+E")).clicked() {
                    ui.close();
                    self.export_project_dialog();
                }
            })
            .response
            .on_hover_text(hover);
        });
        self.command_button(ui);
    }

    /// The Command button: a popup with the `ffmpeg | sox_ng` command line for the same stretch and pitch.
    fn command_button(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.tracks[1].is_some(), |ui| {
            egui::containers::menu::MenuButton::new(rich(icons::TERMINAL, icons::GREEN, tr("Command"), ui))
                .config(stay_open_menu())
                .ui(ui, |ui| self.command_popup(ui))
                .0
                .on_hover_text(tr("Shows the ffmpeg | sox_ng command that makes the same stretch and pitch"))
                .on_disabled_hover_text(tr("Open the second track first"));
        });
    }

    /// The contents of the Command popup: the coloured command, the full-paths checkbox and the Copy button.
    fn command_popup(&mut self, ui: &mut egui::Ui) {
        ui.set_width(620.0_f32.min(ui.ctx().content_rect().width() - 40.0));
        // Menu popups lay out justified, which spreads the letters of labels without spaces (long paths); turn it off.
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.label(RichText::new(tr("Same stretch and pitch on the command line")).strong());
            let Some(track) = self.tracks[1].as_ref() else { return };
            let effects = crate::export::sox_effects(self.cfg.stretch_mode, self.ratio, self.edit.pitch_cents);
            if effects.is_empty() {
                ui.add(egui::Label::new(RichText::new(tr("Nothing to do: the second track is neither stretched nor pitched (Untouched mode, pitch 0).")).weak()).wrap());
                return;
            }
            let (mut ffmpeg, mut sox) = ("ffmpeg".to_owned(), "sox_ng".to_owned());
            if let (true, Some(tools)) = (self.cfg.command_full_paths, self.tools.as_ref()) {
                ffmpeg = crate::shell_command::full_path(&tools.ffmpeg).to_string_lossy().into_owned();
                if let Some(s) = &tools.sox {
                    sox = crate::shell_command::full_path(s).to_string_lossy().into_owned();
                }
            }
            // A file opened from the command line may have a relative path; the command should work from any folder.
            let input = std::path::absolute(&track.path).unwrap_or_else(|_| track.path.clone());
            let tokens = crate::shell_command::stretch_command(&ffmpeg, &sox, &input, &track.stream, &effects, cfg!(windows));
            let command = crate::shell_command::text(&tokens);
            let too_big = track.duration().is_some_and(|d| {
                let seconds = if self.cfg.stretch_mode == StretchMode::Untouched { d } else { d / self.ratio };
                crate::shell_command::over_wav_limit(seconds, &track.stream)
            });
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let mut job = LayoutJob::default();
            job.wrap.max_width = ui.available_width() - 16.0;
            for (i, t) in tokens.iter().enumerate() {
                let text = if i == 0 { t.text.clone() } else { format!(" {}", t.text) };
                job.append(&text, 0.0, egui::TextFormat::simple(font.clone(), command_color(ui, t.kind)));
            }
            egui::Frame::new()
                .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                .corner_radius(ui.visuals().widgets.inactive.corner_radius)
                .fill(ui.visuals().extreme_bg_color)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(job).wrap().selectable(true));
                });
            if too_big {
                let note = icons::prefixed(
                    icons::TRIANGLE_ALERT,
                    tr("The output gets over 4 GB, more than a WAV header can hold: some programs may read it cut short. Change .wav to .w64 in the command to avoid that."),
                );
                ui.add(egui::Label::new(RichText::new(note).color(icons::YELLOW)).wrap());
            }
            let has_tools = self.tools.is_some();
            let mut copy = false;
            ui.horizontal(|ui| {
                ui.add_enabled_ui(has_tools, |ui| {
                    ui.checkbox(&mut self.cfg.command_full_paths, tr("Show full paths of the binaries"))
                        .on_hover_text(tr("The ffmpeg and sox that hdsync uses, so the command also runs when they are not in PATH"));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    copy = ui
                        .scope(|ui| {
                            super::canvas::popup_button_style(ui);
                            ui.button(rich(icons::COPY, icons::SKY, tr("Copy"), ui))
                        })
                        .inner
                        .clicked();
                });
            });
            if copy {
                ui.ctx().copy_text(command);
                self.info(tr("Command copied"));
            }
            ui.add(egui::Label::new(RichText::new(tr("Only the stretch and pitch: the delay, cuts, gaps and normalization are not included.")).weak()).wrap());
            if cfg!(windows) {
                ui.add(egui::Label::new(RichText::new(tr("For the Command Prompt (cmd), not PowerShell.")).weak()).wrap());
            }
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
        let window = self.effective_window_ms();
        let setting = self.cfg.fft_window_ms;
        let window_hover = if window < setting {
            trf!(
                "FFT window of the spectrogram: {window}, shortened from {setting} while zoomed in (View > FFT window)",
                window = format_window_ms(window),
                setting = format_window_ms(setting),
            )
        } else {
            tr("FFT window of the spectrogram (View > FFT window)").to_owned()
        };
        slot(ui, "000 ms FFT", format!("{} FFT", format_window_ms(window))).on_hover_text(window_hover);
        if icons::icons_shown() {
            ui.label(icon(icons::AUDIO_WAVEFORM, icons::VIOLET));
        }
        ui.add_space(6.0);
        slot(ui, "39.063 µs/px", format_step(self.step()));
        if icons::icons_shown() {
            ui.label(icon(icons::RULER, icons::CYAN)).on_hover_text(tr("Zoom (+ / -)"));
        }
        ui.add_space(6.0);
        if let Some(grid) = self.frames() {
            let frame_text = |codec: &str, ms: f64| trf!("{codec} frames {ms} ms", codec, ms = format!("{ms:.2}"));
            let widest = frame_text("E-AC-3", 32.0);
            slot(ui, &widest, frame_text(super::frame_edit::codec_label(grid.codec), grid.duration() * 1000.0))
                .on_hover_text(tr("Length of a frame of the second track (frame-based editing)"));
            ui.add_space(6.0);
        }
        let delay_ms = -self.offset * 1000.0;
        slot(ui, "+00000.000 ms", format!("{delay_ms:+.3} ms"))
            .on_hover_text(tr("Delay of the selected segment of the second track (the one under the mouse, or at the position line), after stretching (Shift + arrows, S to search)"));
        if icons::icons_shown() {
            ui.label(icon(icons::ARROW_RIGHT_LEFT, icons::ORANGE));
        }
        ui.add_space(6.0);
        slot(ui, "00:00:00.000", format_time(self.pos, true)).on_hover_text(tr("Position at the centre line"));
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
                        ui.label(RichText::new(tr("Compare the pitch and speed of two audio tracks")).weak());
                        ui.add_space(18.0);
                        let [tc1, _, tc2] = self.sample_colors(self.cfg.color_scheme, !ui.visuals().dark_mode);
                        let bw = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
                        ui.horizontal(|ui| {
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc1, tr("Open original"), ui))).clicked() {
                                self.open_dialog(0);
                            }
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc2, tr("Open second track"), ui))).clicked() {
                                self.open_dialog(1);
                            }
                        });
                        ui.add_space(10.0);
                        ui.add(egui::Label::new(RichText::new(tr("or drop files onto the window: the first one becomes the original")).weak()).wrap());
                        if self.tools_missing() {
                            ui.add_space(16.0);
                            ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, tr("Tools were not found"))).color(icons::ORANGE));
                            ui.add_space(6.0);
                            if ui.button(rich(icons::FILE_INPUT, icons::LIME, tr("Tools setup"), ui)).clicked() {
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
                ui.label(tr("searching"));
                ui.spinner();
            }
            if self.pitch_matching.is_some() {
                ui.add_space(8.0);
                ui.label(tr("matching pitch"));
                ui.spinner();
            }
            let mut cancel = false;
            let mut open_tools = false;
            if let Some(job) = &self.exporting {
                ui.add_space(8.0);
                cancel = ui.small_button(tr("Cancel")).clicked();
                // Right-to-left: the ETA ends up rightmost, then the percentage, the bar and the label.
                let fraction = job.fraction();
                let eta = job.eta().map(format_eta);
                let mono = |text: String| RichText::new(text).text_style(egui::TextStyle::Monospace);
                if let Some(eta) = eta {
                    ui.label(mono(trf!("ETA {time}", time = format!("{eta:>7}"))));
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
                    if self.message_download && ui.small_button(tr("Tools setup")).clicked() {
                        open_tools = true;
                    }
                }
                (None, None) => {
                    match self.pick {
                        Some(pick) => ui.label(pick.hint()),
                        None => ui.label(RichText::new(tr("F1: keyboard shortcuts")).weak()),
                    };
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

/// The colour of a token of the command in the Command popup.
fn command_color(ui: &egui::Ui, kind: crate::shell_command::Kind) -> Color32 {
    use crate::shell_command::Kind;
    match kind {
        Kind::Binary => icons::AMBER,
        Kind::Effect => icons::CYAN,
        Kind::Option => ui.visuals().weak_text_color(),
        Kind::Value => ui.visuals().strong_text_color(),
        Kind::File => icons::GREEN,
        Kind::Pipe => icons::ROSE,
    }
}

/// Menu button config: stays open while you edit things in it; closes on a click outside, Esc or the button again.
fn stay_open_menu() -> egui::containers::menu::MenuConfig {
    egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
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
            let current = fps::preset_name(text).unwrap_or(tr("Custom"));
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
            if ui.add(edit).on_hover_text(trf!("{hint}. Type a number or a fraction like 24000/1001.", hint)).changed() {
                changed = true;
            }
        });
    });
    changed
}

/// Spacing between the last group of a line and the right-aligned status.
const STATUS_SPACING: f32 = 16.0;

/// Breaks the toolbar groups (by width, in order) into lines: a group goes on the current line while it fits
/// (`gap` between groups), otherwise it starts a new line; a group wider than `avail` still gets a line of its own.
/// The bool says whether the status fits right-aligned on the last line (otherwise it gets a line of its own).
fn flow(widths: &[f32], status_w: f32, avail: f32, gap: f32) -> (Vec<Vec<usize>>, bool) {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0_f32;
    for (i, &w) in widths.iter().enumerate() {
        match lines.last_mut() {
            Some(line) if used + gap + w <= avail => {
                line.push(i);
                used += gap + w;
            }
            _ => {
                lines.push(vec![i]);
                used = w;
            }
        }
    }
    let inline = lines.is_empty() || used + STATUS_SPACING + status_w <= avail;
    (lines, inline)
}

/// Allocates a full-width toolbar row of fixed height.
fn toolbar_row(ui: &mut egui::Ui, row_h: f32) -> egui::Rect {
    ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::hover()).0
}

/// A ui filling `rect`, whose items centre on the rect's middle.
fn toolbar_ui(ui: &mut egui::Ui, rect: egui::Rect, salt: &str, layout: Layout) -> egui::Ui {
    ui.new_child(egui::UiBuilder::new().id_salt(salt).max_rect(rect).layout(layout))
}

#[cfg(test)]
mod flow_tests {
    use super::flow;

    #[test]
    fn all_on_one_line() {
        assert_eq!(flow(&[100.0, 50.0, 200.0], 80.0, 600.0, 10.0), (vec![vec![0, 1, 2]], true));
    }

    #[test]
    fn pitch_moves_next_to_edit() {
        // 100 + 10 + 50 = 160 fits, + 10 + 200 = 370 does not; pitch + edit never fit together with stretch.
        assert_eq!(flow(&[100.0, 50.0, 200.0], 80.0, 300.0, 10.0).0, vec![vec![0, 1], vec![2]]);
        assert_eq!(flow(&[200.0, 50.0, 40.0], 20.0, 250.0, 10.0), (vec![vec![0], vec![1, 2]], true));
    }

    #[test]
    fn edit_wraps_alone() {
        assert_eq!(flow(&[100.0, 50.0, 200.0], 20.0, 250.0, 10.0), (vec![vec![0, 1], vec![2]], true));
    }

    #[test]
    fn status_on_its_own_line() {
        assert_eq!(flow(&[100.0, 50.0, 40.0], 80.0, 220.0, 10.0), (vec![vec![0, 1, 2]], false));
    }

    #[test]
    fn group_wider_than_window() {
        assert_eq!(flow(&[100.0, 500.0, 40.0], 80.0, 300.0, 10.0), (vec![vec![0], vec![1], vec![2]], true));
    }
}
