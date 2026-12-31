//! The shortcut list, about, changelog, update and stream picker windows.

use super::changelog::{changelog_page_url, changelog_since_current, changelog_ui, releases_url};
use super::menus::rich;
use super::{ChangelogState, PitchApp, UpdateState, VERSION};
use crate::config::{ExportFormat, Normalize};
use crate::export::FillDownmix;
use crate::i18n::{tr, tr_mark, trf};
use crate::icons;
use crate::update;
use eframe::egui::{self, Align2, Color32, RichText, Vec2};
use std::sync::atomic::Ordering;

impl PitchApp {
    pub(super) fn windows(&mut self, ctx: &egui::Context) {
        self.custom_colors_window(ctx);
        self.gap_popup_window(ctx);
        self.tools_window_ui(ctx);
        self.export_window(ctx);
        self.frame_report_window(ctx);

        if let Some(picker) = &mut self.picker {
            let mut open = true;
            let mut chosen = None;
            window_new(ctx, icons::prefixed(icons::AUDIO_WAVEFORM, tr("Choose an audio stream")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(picker.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                    ui.add_space(6.0);
                    for (i, s) in picker.streams.iter().enumerate() {
                        ui.radio_value(&mut picker.choice, i, format!("#{}  {}", i + 1, s.describe()));
                    }
                    ui.add_space(8.0);
                    if ui.button(rich(icons::FOLDER_OPEN, icons::AMBER, tr("Open"), ui)).clicked() {
                        chosen = Some(picker.choice);
                    }
                });
            if let Some(i) = chosen {
                let p = self.picker.take().unwrap();
                let stream = p.streams[i].clone();
                self.replace(super::pending::Replace::Track { slot: p.slot, path: p.path, id: p.id, stream });
            } else if !open {
                self.picker = None;
            }
        }

        self.downmix_prompt_window(ctx);

        if self.show_shortcuts {
            let mut open = true;
            // A resizable Window keeps its width/height at the default size and never grows
            // to fit a ScrollArea, so measure the content and pass the size explicitly.
            let body = egui::TextStyle::Body.resolve(&ctx.global_style());
            let style = ctx.global_style();
            let item_gap = style.spacing.item_spacing.y;
            let rows: Vec<(Vec<&str>, String)> = SHORTCUTS
                .iter()
                .map(|(keys, what)| {
                    let mut what = tr(*what).to_owned();
                    for i in 0..4 {
                        what = what.replace(&format!("{{{i}}}"), &self.step_text(i));
                    }
                    (keys.iter().map(|k| tr(*k)).collect(), what)
                })
                .collect();
            let (mut key_w, mut what_w, mut content_h) = (0.0f32, 0.0f32, 0.0f32);
            ctx.fonts_mut(|f| {
                for (keys, what) in &rows {
                    let mut keys_h = 0.0;
                    for (i, k) in keys.iter().enumerate() {
                        let g = f.layout_no_wrap((*k).to_owned(), body.clone(), Color32::WHITE);
                        key_w = key_w.max(g.size().x);
                        keys_h += g.size().y + if i > 0 { item_gap } else { 0.0 };
                    }
                    let g = f.layout_no_wrap(what.clone(), body.clone(), Color32::WHITE);
                    what_w = what_w.max(g.size().x);
                    content_h += keys_h.max(g.size().y) + 4.0;
                }
            });
            let margin = style.spacing.window_margin.sum();
            let title_h = style.spacing.interact_size.y + item_gap + 4.0;
            let bar = style.spacing.scroll.bar_width + style.spacing.scroll.bar_inner_margin + style.spacing.scroll.bar_outer_margin;
            let want_w = (key_w + what_w + 18.0 + margin.x + bar + 8.0).ceil();
            let want_h = (content_h + margin.y + title_h + bar + 8.0).ceil().min((ctx.content_rect().height() * 0.85).floor());
            window_new(ctx, icons::prefixed(icons::KEYBOARD, tr("Keyboard shortcuts")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([want_w, want_h])
                .min_width(key_w + 200.0 + margin.x + bar + 18.0)
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        let desc_w = (ui.available_width() - key_w - 18.0 - bar).max(150.0);
                        egui::Grid::new("keys").num_columns(2).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                            for (keys, what) in &rows {
                                // ui.vertical fills the whole cell and lays out from the top, so
                                // the description lines up with the first key line.
                                ui.vertical(|ui| {
                                    for k in keys.iter() {
                                        ui.add(egui::Label::new(RichText::new(*k).strong()).extend());
                                    }
                                });
                                ui.vertical(|ui| {
                                    ui.set_max_width(desc_w);
                                    ui.add(egui::Label::new(what.as_str()).wrap());
                                });
                                ui.end_row();
                            }
                        });
                    });
                });
            self.show_shortcuts = open;
        }

        if self.show_about {
            let mut open = true;
            window_new(ctx, tr("About"), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.set_max_width(360.0);
                    ui.vertical_centered(|ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(96.0))));
                        }
                        ui.label(RichText::new(format!("hdsync {VERSION}")).size(20.0).strong());
                        ui.add(egui::Label::new(tr("Sync a dub to the original audio track: compare them on an overlaid spectrogram and waveform, find the speed change and delay, cut and realign, and export.")).wrap());
                        ui.label(RichText::new(tr("Based on the ideas of compare2 from hdaudio-tools.")).weak());
                        let repo = env!("CARGO_PKG_REPOSITORY");
                        ui.hyperlink_to(repo.trim_start_matches("https://"), repo);
                        ui.add_space(6.0);
                        ui.label(RichText::new(tr("Icons: Lucide (ISC license)")).weak());
                    });
                });
            self.show_about = open;
        }

        if self.show_changelog {
            let mut open = true;
            let mut retry = false;
            let changelog = &self.changelog;
            window_new(ctx, icons::prefixed(icons::SCROLL_TEXT, tr("Changelog")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| match changelog {
                    ChangelogState::Idle | ChangelogState::Loading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr("Loading the changelog from GitHub\u{2026}"));
                        });
                    }
                    ChangelogState::Loaded { text: Ok(text), .. } => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            changelog_ui(ui, text, self.cfg.font);
                        });
                    }
                    ChangelogState::Loaded { text: Err(e), .. } => {
                        ui.label(RichText::new(trf!("Could not load the changelog: {error}", error = e)).weak());
                        if ui.button(tr("Retry")).clicked() {
                            retry = true;
                        }
                        ui.hyperlink_to(tr("Open it on GitHub"), changelog_page_url());
                    }
                    ChangelogState::Failed(e) => {
                        ui.label(RichText::new(trf!("Could not load the changelog: {error}", error = e)).weak());
                        if ui.button(tr("Retry")).clicked() {
                            retry = true;
                        }
                        ui.hyperlink_to(tr("Open it on GitHub"), changelog_page_url());
                    }
                });
            self.show_changelog = open;
            if retry {
                self.start_changelog_fetch();
            }
        }

        if self.show_update {
            let mut open = true;
            let mut close = false;
            let mut update = false;
            let mut running = false;
            let text = match &self.changelog {
                ChangelogState::Loaded { text: Ok(t), latest } => changelog_since_current(t, latest.as_ref()),
                ChangelogState::Loaded { text: Err(e), .. } => trf!("Could not load the release notes: {error}", error = e),
                _ => String::new(),
            };
            window_new(ctx, icons::prefixed(icons::SCROLL_TEXT, tr("Update available")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Panel::bottom("update_buttons").show_separator_line(false).show(ui, |ui| {
                        ui.add_space(6.0);
                        match &self.update {
                            UpdateState::Running { progress, version, .. } => {
                                running = true;
                                let done = progress.done.load(Ordering::Relaxed);
                                let total = progress.total.load(Ordering::Relaxed);
                                if progress.installing.load(Ordering::Relaxed) {
                                    ui.label(tr("Installing\u{2026}"));
                                    ui.add(egui::ProgressBar::new(1.0));
                                } else {
                                    ui.label(trf!("Downloading hdsync {version}\u{2026}", version));
                                    if total > 0 {
                                        ui.add(egui::ProgressBar::new((done as f32 / total as f32).min(1.0)).show_percentage());
                                    } else {
                                        ui.add(egui::ProgressBar::new(0.0).animate(true));
                                    }
                                }
                                ui.add_space(4.0);
                            }
                            UpdateState::Failed(e) => {
                                ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                                ui.hyperlink_to(tr("Download it from the releases page"), releases_url());
                                ui.add_space(4.0);
                            }
                            UpdateState::Idle => {}
                        }
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!running, egui::Button::new(tr("Update"))).clicked() {
                                update = true;
                            }
                            if ui.button(tr("Cancel")).clicked() {
                                close = true;
                            }
                        });
                    });
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        changelog_ui(ui, &text, self.cfg.font);
                    });
                });
            let mut keep_open = open && !close;
            if update {
                if let Some(target) = update::supported() {
                    self.start_update(target);
                } else {
                    ctx.open_url(egui::OpenUrl::new_tab(releases_url()));
                    keep_open = false;
                }
            }
            if !keep_open {
                if let UpdateState::Running { progress, .. } = &self.update {
                    progress.cancel.store(true, Ordering::Relaxed);
                } else {
                    self.update = UpdateState::Idle;
                }
                self.show_update = false;
            }
        }

        self.pending_ui(ctx);
    }
}

