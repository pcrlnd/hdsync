//! The "Tools setup" window: how ffmpeg, ffprobe and sox are found (automatically, set manually or
//! downloaded to the tools folder), with the installed and latest versions and the downloads (in
//! background threads).

use super::mpv_bridge::MpvSearch;
use super::windows::{title_frame, window_new};
use super::PitchApp;
use crate::ffmpeg;
use crate::i18n::{tr, trf};
use crate::icons;
use crate::tools::{self, Action, Check, Status, ToolInfo};
use crossbeam_channel::{Receiver, TryRecvError};
use crate::config::{ToolsMode, VideoDecoding, VideoPlayer};
use eframe::egui::{self, Align2, Color32, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

enum CheckState {
    /// Reading what is installed and asking for the latest versions.
    Checking(Receiver<Check>),
    Ready(Arc<Check>),
}

struct RunningJob {
    job: usize,
    names: Vec<&'static str>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Vec<Result<(), String>>>,
}

pub(super) struct ToolsWindow {
    check: CheckState,
    /// The progress of ffmpeg, ffprobe and sox (in [`tools::NAMES`] order).
    rows: Vec<Arc<tools::Row>>,
    running: Vec<RunningJob>,
    /// The text of the mpv location field while it is being edited (not applied yet).
    mpv_edit: Option<String>,
}

/// What the mpv location field shows: the configured location, else the mpv that was found.
fn mpv_shown(configured: &str, search: &MpvSearch) -> String {
    if !configured.trim().is_empty() {
        return configured.to_owned();
    }
    match search {
        MpvSearch::Found(p, _) => p.display().to_string(),
        _ => String::new(),
    }
}

/// The text after the decoding radios: which decoder shows the open built-in video.
fn decoder_note(player: VideoPlayer, video_open: bool, name: Option<&str>) -> Option<String> {
    (player == VideoPlayer::Builtin && video_open).then_some(name).flatten().map(|n| trf!("now: {name}", name = n))
}

/// The hint of the empty field.
fn mpv_hint(search: &MpvSearch) -> &'static str {
    if *search == MpvSearch::Searching { tr("searching...") } else { tr("not found") }
}

/// The new `mpv_path` after `typed` is applied to the field that showed `shown`; `None`: nothing changes.
fn mpv_apply(configured: &str, shown: &str, typed: &str) -> Option<String> {
    let t = typed.trim();
    let t = t.strip_prefix('"').unwrap_or(t);
    let t = t.strip_suffix('"').unwrap_or(t).trim();
    if t.is_empty() {
        return (!configured.trim().is_empty()).then(String::new);
    }
    (t != shown.trim() && t != configured.trim()).then(|| t.to_owned())
}

/// The note under the field: the configured location is not an mpv and the search was used instead.
fn mpv_note(configured: &str, search: &MpvSearch) -> Option<String> {
    if configured.trim().is_empty() {
        return None;
    }
    match search {
        MpvSearch::Searching | MpvSearch::Found(_, true) => None,
        MpvSearch::Found(p, false) => Some(trf!("No mpv at this location, using {path}", path = p.display())),
        MpvSearch::Missing => Some(tr("No mpv at this location, and none found automatically").to_owned()),
    }
}

/// The mpv location field with its Choose and Automatic buttons; `edit` is the buffer while the field is being
/// edited. Esc drops the buffer and the focus (the field keeps Esc from the focus handling of egui, which would
/// drop the focus before this code runs, and the app sees no Esc: it does not read keys while a field has focus).
/// Returns whether Choose and Automatic were clicked.
fn mpv_location_row(ui: &mut egui::Ui, id: egui::Id, edit: &mut Option<String>, configured: &str, shown: &str, hint: &str) -> (bool, bool, egui::Rect) {
    let ctx = ui.ctx().clone();
    let esc = ctx.memory(|m| m.has_focus(id)) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if esc {
        *edit = None;
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
    let mut text = edit.clone().unwrap_or_else(|| shown.to_owned());
    // Like the text edit's own filter (arrows move the cursor, Tab leaves) but Esc stays with the field.
    let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: false, escape: true };
    let field = ui.add(egui::TextEdit::singleline(&mut text).id(id).hint_text(hint).desired_width(MPV_COL_W).event_filter(filter));
    // The frame the field loses focus (Enter) still has the last typed text.
    if !esc && (field.has_focus() || field.lost_focus()) {
        *edit = Some(text);
    }
    let (mut choose, mut auto) = (false, false);
    let rect = ui.horizontal(|ui| {
        choose = ui.button(tr("Choose\u{2026}")).clicked();
        let differs = edit.as_ref().is_some_and(|e| e.trim() != shown.trim());
        auto = ui.add_enabled(!configured.trim().is_empty() || differs, egui::Button::new(tr("Automatic"))).clicked();
    }).response.rect;
    (choose, auto, rect)
}

/// The width of the second column of the Video grid (the field, the note, the radios): fixed, so the window does
/// not change its width when the decoder name or the note appears.
const MPV_COL_W: f32 = 320.0;

