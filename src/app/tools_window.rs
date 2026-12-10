//! The "Download tools" window: ffmpeg, ffprobe and sox with their installed and latest versions,
//! and the downloads (in background threads).

use super::windows::{title, title_frame};
use super::PitchApp;
use crate::ffmpeg;
use crate::icons;
use crate::tools::{self, Action, Check, Status, ToolInfo};
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Align2, Color32, RichText, Vec2};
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

fn button_label(action: Action) -> &'static str {
    match action {
        Action::Install | Action::Download => "Download",
        Action::Update => "Update",
        _ => "Download again",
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
            self.tools = ffmpeg::locate(&self.cfg.ffmpeg_path);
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

    /// Stops using the ffmpeg folder of the settings, so the downloaded tools are found.
    fn use_downloaded_tools(&mut self, ctx: &egui::Context) {
        self.cfg.ffmpeg_path.clear();
        self.tools = ffmpeg::locate("");
        match self.tools.as_ref().and_then(|t| t.ffmpeg.parent()).map(|d| d.display().to_string()) {
            Some(d) => self.info(format!("Using ffmpeg from {d}")),
            None => self.error("ffmpeg and ffprobe were not found"),
        }
        self.save_config(ctx, true);
    }

    pub(super) fn tools_window_ui(&mut self, ctx: &egui::Context) {
        if !self.show_tools {
            return;
        }
        let configured = self.cfg.ffmpeg_path.trim().to_owned();
        let Some(win) = &self.tools_window else { return };
        let mut open = true;
        let mut start: Vec<usize> = Vec::new();
        let mut cancel: Option<usize> = None;
        let mut clear_path = false;
        egui::Window::new(title(ctx, format!("{}  Download tools", icons::FILE_INPUT)))
            .collapsible(false)
            .title_frame(title_frame(ctx))
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                let dir = tools::tools_dir().map_or("-".to_owned(), |d| d.display().to_string());
                ui.label(RichText::new(format!("Downloads go to: {dir}")).small().weak());
                ui.add_space(6.0);
                let CheckState::Ready(check) = &win.check else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking the installed and the latest versions\u{2026}");
                    });
                    return;
                };
                let running_job = |job: usize| win.running.iter().any(|r| r.job == job);
                egui::Grid::new("tools_grid").num_columns(5).spacing([16.0, 8.0]).striped(true).show(ui, |ui| {
                    for h in ["Tool", "Installed", "Latest", "Status", ""] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    for (i, info) in check.tools.iter().enumerate() {
                        let row = win.rows[i].snapshot();
                        ui.label(RichText::new(info.name).strong());
                        ui.vertical(|ui| {
                            ui.label(info.current.text());
                            if let Some(p) = info.current.path() {
                                ui.label(RichText::new(p.display().to_string()).small().weak());
                            }
                        });
                        ui.label(info.latest.as_deref().unwrap_or("-"));
                        if row.status.running() {
                            let bar = match row.fraction() {
                                Some(f) => egui::ProgressBar::new(f as f32).show_percentage(),
                                None => egui::ProgressBar::new(0.0).animate(true),
                            };
                            ui.add(bar.desired_width(150.0).text(row.status.text()));
                        } else if row.status == Status::Failed {
                            ui.colored_label(icons::RED, "failed");
                        } else if row.status == Status::Cancelled {
                            ui.label("cancelled");
                        } else {
                            let (text, color) = status_cell(info);
                            ui.label(match color {
                                Some(c) => RichText::new(text).color(c),
                                None => RichText::new(text).weak(),
                            });
                        }
                        let running = running_job(info.job);
                        if running {
                            if ui.button("Cancel").clicked() {
                                cancel = Some(info.job);
                            }
                        } else if ui.add_enabled(check.job_available(info.job), egui::Button::new(button_label(info.action))).clicked() {
                            start.push(info.job);
                        }
                        ui.end_row();
                    }
                });
                for (i, info) in check.tools.iter().enumerate() {
                    let failure = win.rows[i].snapshot().error.or_else(|| info.error.clone());
                    if let Some(e) = failure {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(RichText::new(format!("{}: {e}", info.name)).color(icons::RED)).wrap());
                    }
                }
                ui.add_space(8.0);
                ui.label(RichText::new("ffmpeg and ffprobe are downloaded together (except on macOS).").small().weak());
                if !configured.is_empty() {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(format!("{}  The ffmpeg folder set in Decoding is used first: {configured}", icons::TRIANGLE_ALERT)).color(icons::ORANGE)).wrap());
                    if ui.button("Use the downloaded tools instead").clicked() {
                        clear_path = true;
                    }
                }
                ui.add_space(8.0);
                let todo: Vec<usize> = (0..check.jobs.len()).filter(|&j| check.job_todo(j) && check.job_available(j) && !running_job(j)).collect();
                if ui.add_enabled(!todo.is_empty(), egui::Button::new("Download all that are missing or out of date")).clicked() {
                    start.extend(todo);
                }
            });
        self.show_tools = open;
        for job in start {
            self.start_tool_job(job);
        }
        if let (Some(job), Some(win)) = (cancel, &self.tools_window) {
            for r in win.running.iter().filter(|r| r.job == job) {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
        if clear_path {
            self.use_downloaded_tools(ctx);
        }
    }
}