const SHORTCUTS: &[(&[&str], &str)] = &[
    (&[tr_mark!("Mouse wheel"), tr_mark!("Drag"), tr_mark!("Drag in the overview bar")], tr_mark!("Move the timeline")),
    (&[tr_mark!("Left / Right")], tr_mark!("Move by {0} (picture moves with the arrow)")),
    (&[tr_mark!("Up / Down")], tr_mark!("Move by {1}")),
    (&["PgUp / PgDn"], tr_mark!("Move by {2}")),
    (&["[ / ]"], tr_mark!("Move by {3}")),
    (&[tr_mark!("Steps button below the overview bar")], tr_mark!("Set how far these keys move")),
    (
        &[tr_mark!("Shift + the keys above"), tr_mark!("Shift + drag")],
        tr_mark!("Move only the second track: the segment under the mouse (the one at the position line when the mouse is not over the picture)"),
    ),
    (&[tr_mark!("Click in the overview bar")], tr_mark!("Jump to that time")),
    (&["Home / End"], tr_mark!("Go to the start / end")),
    (&["0 ... 9"], tr_mark!("Go to the start, 10% ... 90%")),
    (&["Shift+0"], tr_mark!("Reset the delay (of the segment under the mouse)")),
    (&["+ / -", tr_mark!("Shift + wheel / pinch")], tr_mark!("Zoom the time axis around the mouse pointer")),
    (&["Ctrl + / Ctrl -"], tr_mark!("Brighter / darker")),
    (&["R"], tr_mark!("Cycle resample, time-stretch, untouched")),
    (&["S"], tr_mark!("Search the delay (one column precision) where you click, at the mouse or at the position line, as the Mode button says; while it waits for a click the mouse wheel resizes the compared range")),
    (&["Shift+S"], tr_mark!("Search the delay to 1 ms (like S: the segment at the chosen time, around that time)")),
    (&["Ctrl+S"], tr_mark!("Search the delay to 1 sample")),
    (&["T"], tr_mark!("Match the second track's pitch to the original where you click, at the mouse or at the position line, as the Mode button says (see Pitch)")),
    (&["E"], tr_mark!("Cycle the level meter: RMS, peak, hidden")),
    (&["H"], tr_mark!("Show or hide the original in the picture")),
    (&["V"], tr_mark!("Show or hide the video preview (needs an open file with video): mpv, or the built-in window (Tools setup chooses; also used where mpv is not found and for a video that only the second track has). While playing it shows the picture at the moment heard (the sound starts when the first picture is there) and keeps the last picture when playing stops. In mpv, seeking, stepping, pausing and playing move hdsync too. In the built-in window all keys work too; double click or F11: full screen, Esc leaves it; drag the picture to move the window")),
    (&["P"], tr_mark!("Play only the second track, from the mouse position (the position line when the mouse is not over the picture); the play button then repeats this mode")),
    (&["O"], tr_mark!("Play both tracks mixed, from the mouse position; the play button then repeats this mode")),
    (&["L"], tr_mark!("Play the original on the left and the second track on the right, from the mouse position; the play button then repeats this mode")),
    (&["Shift+P"], tr_mark!("Play only the original, from the mouse position")),
    (&[tr_mark!("Space")], tr_mark!("Play from the position line until stopped (or the end), in the play mode of the play button; it follows the position line, changes of the edit are heard a moment later, and moving the position goes on from there. While it plays, P, O, L and Shift+P switch what is heard. Space again stops")),
    (&["Esc"], tr_mark!("Stop playing (also cancels a C, S or T that waits for a click)")),
    (&["C"], tr_mark!("Cut the second track where you click (Esc or C again cancels), at the mouse or at the position line, as the Mode button says")),
    (&["Shift+C"], tr_mark!("Line the segment under the mouse up with the one before it")),
    (&["Backspace"], tr_mark!("Jump to the last cut and back")),
    (&["Delete"], tr_mark!("Delete the segment of the second track under the mouse (at the position line when the mouse is not over the picture), leaving a gap; the other segments stay")),
    (&["Shift+Delete"], tr_mark!("Delete that segment and move every segment after it earlier by its length (closes the gap)")),
    (&["Ctrl+Delete"], tr_mark!("Remove the cut nearest to the position line")),
    (&["Ctrl+Z"], tr_mark!("Undo the last change of the cuts, delays, gaps and pitch")),
    (&["Ctrl+Y", "Ctrl+Shift+Z"], tr_mark!("Redo")),
    (&["Ctrl+E / Ctrl+Shift+E"], tr_mark!("Export the cut second track with its project file / write only the project file")),
    (&["Ctrl+O / Ctrl+Shift+O"], tr_mark!("Open the original / second track")),
    (&[tr_mark!("Wheel beside the spectrogram (left gutter, right column)")], tr_mark!("Scroll the frequency range by a fifth of the visible range per notch")),
    (&[tr_mark!("Ctrl + wheel beside the spectrogram")], tr_mark!("Zoom the frequency axis around the mouse pointer")),
    (&[tr_mark!("Drag the divider")], tr_mark!("Resize the panes (spectrogram, level meter, waveform)")),
    (&["F1"], tr_mark!("Show this list")),
];