/// What the Video grid shows.
struct VideoGridIn<'a> {
    player: VideoPlayer,
    decoding: VideoDecoding,
    id: egui::Id,
    configured: &'a str,
    shown: &'a str,
    hint: &'a str,
    note: Option<&'a str>,
    decoder_note: Option<&'a str>,
}

struct VideoGridOut {
    picked_player: Option<VideoPlayer>,
    picked_decoding: Option<VideoDecoding>,
    choose: bool,
    auto: bool,
    /// The rectangles of the grid and of the third column's buttons (the layout test).
    grid_rect: egui::Rect,
    buttons_rect: egui::Rect,
}

/// The Video grid of the Tools setup window: player, mpv location with its buttons and note, decoding.
fn video_grid(ui: &mut egui::Ui, g: &VideoGridIn, edit: &mut Option<String>) -> VideoGridOut {
    let mut out = VideoGridOut { picked_player: None, picked_decoding: None, choose: false, auto: false, grid_rect: egui::Rect::NOTHING, buttons_rect: egui::Rect::NOTHING };
    let grid = egui::Grid::new("tools_video_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.label(tr("Player"));
        ui.horizontal(|ui| {
            ui.set_min_width(MPV_COL_W);
            if ui.radio(g.player == VideoPlayer::Mpv, "mpv").clicked() {
                out.picked_player = Some(VideoPlayer::Mpv);
            }
            if ui.radio(g.player == VideoPlayer::Builtin, tr("Built-in")).clicked() {
                out.picked_player = Some(VideoPlayer::Builtin);
            }
        });
        ui.label("");
        ui.end_row();
        if g.player == VideoPlayer::Builtin {
            ui.label("");
            ui.scope(|ui| {
                ui.set_width(MPV_COL_W);
                let text = icons::prefixed(icons::TRIANGLE_ALERT, tr("Experimental: a simple preview window, not a real player. Smooth on Windows with H.264, laggy on macOS, untested on Linux. Use mpv for a reliable preview."));
                ui.add(egui::Label::new(RichText::new(text).small().color(icons::YELLOW)).wrap());
            });
            ui.label("");
            ui.end_row();
        }
        ui.label(tr("mpv location"));
        (out.choose, out.auto, out.buttons_rect) = mpv_location_row(ui, g.id, edit, g.configured, g.shown, g.hint);
        ui.end_row();
        if let Some(note) = g.note {
            ui.label("");
            ui.scope(|ui| {
                ui.set_width(MPV_COL_W);
                ui.add(egui::Label::new(RichText::new(note).small().color(icons::AMBER)).wrap());
            });
            ui.label("");
            ui.end_row();
        }
        let builtin = g.player == VideoPlayer::Builtin;
        ui.add_enabled_ui(builtin, |ui| {
            ui.label(tr("Decoding"));
        }).response.on_disabled_hover_text(tr("Only for the built-in window"));
        ui.add_enabled_ui(builtin, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_width(MPV_COL_W);
                if ui.radio(g.decoding == VideoDecoding::Gpu, tr("Graphics card")).clicked() {
                    out.picked_decoding = Some(VideoDecoding::Gpu);
                }
                if ui.radio(g.decoding == VideoDecoding::Cpu, tr("Processor")).clicked() {
                    out.picked_decoding = Some(VideoDecoding::Cpu);
                }
                if let Some(note) = g.decoder_note {
                    ui.label(RichText::new(note).small().weak());
                }
            });
        }).response.on_disabled_hover_text(tr("Only for the built-in window"));
        ui.label("");
        ui.end_row();
    });
    out.grid_rect = grid.response.rect;
    out
}

/// After the row: the edited text is applied when the field is left (Enter, a click elsewhere, closing the window),
/// unless a button of the row was clicked (`button`): then the button wins. While the mouse button is down it
/// waits for the click. Returns the new `mpv_path`, if it changes.
fn mpv_finish(ctx: &egui::Context, id: egui::Id, edit: &mut Option<String>, button: bool, closed: bool, configured: &str, shown: &str) -> Option<String> {
    if button {
        *edit = None;
        return None;
    }
    let focused = ctx.memory(|m| m.has_focus(id));
    if edit.is_some() && (closed || (!focused && !ctx.input(|i| i.pointer.any_down()))) {
        return mpv_apply(configured, shown, &edit.take().unwrap_or_default());
    }
    None
}

impl ToolsWindow {
    /// Debug screenshots: whether the version check is done.
    #[cfg(debug_assertions)]
    pub(super) fn check_finished(&self) -> bool {
        matches!(self.check, CheckState::Ready(_))
    }
}

fn spawn_check(ctx: &egui::Context) -> Option<CheckState> {
    let dir = tools::tools_dir()?;
    let (tx, rx) = crossbeam_channel::bounded(1);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(tools::check(tools::Platform::current(), &dir, false));
        ctx.request_repaint();
    });
    Some(CheckState::Checking(rx))
}

