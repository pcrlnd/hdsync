//! The "Tools setup" window: how ffmpeg, ffprobe and sox are found (automatically, set manually or
//! downloaded to the tools folder), with the installed and latest versions and the downloads (in
//! background threads).

use super::windows::{title_frame, window_new};
use super::PitchApp;
use crate::ffmpeg;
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
        Action::Install => ("not installed", Some(icons::ORANGE)),
        Action::Update => ("update available", Some(icons::AMBER)),
        Action::Download => ("download available", Some(icons::AMBER)),
        Action::UpToDate => ("up to date", Some(icons::LIME)),
        Action::Newer => ("newer than the release", None),
        Action::Unavailable => ("no build for this system", None),
        Action::Failed => ("could not check", Some(icons::RED)),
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
                    self.tools_window = Some(ToolsWindow { check, rows, running: Vec::new() });
                }
                None => {
                    self.show_tools = false;
                    self.error("Cannot find the folder of hdsync to download the tools to.");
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
                finished.push((r.names.clone(), r.names.iter().map(|_| Err("the download stopped unexpectedly".to_owned())).collect()));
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
            self.error(format!("Download failed: {}", problems.join("; ")));
        } else if !saved.is_empty() {
            let dir = tools::tools_dir().map_or(String::new(), |d| format!(" to {}", d.display()));
            self.info(format!("Downloaded {}{dir}", saved.join(", ")));
        } else if cancelled {
            self.info("Download cancelled");
        }
    }

    /// Switches to `mode`: finds the tools that way, saves the config and says what was found.
    fn apply_tools_mode(&mut self, ctx: &egui::Context, mode: ToolsMode) {
        self.cfg.tools_mode = mode;
        self.tools = ffmpeg::locate(mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
        match self.tools.as_ref().and_then(|t| t.ffmpeg.parent()).map(|d| d.display().to_string()) {
            Some(d) if !self.tools_missing() => self.info(format!("Using ffmpeg from {d}")),
            _ => match mode {
                ToolsMode::Downloaded => self.error("The tools are not downloaded yet: use Download below"),
                ToolsMode::Manual if self.cfg.ffmpeg_path.trim().is_empty() => self.error("Tools were not found: choose the folder of ffmpeg and ffprobe below"),
                _ => self.error("Tools were not found"),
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
            self.error(format!("{} does not run as sox", file.display()));
            return;
        }
        self.cfg.sox_path = file.to_string_lossy().into_owned();
        self.tools = ffmpeg::locate(self.cfg.tools_mode, &self.cfg.ffmpeg_path, &self.cfg.sox_path);
        self.save_config(ctx, true);
        self.info(format!("Using sox from {}", file.display()));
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
        let mut mpv_text = self.cfg.mpv_path.clone();
        let mpv_hint = self.mpv.found_path(self.cfg.mpv_path.trim()).map_or("not found".to_owned(), |p| p.display().to_string());
        let decoder = crate::video::decoder_in_use();
        let mut picked_player: Option<VideoPlayer> = None;
        let mut picked_decoding: Option<VideoDecoding> = None;
        let mut choose_mpv = false;
        let max_height = (ctx.content_rect().height() - 90.0).max(200.0);
        window_new(ctx, icons::prefixed(icons::FILE_INPUT, "Tools setup"), true)
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
              egui::ScrollArea::vertical().auto_shrink([true, true]).max_height(max_height).show(ui, |ui| {
                if ui.radio(mode == ToolsMode::Auto, "Find automatically").clicked() {
                    picked_mode = Some(ToolsMode::Auto);
                }
                ui.label(RichText::new("Looks in the tools folder, the folder of hdsync, in PATH (and Homebrew on macOS).").small().weak());
                ui.add_space(6.0);

                if ui.radio(mode == ToolsMode::Manual, "Set up manually").clicked() {
                    picked_mode = Some(ToolsMode::Manual);
                }
                ui.label(RichText::new("Uses the ffmpeg, ffprobe and sox you choose.").small().weak());
                if mode == ToolsMode::Manual {
                    ui.add_space(2.0);
                    egui::Grid::new("tools_manual_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("ffmpeg and ffprobe");
                        if ffmpeg_path.is_empty() {
                            ui.label(RichText::new("not set").weak());
                        } else {
                            ui.add(egui::Label::new(&ffmpeg_path).extend());
                        }
                        if ui.button("Choose folder\u{2026}").clicked() {
                            choose_folder = true;
                        }
                        ui.end_row();
                        ui.label("sox");
                        if sox_path.is_empty() {
                            ui.label(RichText::new("found automatically").weak());
                        } else {
                            ui.add(egui::Label::new(&sox_path).extend());
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Choose\u{2026}").clicked() {
                                choose_sox = true;
                            }
                            if ui.add_enabled(!sox_path.is_empty(), egui::Button::new("Automatic")).clicked() {
                                sox_auto = true;
                            }
                        });
                        ui.end_row();
                    });
                }
                ui.add_space(6.0);

                if ui.radio(mode == ToolsMode::Downloaded, "Download to the tools folder").clicked() {
                    picked_mode = Some(ToolsMode::Downloaded);
                }
                ui.scope(|ui| {
                    ui.set_max_width(700.0);
                    ui.label(RichText::new(format!("Downloads ffmpeg, ffprobe and sox to {tools_dir} and uses only those.")).small().weak());
                });
                if mode == ToolsMode::Downloaded {
                    ui.add_space(4.0);
                    match &win.check {
                        CheckState::Checking(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Checking the installed and the latest versions\u{2026}");
                            });
                        }
                        CheckState::Ready(check) => {
                            egui::Grid::new("tools_grid").num_columns(4).spacing([16.0, 8.0]).striped(true).show(ui, |ui| {
                                for h in ["Tool", "Installed", "Latest", "Status"] {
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
                                        ui.add(egui::Label::new(RichText::new("failed").color(icons::RED)).extend());
                                    } else if row.status == Status::Cancelled {
                                        ui.add(egui::Label::new("cancelled").extend());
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
                                if ui.button("Cancel").clicked() {
                                    cancel_all = true;
                                }
                            } else if todo {
                                if ui.button(if missing { "Download" } else { "Update" }).clicked() {
                                    start.extend((0..check.jobs.len()).filter(|&j| check.job_todo(j) && check.job_available(j) && !running_job(j)));
                                }
                            } else if ui.add_enabled(any_available, egui::Button::new("Download again")).clicked() {
                                start.extend((0..check.jobs.len()).filter(|&j| check.job_available(j) && !running_job(j)));
                            }
                        }
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new("In use").strong());
                egui::Grid::new("tools_in_use_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                    let rows = [
                        ("ffmpeg", in_use.as_ref().map(|t| t.ffmpeg.display().to_string()), "not found"),
                        ("ffprobe", in_use.as_ref().map(|t| t.ffprobe.display().to_string()), "not found"),
                        ("sox", in_use.as_ref().and_then(|t| t.sox.as_ref()).map(|p| p.display().to_string()), "not found"),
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
                ui.label(RichText::new("Video").strong());
                egui::Grid::new("tools_video_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Player");
                    ui.horizontal(|ui| {
                        if ui.radio(player == VideoPlayer::Mpv, "mpv").clicked() {
                            picked_player = Some(VideoPlayer::Mpv);
                        }
                        if ui.radio(player == VideoPlayer::Builtin, "Built-in").clicked() {
                            picked_player = Some(VideoPlayer::Builtin);
                        }
                    });
                    ui.label("");
                    ui.end_row();
                    ui.label("mpv location");
                    ui.add(egui::TextEdit::singleline(&mut mpv_text).hint_text(mpv_hint.as_str()).desired_width(300.0));
                    ui.horizontal(|ui| {
                        if ui.button("Choose\u{2026}").clicked() {
                            choose_mpv = true;
                        }
                        if ui.add_enabled(!mpv_text.trim().is_empty(), egui::Button::new("Automatic")).clicked() {
                            mpv_text.clear();
                        }
                    });
                    ui.end_row();
                    ui.label("Decoding");
                    ui.horizontal(|ui| {
                        if ui.radio(decoding == VideoDecoding::Gpu, "Graphics card").clicked() {
                            picked_decoding = Some(VideoDecoding::Gpu);
                        }
                        if ui.radio(decoding == VideoDecoding::Cpu, "Processor").clicked() {
                            picked_decoding = Some(VideoDecoding::Cpu);
                        }
                    });
                    ui.label("");
                    ui.end_row();
                    ui.label("In use");
                    ui.add(egui::Label::new(RichText::new(decoder.unwrap_or("-")).weak()).extend());
                    ui.label("");
                    ui.end_row();
                });
                ui.scope(|ui| {
                    ui.set_max_width(520.0);
                    ui.label(RichText::new("mpv is optional (never downloaded): without it the built-in window shows the video. Decoding is for the built-in window only.").small().weak());
                });
              });
            });
        self.show_tools = open;
        if mpv_text != self.cfg.mpv_path {
            self.cfg.mpv_path = mpv_text;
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