/// Frame of the window title bars: the default window frame with a smaller vertical margin
/// (the title bar height is the heading row height plus the frame's vertical margin).
pub(super) fn title_frame(ctx: &egui::Context) -> egui::Frame {
    let style = ctx.global_style();
    let x = style.spacing.window_margin.left;
    egui::Frame::window(&style).inner_margin(egui::Margin::symmetric(x, 1))
}

/// A window with the shared title look and a title centred on the full window width.
/// egui centres the title in the space left of the close button, so a spacer as wide as that
/// button (same size as egui's `title_ui` allocates) is put before the title when `closable`
/// (the window then also gets `.open(..)`), which balances it.
pub(super) fn window_new(ctx: &egui::Context, text: impl Into<String>, closable: bool) -> egui::Window<'static> {
    let style = ctx.global_style();
    let heading = egui::TextStyle::Heading.resolve(&style);
    let height = ctx.fonts_mut(|f| f.row_height(&heading));
    let side = height.max(style.spacing.icon_width);
    let mut atoms = egui::Atoms::default();
    if closable {
        atoms.push_right(egui::Atom::custom(egui::IdSalt::new("title_balance"), Vec2::splat(side)));
    }
    atoms.push_right(title(ctx, text));
    egui::Window::new(atoms)
}

/// Title text of the windows: the heading size at 85%, so every window's title bar matches.
pub(super) fn title(ctx: &egui::Context, text: impl Into<String>) -> RichText {
    let size = egui::TextStyle::Heading.resolve(&ctx.global_style()).size * 0.85;
    RichText::new(text).size(size)
}