fn status_cell(info: &ToolInfo) -> (&'static str, Option<Color32>) {
    match info.action {
        Action::Install => (tr("not installed"), Some(icons::ORANGE)),
        Action::Update => (tr("update available"), Some(icons::AMBER)),
        Action::Download => (tr("download available"), Some(icons::AMBER)),
        Action::UpToDate => (tr("up to date"), Some(icons::LIME)),
        Action::Newer => (tr("newer than the release"), None),
        Action::Unavailable => (tr("no build for this system"), None),
        Action::Failed => (tr("could not check"), Some(icons::RED)),
    }
}

impl PitchApp {
    /// Opens the window (and looks at what is installed again).
    pub(super) fn open_tools_window(&mut self, ctx: &egui::Context) {
        self.show_tools = true;
        match &mut self.tools_window {
            Some(win) => {
                if win.running.is_empty() {
                    for row in &win.rows {
                        row.reset();
                    }
                    if let Some(state) = spawn_check(ctx) {
                        win.check = state;
                    }
                }
            }
            None => match spawn_check(ctx) {
                Some(check) => {
                    let rows = tools::NAMES.iter().map(|&n| Arc::new(tools::Row::new(n))).collect();
                    self.tools_window = Some(ToolsWindow { check, rows, running: Vec::new(), mpv_edit: None });
                }
                None => {
                    self.show_tools = false;
                    self.error(tr("Cannot find the folder of hdsync to download the tools to."));
                }
            },
        }
    }