fn stream_channels(s: &crate::ffmpeg::AudioStream) -> String {
    if s.layout.is_empty() {
        trf!("{channels} ch", channels = s.channels)
    } else {
        trf!("{layout} ({channels} ch)", layout = crate::ffmpeg::layout_label(&s.layout, s.channels), channels = s.channels)
    }
}

impl PitchApp {
    /// Asks how the original is brought to the second track's channels (see `downmix_prompt_needed`).
    /// The export window: format, its settings and the normalization.
    fn export_window(&mut self, ctx: &egui::Context) {
        if !self.show_export {
            return;
        }
        let Some(stream) = self.tracks[1].as_ref().map(|t| t.stream.clone()) else {
            self.show_export = false;
            return;
        };
        let (channels, rate) = (stream.channels as usize, stream.sample_rate);
        if let Some(grid) = self.frames() {
            self.frame_export_window(ctx, grid, &stream);
            return;
        }
        let mut open = true;
        let (mut go, mut cancel) = (false, false);
        let s = &mut self.export_settings;
        window_new(ctx, icons::prefixed(icons::FILE_INPUT, tr("Export")), true)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(trf!("Second track: {channels}, {rate} Hz", channels = stream_channels(&stream), rate));
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for f in ExportFormat::ALL {
                        let why = f.unavailable(channels, &stream.layout, rate);
                        let r = ui.add_enabled(why.is_none(), egui::RadioButton::new(s.format == f, f.label()));
                        let r = match &why {
                            Some(why) => r.on_disabled_hover_text(why.as_str()),
                            None => r,
                        };
                        if r.clicked() {
                            s.format = f;
                        }
                    }
                });
                ui.add_space(4.0);
                let f = s.format;
                match f {
                    ExportFormat::Wav => {
                        ui.horizontal(|ui| {
                            ui.label(tr("Sample format"));
                            ui.radio_value(&mut s.wav_bits, 16, tr("16-bit")).on_hover_text(tr("With triangular dither"));
                            ui.radio_value(&mut s.wav_bits, 24, tr("24-bit"));
                            ui.radio_value(&mut s.wav_bits, 32, tr("32-bit float"));
                        });
                        ui.label(RichText::new(tr("RF64 is used automatically when the file gets over 4 GB.")).weak());
                    }
                    ExportFormat::Flac => {
                        ui.horizontal(|ui| {
                            ui.label(tr("Bit depth"));
                            ui.radio_value(&mut s.flac_bits, 16, tr("16-bit")).on_hover_text(tr("With triangular dither"));
                            ui.radio_value(&mut s.flac_bits, 24, tr("24-bit"));
                        });
                        ui.horizontal(|ui| {
                            ui.label(tr("Compression level"));
                            ui.add(egui::Slider::new(&mut s.flac_level, 0..=12))
                                .on_hover_text(tr("Higher is smaller and slower; the audio is the same"));
                        });
                    }
                    ExportFormat::Ac3 | ExportFormat::Eac3 | ExportFormat::Aac | ExportFormat::Opus => {
                        let list = f.bitrates(channels);
                        let bitrate = s.bitrate_mut(f).unwrap();
                        ui.horizontal(|ui| {
                            ui.label(tr("Bitrate"));
                            egui::ComboBox::from_id_salt("export_bitrate")
                                .selected_text(format!("{bitrate} kb/s"))
                                .show_ui(ui, |ui| {
                                    for b in list {
                                        ui.selectable_value(bitrate, b, format!("{b} kb/s"));
                                    }
                                });
                            ui.label(RichText::new(trf!("default {bitrate} kb/s", bitrate = f.default_bitrate(channels))).weak());
                        });
                        if matches!(f, ExportFormat::Ac3 | ExportFormat::Eac3) {
                            ui.horizontal(|ui| {
                                ui.label("Dialnorm");
                                ui.add(egui::Slider::new(&mut s.dialnorm, -31..=-1).suffix(" dB"))
                                    .on_hover_text(tr("The dialogue level stored in the stream (-31: no change in a decoder's level)"));
                            });
                        }
                    }
                }
                if let Some(note) = f.rate_note(rate) {
                    ui.label(RichText::new(note).color(icons::AMBER));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(tr("Normalize"));
                    ui.radio_value(&mut s.normalize, Normalize::Off, tr("Off"));
                    ui.radio_value(&mut s.normalize, Normalize::Peak, tr("Peak"));
                    ui.radio_value(&mut s.normalize, Normalize::Lufs, "LUFS");
                });
                match s.normalize {
                    Normalize::Off => {}
                    Normalize::Peak => {
                        ui.horizontal(|ui| {
                            ui.label(tr("Peak"));
                            ui.add(egui::Slider::new(&mut s.peak_db, -20.0..=0.0).suffix(" dBFS").fixed_decimals(1));
                        });
                    }
                    Normalize::Lufs => {
                        ui.horizontal(|ui| {
                            ui.label(tr("Loudness"));
                            ui.add(egui::Slider::new(&mut s.lufs, -40.0..=-5.0).suffix(" LUFS").fixed_decimals(1));
                        });
                        ui.horizontal(|ui| {
                            ui.label(tr("True-peak ceiling"));
                            ui.add(egui::Slider::new(&mut s.tp_ceiling, -10.0..=0.0).suffix(" dBTP").fixed_decimals(1))
                                .on_hover_text(tr("When the gain would put the true peak above this, it is lowered (there is no limiter)"));
                        });
                    }
                }
                if s.normalize != Normalize::Off {
                    ui.label(RichText::new(tr("The audio is processed twice: a first pass measures it (nothing is written), the second encodes it with one gain.")).weak());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    go = ui.button(rich(icons::FILE_INPUT, icons::AMBER, tr("Export..."), ui)).clicked();
                    cancel = ui.button(tr("Cancel")).clicked();
                });
            });
        self.show_export = open && !cancel;
        if go {
            self.export_save_dialog();
        }
    }

    /// The export window while frame-based editing is active: nothing to choose but the file, the rest is fixed by
    /// the frames that are copied.
    fn frame_export_window(&mut self, ctx: &egui::Context, grid: crate::frames::FrameGrid, stream: &crate::ffmpeg::AudioStream) {
        use crate::frames::FrameAction;
        let (copied, from_original, encoded) = self
            .frame_plan_for(grid)
            .map(|p| {
                let n = |f: fn(&FrameAction) -> bool| p.actions.iter().filter(|a| f(a)).count();
                (n(|a| matches!(a, FrameAction::Copy(_))), n(|a| matches!(a, FrameAction::CopyOriginal(_))), n(|a| matches!(a, FrameAction::Encode)))
            })
            .unwrap_or((0, 0, 0));
        let fills_copied = self.fill_copy().is_some();
        let codec = super::frame_edit::codec_label(grid.codec);
        let ext = grid.codec.extension();
        let mut open = true;
        let (mut go, mut cancel) = (false, false);
        window_new(ctx, icons::prefixed(icons::FILE_INPUT, tr("Export")), true)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(RichText::new(tr("Frame-based export")).heading());
                ui.label(trf!("Second track: {channels}, {rate} Hz", channels = stream_channels(stream), rate = stream.sample_rate));
                ui.add_space(6.0);
                ui.add_enabled_ui(false, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(tr("Format"));
                        let _ = ui.radio(true, trf!("{codec} (raw .{ext})", codec, ext));
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr("Bitrate, channels, sample rate"));
                        ui.label(tr("as the second track"));
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr("Normalize"));
                        let _ = ui.radio(true, tr("Off"));
                    });
                })
                .response
                .on_disabled_hover_text(tr("Fixed: the copied frames stay byte for byte as they are, so nothing may change the samples (format, bitrate, channels, normalization, gain)"));
                ui.label(RichText::new(tr("Fixed by the frames that are copied unchanged.")).weak());
                ui.add_space(6.0);
                let total = copied + from_original + encoded;
                ui.label(trf!("{copied} of {total} frames are copied, {encoded} are re-encoded with ffmpeg.", copied, total, encoded));
                if fills_copied {
                    ui.label(trf!("{from_original} of {total} frames are copied from the original (its fills).", from_original, total));
                }
                ui.label(RichText::new(tr("A silent start gets a quiet frame of the file as its first frame, so the stream starts with the file's own header.")).weak());
                // AC-3 and E-AC-3 always, DTS when the source has embedded dynamic range coefficients.
                if matches!(grid.codec, crate::frames::FrameCodec::Ac3 | crate::frames::FrameCodec::Eac3) || (grid.codec == crate::frames::FrameCodec::Dts && grid.drc) {
                    ui.label(RichText::new(tr(crate::frame_export::DRC_NOTE)).color(icons::AMBER));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    go = ui.button(rich(icons::FILE_INPUT, icons::AMBER, tr("Export..."), ui)).clicked();
                    cancel = ui.button(tr("Cancel")).clicked();
                });
            });
        self.show_export = open && !cancel;
        if go {
            self.export_save_dialog();
        }
    }

    /// What the last frame-based export did.
    fn frame_report_window(&mut self, ctx: &egui::Context) {
        let Some(report) = &self.frame_report else { return };
        let mut open = true;
        window_new(ctx, icons::prefixed(icons::FILE_INPUT, tr("Frame-based export")), true)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                for line in report.lines() {
                    ui.add(egui::Label::new(line).wrap());
                }
            });
        if !open {
            self.frame_report = None;
        }
    }

    fn downmix_prompt_window(&mut self, ctx: &egui::Context) {
        if self.picker.is_some() || !self.downmix_prompt_needed() {
            return;
        }
        let (Some(orig), Some(dub)) = (self.tracks[0].as_ref(), self.tracks[1].as_ref()) else { return };
        let (from, to, n) = (stream_channels(&orig.stream), stream_channels(&dub.stream), dub.stream.channels);
        let mut chosen = None;
        window_new(ctx, icons::prefixed(icons::AUDIO_WAVEFORM, tr("Downmix the original")), false)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(trf!(
                    "The original is {from}, the second track {to}. How should the original be brought to {n} channels, for the spectrogram, playback and the gaps filled from it?",
                    from,
                    to,
                    n
                ));
                ui.add_space(8.0);
                let labels = [format!("ffmpeg (-ac {n})"), tr("Dolby coefficients").to_owned()];
                let font = egui::TextStyle::Button.resolve(ui.style());
                let color = ui.visuals().text_color();
                let pad = ui.spacing().button_padding.x * 2.0;
                let row_w: f32 = labels
                    .iter()
                    .map(|t| ui.painter().layout_no_wrap(t.clone(), font.clone(), color).size().x + pad)
                    .sum::<f32>()
                    + ui.spacing().item_spacing.x;
                let lead = ((ui.available_width() - row_w) / 2.0 - ui.spacing().item_spacing.x).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(lead);
                    if ui.button(labels[0].as_str()).on_hover_text(tr("ffmpeg's own conversion")).clicked() {
                        chosen = Some(FillDownmix::Ffmpeg);
                    }
                    if ui
                        .button(labels[1].as_str())
                        .on_hover_text(tr("Centre and surrounds at 0.7071, LFE dropped, not normalized"))
                        .clicked()
                    {
                        chosen = Some(FillDownmix::Dolby);
                    }
                });
            });
        if let Some(d) = chosen {
            self.set_fill_downmix(d);
        }
    }
}