    fn start_tool_job(&mut self, job: usize) {
        let ctx = self.ctx.clone();
        let Some(win) = &mut self.tools_window else { return };
        let CheckState::Ready(check) = &win.check else { return };
        if win.running.iter().any(|r| r.job == job) || !check.job_available(job) {
            return;
        }
        let check = check.clone();
        let rows = win.rows.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let names = check.jobs[job].tools.iter().map(|&i| tools::NAMES[i]).collect();
        let flag = cancel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(check.run_job(job, &rows, &flag));
            ctx.request_repaint();
        });
        win.running.push(RunningJob { job, names, cancel, rx });
    }

    /// Picks up the finished check and downloads; after a download uses the new tools at once.
    pub(super) fn poll_tools_window(&mut self, ctx: &egui::Context) {
        let Some(win) = &mut self.tools_window else { return };
        if let CheckState::Checking(rx) = &win.check {
            if let Ok(check) = rx.try_recv() {
                win.check = CheckState::Ready(Arc::new(check));
            }
        }
        let mut finished: Vec<(Vec<&'static str>, Vec<Result<(), String>>)> = Vec::new();
        win.running.retain(|r| match r.rx.try_recv() {
            Err(TryRecvError::Empty) => true,
            Ok(results) => {
                finished.push((r.names.clone(), results));
                false
            }
            Err(TryRecvError::Disconnected) => {
                finished.push((r.names.clone(), r.names.iter().map(|_| Err(tr("the download stopped unexpectedly").to_owned())).collect()));
                false
            }
        });
        if !win.running.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if finished.is_empty() {
            return;
        }
        if let Some(state) = spawn_check(ctx) {
            win.check = state;
        }
        let mut saved: Vec<&str> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        let mut cancelled = false;
        for (names, results) in finished {
            for (name, result) in names.into_iter().zip(results) {
                match result {
                    Ok(()) => saved.push(name),
                    Err(e) if e == tools::CANCELLED => cancelled = true,
                    Err(e) => problems.push(format!("{name}: {e}")),
                }
            }
        }
        if !saved.is_empty() {
            self.tools = ffmpeg::locate(self.cfg.tools_mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
        }
        if !problems.is_empty() {
            self.error(trf!("Download failed: {problems}", problems = problems.join("; ")));
        } else if !saved.is_empty() {
            let names = saved.join(", ");
            self.info(match tools::tools_dir() {
                Some(d) => trf!("Downloaded {names} to {dir}", names, dir = d.display()),
                None => trf!("Downloaded {names}", names),
            });
        } else if cancelled {
            self.info(tr("Download cancelled"));
        }
    }

    /// Switches to `mode`: finds the tools that way, saves the config and says what was found.
    fn apply_tools_mode(&mut self, ctx: &egui::Context, mode: ToolsMode) {
        self.cfg.tools_mode = mode;
        self.tools = ffmpeg::locate(mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
        match self.tools.as_ref().and_then(|t| t.ffmpeg.parent()).map(|d| d.display().to_string()) {
            Some(d) if !self.tools_missing() => self.info(trf!("Using ffmpeg from {dir}", dir = d)),
            _ => match mode {
                ToolsMode::Downloaded => self.error(tr("The tools are not downloaded yet: use Download below")),
                ToolsMode::Manual if self.cfg.ffmpeg_path.trim().is_empty() => self.error(tr("Tools were not found: choose the folder of ffmpeg and ffprobe below")),
                _ => self.error(tr("Tools were not found")),
            },
        }
        self.save_config(ctx, true);
    }

    /// Asks for sox's file; uses it only if it runs.
    fn choose_sox(&mut self, ctx: &egui::Context) {
        let mut dialog = rfd::FileDialog::new();
        let current = std::path::Path::new(self.cfg.sox_path.trim());
        if let Some(dir) = current.parent().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        } else if current.is_dir() {
            dialog = dialog.set_directory(current);
        }
        let Some(file) = dialog.pick_file() else { return };
        if !ffmpeg::sox_works(&file) {
            self.error(trf!("{path} does not run as sox", path = file.display()));
            return;
        }
        self.cfg.sox_path = file.to_string_lossy().into_owned();
        self.tools = ffmpeg::locate(self.cfg.tools_mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
        self.save_config(ctx, true);
        self.info(trf!("Using sox from {path}", path = file.display()));
    }

    pub(super) fn tools_window_ui(&mut self, ctx: &egui::Context) {
        if !self.show_tools {
            return;
        }
        let Some(win) = &self.tools_window else { return };
        let mut open = true;
        let mut start: Vec<usize> = Vec::new();
        let mut cancel_all = false;
        let mut picked_mode: Option<ToolsMode> = None;
        let mut choose_folder = false;
        let mut choose_sox = false;
        let mut sox_auto = false;
        let mode = self.cfg.tools_mode;
        let ffmpeg_path = self.cfg.ffmpeg_path.trim().to_owned();
        let sox_path = self.cfg.sox_path.trim().to_owned();
        let tools_dir = tools::tools_dir().map_or("-".to_owned(), |d| d.display().to_string());
        let in_use = self.tools.clone();
        let player = self.cfg.video_player;
        let decoding = self.cfg.video_decoding;
        let search = self.mpv.search_state(self.cfg.mpv_path.trim());
        let mpv_configured = self.cfg.mpv_path.clone();
        let mpv_shown_text = mpv_shown(&mpv_configured, &search);
        let mpv_note_text = mpv_note(&mpv_configured, &search);
        let mut mpv_edit = win.mpv_edit.clone();
        let mpv_id = egui::Id::unique("tools_mpv_location");
        let mut mpv_auto = false;
        let decoder_note = decoder_note(player, self.video_builtin_open(), crate::video::decoder_in_use());
        let mut picked_player: Option<VideoPlayer> = None;
        let mut picked_decoding: Option<VideoDecoding> = None;
        let mut choose_mpv = false;
        let max_height = (ctx.content_rect().height() - 90.0).max(200.0);
        window_new(ctx, icons::prefixed(icons::FILE_INPUT, tr("Tools setup")), true)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
              egui::ScrollArea::vertical().auto_shrink([true, true]).max_height(max_height).show(ui, |ui| {
                if ui.radio(mode == ToolsMode::Auto, tr("Find automatically")).clicked() {
                    picked_mode = Some(ToolsMode::Auto);
                }
                ui.label(RichText::new(tr("Looks in the tools folder, the folder of hdsync, in PATH (and Homebrew on macOS).")).small().weak());
                ui.add_space(6.0);

                if ui.radio(mode == ToolsMode::Manual, tr("Set up manually")).clicked() {
                    picked_mode = Some(ToolsMode::Manual);
                }
                ui.label(RichText::new(tr("Uses the ffmpeg, ffprobe and sox you choose.")).small().weak());
                if mode == ToolsMode::Manual {
                    ui.add_space(2.0);
                    egui::Grid::new("tools_manual_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label(tr("ffmpeg and ffprobe"));
                        if ffmpeg_path.is_empty() {
                            ui.label(RichText::new(tr("not set")).weak());
                        } else {
                            ui.add(egui::Label::new(&ffmpeg_path).extend());
                        }
                        if ui.button(tr("Choose folder\u{2026}")).clicked() {
                            choose_folder = true;
                        }
                        ui.end_row();
                        ui.label("sox");
                        if sox_path.is_empty() {
                            ui.label(RichText::new(tr("found automatically")).weak());
                        } else {
                            ui.add(egui::Label::new(&sox_path).extend());
                        }
                        ui.horizontal(|ui| {
                            if ui.button(tr("Choose\u{2026}")).clicked() {
                                choose_sox = true;
                            }
                            if ui.add_enabled(!sox_path.is_empty(), egui::Button::new(tr("Automatic"))).clicked() {
                                sox_auto = true;
                            }
                        });
                        ui.end_row();
                    });
                }
                ui.add_space(6.0);

                if ui.radio(mode == ToolsMode::Downloaded, tr("Download to the tools folder")).clicked() {
                    picked_mode = Some(ToolsMode::Downloaded);
                }
                ui.scope(|ui| {
                    ui.set_max_width(700.0);
                    ui.label(RichText::new(trf!("Downloads ffmpeg, ffprobe and sox to {dir} and uses only those.", dir = tools_dir)).small().weak());
                });
                if mode == ToolsMode::Downloaded {
                    ui.add_space(4.0);
                    match &win.check {
                        CheckState::Checking(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(tr("Checking the installed and the latest versions\u{2026}"));
                            });
                        }
                        CheckState::Ready(check) => {
                            egui::Grid::new("tools_grid").num_columns(4).spacing([16.0, 8.0]).striped(true).show(ui, |ui| {
                                for h in [tr("Tool"), tr("Installed"), tr("Latest"), tr("Status")] {
                                    ui.label(RichText::new(h).strong());
                                }
                                ui.end_row();
                                for (i, info) in check.tools.iter().enumerate() {
                                    let row = win.rows[i].snapshot();
                                    ui.label(RichText::new(info.name).strong());
                                    ui.vertical(|ui| {
                                        ui.add(egui::Label::new(info.current.text()).extend());
                                        if let Some(p) = info.current.path() {
                                            ui.add(egui::Label::new(RichText::new(p.display().to_string()).small().weak()).extend());
                                        }
                                    });
                                    ui.add(egui::Label::new(info.latest.as_deref().unwrap_or("-")).extend());
                                    if row.status.running() {
                                        let bar = match row.fraction() {
                                            Some(f) => egui::ProgressBar::new(f as f32).show_percentage(),
                                            None => egui::ProgressBar::new(0.0).animate(true),
                                        };
                                        ui.add(bar.desired_width(150.0).text(row.status.text()));
                                    } else if row.status == Status::Failed {
                                        ui.add(egui::Label::new(RichText::new(tr("failed")).color(icons::RED)).extend());
                                    } else if row.status == Status::Cancelled {
                                        ui.add(egui::Label::new(tr("cancelled")).extend());
                                    } else {
                                        let (text, color) = status_cell(info);
                                        let text = match color {
                                            Some(c) => RichText::new(text).color(c),
                                            None => RichText::new(text).weak(),
                                        };
                                        ui.add(egui::Label::new(text).extend());
                                    }
                                    ui.end_row();
                                }
                            });
                            ui.scope(|ui| {
                                ui.set_max_width(700.0);
                                for (i, info) in check.tools.iter().enumerate() {
                                    let failure = win.rows[i].snapshot().error.or_else(|| info.error.clone());
                                    if let Some(e) = failure {
                                        ui.add_space(4.0);
                                        ui.add(egui::Label::new(RichText::new(format!("{}: {e}", info.name)).color(icons::RED)).wrap());
                                    }
                                }
                            });
                            ui.add_space(8.0);
                            let running_job = |job: usize| win.running.iter().any(|r| r.job == job);
                            let todo = (0..check.jobs.len()).any(|j| check.job_todo(j) && check.job_available(j));
                            let any_available = (0..check.jobs.len()).any(|j| check.job_available(j));
                            let missing = check.tools.iter().any(|t| t.action == Action::Install);
                            if !win.running.is_empty() {
                                if ui.button(tr("Cancel")).clicked() {
                                    cancel_all = true;
                                }
                            } else if todo {
                                if ui.button(if missing { tr("Download") } else { tr("Update") }).clicked() {
                                    start.extend((0..check.jobs.len()).filter(|&j| check.job_todo(j) && check.job_available(j) && !running_job(j)));
                                }
                            } else if ui.add_enabled(any_available, egui::Button::new(tr("Download again"))).clicked() {
                                start.extend((0..check.jobs.len()).filter(|&j| check.job_available(j) && !running_job(j)));
                            }
                        }
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new(tr("In use")).strong());
                egui::Grid::new("tools_in_use_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                    let rows = [
                        ("ffmpeg", in_use.as_ref().map(|t| t.ffmpeg.display().to_string()), tr("not found")),
                        ("ffprobe", in_use.as_ref().map(|t| t.ffprobe.display().to_string()), tr("not found")),
                        ("sox", in_use.as_ref().and_then(|t| t.sox.as_ref()).map(|p| p.display().to_string()), tr("not found")),
                    ];
                    for (name, path, missing) in rows {
                        ui.label(name);
                        match path {
                            Some(p) => ui.add(egui::Label::new(p).extend()),
                            None => ui.add(egui::Label::new(RichText::new(missing).weak()).extend()),
                        };
                        ui.end_row();
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new(tr("Video")).strong());
                let grid = VideoGridIn {
                    player,
                    decoding,
                    id: mpv_id,
                    configured: &mpv_configured,
                    shown: &mpv_shown_text,
                    hint: mpv_hint(&search),
                    note: mpv_note_text.as_deref(),
                    decoder_note: decoder_note.as_deref(),
                };
                let out = video_grid(ui, &grid, &mut mpv_edit);
                (picked_player, picked_decoding, choose_mpv, mpv_auto) = (out.picked_player, out.picked_decoding, out.choose, out.auto);
                ui.scope(|ui| {
                    ui.set_max_width(520.0);
                    ui.label(RichText::new(tr("mpv is optional (never downloaded): without it the built-in window shows the video. Decoding is for the built-in window only.")).small().weak());
                });
              });
            });
        self.show_tools = open;
        // The edited text is applied when the field is left (Enter, a click elsewhere, closing the window), unless a
        // button of the row was clicked: then the button wins. While the mouse button is down it waits for the click.
        let new_mpv = mpv_finish(ctx, mpv_id, &mut mpv_edit, choose_mpv || mpv_auto, !open, &self.cfg.mpv_path, &mpv_shown_text);
        if let Some(w) = &mut self.tools_window {
            w.mpv_edit = mpv_edit;
        }
        if mpv_auto {
            if !self.cfg.mpv_path.is_empty() {
                self.cfg.mpv_path.clear();
                self.save_config(ctx, true);
            }
        } else if let Some(p) = new_mpv {
            self.cfg.mpv_path = p;
            self.save_config(ctx, true);
        }
        if let Some(p) = picked_player.filter(|&p| p != self.cfg.video_player) {
            self.cfg.video_player = p;
            self.save_config(ctx, true);
        }
        if let Some(d) = picked_decoding.filter(|&d| d != self.cfg.video_decoding) {
            self.cfg.video_decoding = d;
            self.save_config(ctx, true);
        }
        if choose_mpv {
            let mut dialog = rfd::FileDialog::new();
            let current = std::path::Path::new(self.cfg.mpv_path.trim());
            if let Some(dir) = current.parent().filter(|d| d.is_dir()) {
                dialog = dialog.set_directory(dir);
            }
            if let Some(file) = dialog.pick_file() {
                self.cfg.mpv_path = file.to_string_lossy().into_owned();
                self.save_config(ctx, true);
            }
        }
        if let Some(mode) = picked_mode.filter(|&m| m != self.cfg.tools_mode) {
            self.apply_tools_mode(ctx, mode);
        }
        if choose_folder {
            let mut dialog = rfd::FileDialog::new();
            let current = std::path::Path::new(self.cfg.ffmpeg_path.trim());
            if !self.cfg.ffmpeg_path.trim().is_empty() && current.is_dir() {
                dialog = dialog.set_directory(current);
            }
            if let Some(dir) = dialog.pick_folder() {
                self.choose_ffmpeg_dir(ctx, dir);
            }
        }
        if choose_sox {
            self.choose_sox(ctx);
        }
        if sox_auto {
            self.cfg.sox_path.clear();
            self.tools = ffmpeg::locate(self.cfg.tools_mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
            self.save_config(ctx, true);
        }
        for job in start {
            self.start_tool_job(job);
        }
        if let (true, Some(win)) = (cancel_all, &self.tools_window) {
            for r in win.running.iter() {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn found(p: &str, configured: bool) -> MpvSearch {
        MpvSearch::Found(PathBuf::from(p), configured)
    }

    #[test]
    fn field_shows_the_configured_or_the_found_path() {
        assert_eq!(mpv_shown("/x/mpv", &found("/y/mpv", false)), "/x/mpv");
        assert_eq!(mpv_shown("", &found("/y/mpv", false)), PathBuf::from("/y/mpv").display().to_string());
        assert_eq!(mpv_shown("  ", &MpvSearch::Missing), "");
        assert_eq!(mpv_shown("", &MpvSearch::Searching), "");
        assert_eq!(mpv_hint(&MpvSearch::Searching), "searching...");
        assert_eq!(mpv_hint(&MpvSearch::Missing), "not found");
    }

    #[test]
    fn the_decoder_note() {
        let b = VideoPlayer::Builtin;
        assert_eq!(decoder_note(b, true, Some("Direct3D 12")), Some("now: Direct3D 12".to_owned()));
        assert_eq!(decoder_note(b, true, None), None);
        assert_eq!(decoder_note(b, false, Some("CUDA")), None);
        assert_eq!(decoder_note(VideoPlayer::Mpv, true, Some("CUDA")), None);
    }

    #[test]
    fn applying_a_text() {
        // automatic: unchanged or empty changes nothing
        assert_eq!(mpv_apply("", "/y/mpv", "/y/mpv"), None);
        assert_eq!(mpv_apply("", "/y/mpv", "  "), None);
        assert_eq!(mpv_apply("", "/y/mpv", " \"/y/mpv\" "), None);
        assert_eq!(mpv_apply("", "/y/mpv", "/z/mpv"), Some("/z/mpv".to_owned()));
        assert_eq!(mpv_apply("", "", "\"C:\\Program Files\\mpv\\mpv.exe\""), Some("C:\\Program Files\\mpv\\mpv.exe".to_owned()));
        // configured: emptied is automatic again, unchanged changes nothing
        assert_eq!(mpv_apply("/x/mpv", "/x/mpv", ""), Some(String::new()));
        assert_eq!(mpv_apply("/x/mpv", "/x/mpv", "/x/mpv"), None);
        assert_eq!(mpv_apply("/x/mpv", "/x/mpv", "/x/mpv2"), Some("/x/mpv2".to_owned()));
    }

    #[test]
    fn the_note_under_the_field() {
        assert_eq!(mpv_note("", &found("/y/mpv", false)), None);
        assert_eq!(mpv_note("", &MpvSearch::Missing), None);
        assert_eq!(mpv_note("/x", &MpvSearch::Searching), None);
        assert_eq!(mpv_note("/x", &found("/x/mpv", true)), None);
        let p = PathBuf::from("/y/mpv").display().to_string();
        assert_eq!(mpv_note("/x", &found("/y/mpv", false)), Some(format!("No mpv at this location, using {p}")));
        assert_eq!(mpv_note("/x", &MpvSearch::Missing), Some("No mpv at this location, and none found automatically".to_owned()));
    }

    // The mpv location field without a window: a headless context fed with real input events.
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

    const FOUND: &str = "/found/mpv";

    struct Harness {
        ctx: egui::Context,
        edit: Option<String>,
        configured: String,
        shown: String,
        time: f64,
    }

    #[derive(Default, Debug)]
    struct Seen {
        applied: Vec<String>,
        choose: bool,
        auto: bool,
        /// What the app's key handling would see at the start of the last frame.
        wants_keyboard: bool,
        escape_left: bool,
    }

    fn id() -> egui::Id {
        egui::Id::unique("test_mpv_field")
    }

    impl Harness {
        fn new() -> Self {
            let mut h = Harness { ctx: egui::Context::default(), edit: None, configured: String::new(), shown: FOUND.into(), time: 0.0 };
            h.frame(vec![], false);
            h.frame(vec![], false);
            h
        }

        fn frame(&mut self, events: Vec<Event>, closed: bool) -> Seen {
            self.time += 0.1;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 300.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut seen = Seen::default();
            let (edit, configured, shown) = (&mut self.edit, &self.configured, &self.shown);
            let mut new = None;
            let mut out = self.ctx.run_ui(raw, |ui| {
                seen.wants_keyboard = ui.ctx().egui_wants_keyboard_input();
                let (mut c, mut a) = (false, false);
                ui.horizontal(|ui| (c, a, _) = mpv_location_row(ui, id(), edit, configured, shown, "not found"));
                seen.escape_left = ui.input(|i| i.key_pressed(Key::Escape));
                (seen.choose, seen.auto) = (c, a);
                new = mpv_finish(ui.ctx(), id(), edit, c || a, closed, configured, shown);
            });
            out.textures_delta.clear();
            if let Some(p) = new {
                seen.applied.push(p.clone());
                self.shown = if p.is_empty() { FOUND.into() } else { p.clone() };
                self.configured = p;
            }
            seen
        }

        fn field(&self) -> Rect {
            self.ctx.read_response(id()).unwrap().rect
        }

        fn focused(&self) -> bool {
            self.ctx.memory(|m| m.has_focus(id()))
        }

        /// Press and release at `pos`; what the frames saw, together.
        fn click(&mut self, pos: Pos2) -> Seen {
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let mut all = Seen::default();
            for events in [vec![Event::PointerMoved(pos), button(true)], vec![button(false)], vec![]] {
                let s = self.frame(events, false);
                all.applied.extend(s.applied);
                all.choose |= s.choose;
                all.auto |= s.auto;
            }
            all
        }

        fn click_field(&mut self) {
            let r = self.field();
            self.click(Pos2::new(r.left() + 3.0, r.center().y));
            assert!(self.focused());
        }

        fn key(key: Key) -> Vec<Event> {
            [true, false].map(|pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE }).to_vec()
        }
    }

    #[test]
    fn typing_then_enter_applies_once() {
        let mut h = Harness::new();
        h.click_field();
        assert!(h.frame(vec![Event::Text("X".into())], false).applied.is_empty());
        assert_eq!(h.edit.as_deref(), Some(format!("X{FOUND}").as_str()));
        let s = h.frame(Harness::key(Key::Enter), false);
        assert_eq!(s.applied, vec![format!("X{FOUND}")]);
        assert!(!h.focused() && h.edit.is_none());
        assert!(h.frame(vec![], false).applied.is_empty());
    }

    #[test]
    fn arrow_keys_move_the_cursor_and_keep_the_focus() {
        let mut h = Harness::new();
        h.click_field();
        h.frame(Harness::key(Key::ArrowUp), false);
        h.frame(Harness::key(Key::ArrowDown), false);
        h.frame(vec![], false);
        assert!(h.focused());
        h.frame(Harness::key(Key::End), false);
        h.frame(Harness::key(Key::ArrowLeft), false);
        h.frame(Harness::key(Key::ArrowLeft), false);
        h.frame(vec![], false);
        assert!(h.focused());
        h.frame(vec![Event::Text("X".into())], false);
        let s = h.frame(Harness::key(Key::Enter), false);
        let n = FOUND.len();
        assert_eq!(s.applied, vec![format!("{}X{}", &FOUND[..n - 2], &FOUND[n - 2..])]);
    }

    #[test]
    fn typing_and_enter_in_one_frame_keep_the_whole_text() {
        let mut h = Harness::new();
        h.click_field();
        let mut events = vec![Event::Text("Y".into())];
        events.extend(Harness::key(Key::Enter));
        assert_eq!(h.frame(events, false).applied, vec![format!("Y{FOUND}")]);
    }

    #[test]
    fn escape_changes_nothing_and_the_app_does_not_see_it() {
        let mut h = Harness::new();
        h.click_field();
        h.frame(vec![Event::Text("X".into())], false);
        let s = h.frame(Harness::key(Key::Escape), false);
        // handle_keys runs before the window: it must see a text field with focus, and no Escape is left over.
        assert!(s.wants_keyboard);
        assert!(!s.escape_left);
        assert!(s.applied.is_empty());
        assert!(h.edit.is_none() && !h.focused());
        for _ in 0..3 {
            assert!(h.frame(vec![], false).applied.is_empty());
        }
        assert_eq!((h.configured.as_str(), h.shown.as_str()), ("", FOUND));
    }

    #[test]
    fn a_click_elsewhere_applies() {
        let mut h = Harness::new();
        h.click_field();
        h.frame(vec![Event::Text("X".into())], false);
        assert_eq!(h.click(Pos2::new(600.0, 250.0)).applied, vec![format!("X{FOUND}")]);
    }

    #[test]
    fn the_buttons_win_over_the_edited_text() {
        for auto in [true, false] {
            let mut h = Harness::new();
            h.click_field();
            h.frame(vec![Event::Text("X".into())], false);
            let r = h.field();
            let x = r.right() + if auto { 140.0 } else { 40.0 };
            let s = h.click(Pos2::new(x, r.center().y));
            assert!(s.applied.is_empty(), "auto {auto} {s:?} {r:?}");
            assert_eq!((s.auto, s.choose), (auto, !auto));
            assert!(h.edit.is_none());
        }
    }

    #[test]
    fn a_finished_search_does_not_change_the_buffer() {
        let mut h = Harness::new();
        h.shown = String::new();
        h.click_field();
        h.frame(vec![Event::Text("abc".into())], false);
        h.shown = "/late/mpv".into();
        h.frame(vec![], false);
        assert_eq!(h.edit.as_deref(), Some("abc"));
        assert_eq!(h.frame(Harness::key(Key::Enter), false).applied, vec!["abc".to_owned()]);
    }

    #[test]
    fn closing_the_window_applies() {
        let mut h = Harness::new();
        h.click_field();
        h.frame(vec![Event::Text("X".into())], false);
        assert_eq!(h.frame(vec![], true).applied, vec![format!("X{FOUND}")]);
        assert!(h.edit.is_none());
    }

    /// The grid of one context over frames: 3 without notes, then 3 with `note` and `decoder`, then 3 without
    /// again. Returns the (grid width, field width) of the frames after the first 3 and whether the buttons were
    /// inside the grid.
    fn grid_layout(player: VideoPlayer, note: Option<&str>, decoder: Option<&str>) -> (Vec<(f32, f32)>, bool) {
        let ctx = egui::Context::default();
        let (mut sizes, mut inside) = (Vec::new(), true);
        let mut edit = None;
        for n in 0..9 {
            let with = n / 3 == 1;
            let (note, decoder) = if with { (note, decoder) } else { (None, None) };
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 400.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                let g = VideoGridIn { player, decoding: VideoDecoding::Gpu, id: id(), configured: "", shown: FOUND, hint: "not found", note, decoder_note: decoder };
                let o = video_grid(ui, &g, &mut edit);
                if n >= 3 {
                    let field = ui.ctx().read_response(id()).map_or(0.0, |r| r.rect.width());
                    sizes.push((o.grid_rect.width(), field));
                    inside &= o.buttons_rect.right() <= o.grid_rect.right() + 0.5;
                }
            });
            out.textures_delta.clear();
        }
        (sizes, inside)
    }

    #[test]
    fn the_video_grid_has_a_fixed_width_with_or_without_the_notes() {
        let long = "No mpv at this location, and none found automatically";
        for player in [VideoPlayer::Builtin, VideoPlayer::Mpv] {
            for (note, dec) in [(None, Some("now: VideoToolbox")), (Some(long), None), (Some(long), Some("now: Direct3D 12"))] {
                let (sizes, inside) = grid_layout(player, note, dec);
                let (width, _) = sizes[0];
                for (n, (w, f)) in sizes.iter().enumerate() {
                    assert!((w - width).abs() < 0.5 && (f - 320.0).abs() < 0.5, "{player:?} {note:?} {dec:?} frame {n}: grid {w} field {f} (first {width})");
                }
                assert!(inside, "{player:?} {note:?} {dec:?}: the buttons leave the grid");
            }
        }
    }
}
