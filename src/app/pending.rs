//! Unsaved changes and a running export: the question asked before the work is closed or replaced.

use super::opening::{Classified, ProjectLoad};
use super::saved::{Saved, Settings};
use super::PitchApp;
use crate::export;
use crate::ffmpeg::AudioStream;
use crate::i18n::{tr, trf};
use crate::source::FileId;
use eframe::egui::{self, RichText};
use std::path::PathBuf;

/// What would replace the work.
pub(super) enum Replace {
    /// The user opens a track (only the second one holds work).
    Track { slot: usize, path: PathBuf, id: FileId, stream: AudioStream },
    /// A read project and its file.
    Project(Box<ProjectLoad>, PathBuf),
    /// Files that came in together, one of them for the second track.
    Files(Classified),
    Close,
    Swap,
}

/// The question on the screen, by what waits for its answer.
pub(super) enum Pending {
    /// Unsaved changes, before the work is replaced.
    Replace(Replace),
    /// Unsaved changes, before quitting.
    Quit,
    /// An export is running while the window is closed.
    QuitExport,
}

impl PitchApp {
    fn saved_settings(&self) -> Settings {
        Settings {
            stretch_mode: self.cfg.stretch_mode,
            frame_based: self.cfg.frame_based,
            frame_copy_fills: self.cfg.frame_copy_fills,
            input_fps: self.cfg.input_fps.clone(),
            output_fps: self.cfg.output_fps.clone(),
            original: self.tracks[0].as_ref().map(|t| (t.path.clone(), t.stream.audio_index)),
            video: self.video_external_path().map(|p| p.to_path_buf()),
        }
    }

    /// The work as it is now counts as saved; `with_settings`: it is in a project file.
    pub(super) fn set_baseline(&mut self, with_settings: bool) {
        let settings = with_settings.then(|| self.saved_settings());
        self.saved = Some(Saved { edit: self.edit_snapshot(), settings });
    }

    /// Whether there is unsaved work.
    pub(super) fn dirty(&self) -> bool {
        self.tracks[1].is_some() && self.saved.as_ref().is_some_and(|s| s.differs(&self.edit_snapshot(), &self.saved_settings()))
    }

    /// Whether another second track needs the question first (not again within an answered batch of files).
    pub(super) fn asks_for_second_track(&self) -> bool {
        !self.replace_ok && self.dirty()
    }

    /// Replaces the work, after asking when there are unsaved changes.
    pub(super) fn replace(&mut self, what: Replace) {
        let ask = match &what {
            Replace::Track { slot, .. } => *slot == 1 && self.asks_for_second_track(),
            Replace::Files(_) => self.asks_for_second_track(),
            Replace::Project(..) | Replace::Close | Replace::Swap => self.dirty(),
        };
        if ask {
            self.pending = Some(Pending::Replace(what));
            self.ctx.request_repaint();
        } else {
            self.do_replace(what);
        }
    }

    fn do_replace(&mut self, what: Replace) {
        match what {
            Replace::Track { slot, path, id, stream } => self.load_track(slot, path, id, stream),
            Replace::Project(load, list) => match self.apply_project(*load, &list) {
                Ok(warning) => {
                    self.info(trf!("Opened project {path}", path = list.display()));
                    if let Some(w) = warning {
                        self.error(w);
                    }
                }
                Err(e) => self.error(format!("{}: {e}", list.display())),
            },
            Replace::Files(files) => self.apply_classified(files),
            Replace::Close => self.close_all(),
            Replace::Swap => self.swap_tracks(),
        }
    }

    /// Cancels a running export and waits until it has cleaned up.
    pub(super) fn stop_export(&mut self) {
        if let Some(running) = self.exporting.take() {
            running.stop_and_wait();
        }
    }

    /// Holds back a close of the window that would lose work, and asks. For the root viewport only.
    pub(super) fn guard_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        // A screenshot run closes the window by itself.
        #[cfg(debug_assertions)]
        if self.debug.shot_path.is_some() {
            return;
        }
        let question = if self.exporting.is_some() {
            Pending::QuitExport
        } else if self.dirty() {
            Pending::Quit
        } else {
            return;
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
        self.pending = Some(question);
    }

    /// The user chose to stay: an installed update does not restart the program at a later quit.
    fn stay(&mut self) {
        crate::console::rearm();
        if self.relaunch.take().is_some() {
            self.info(tr("The update is installed: it starts the next time"));
        }
    }

    fn quit_now(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// The modal of the pending question.
    pub(super) fn pending_ui(&mut self, ctx: &egui::Context) {
        #[derive(PartialEq)]
        enum Answer {
            Save,
            Discard,
            Stop,
            Cancel,
        }
        let Some(pending) = &self.pending else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("pending")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            match pending {
                Pending::Replace(_) | Pending::Quit => {
                    ui.label(RichText::new(tr("Save the changes to the project?")).strong());
                    ui.label(tr("The project has unsaved changes."));
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Save")).clicked() {
                            answer = Some(Answer::Save);
                        }
                        if ui.button(tr("Don't save")).clicked() {
                            answer = Some(Answer::Discard);
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
                Pending::QuitExport => {
                    ui.label(RichText::new(tr("An export is running.")).strong());
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Stop the export and quit")).clicked() {
                            answer = Some(Answer::Stop);
                        }
                        if ui.button(tr("Keep exporting")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
            }
        });
        if answer.is_none() && modal.should_close() {
            answer = Some(Answer::Cancel);
        }
        let Some(answer) = answer else { return };
        ctx.request_repaint();
        if answer == Answer::Cancel {
            self.pending = None;
            self.stay();
            return;
        }
        let next = self.pending.take();
        // A save that is cancelled or fails keeps the changes and drops what was asked for.
        if answer == Answer::Save && !self.save_project() {
            self.stay();
            return;
        }
        match next {
            Some(Pending::Replace(what)) => {
                self.replace_ok = matches!(what, Replace::Track { .. } | Replace::Files(_));
                match what {
                    // The project was read before it was written just now: read it again.
                    Replace::Project(_, list)
                        if answer == Answer::Save && self.project_path.as_deref().is_some_and(|p| export::same_file(p, &list)) =>
                    {
                        self.open_project(&list)
                    }
                    what => self.do_replace(what),
                }
            }
            Some(Pending::Quit) => self.quit_now(ctx),
            Some(Pending::QuitExport) => {
                self.stop_export();
                if self.dirty() {
                    self.pending = Some(Pending::Quit);
                } else {
                    self.quit_now(ctx);
                }
            }
            None => {}
        }
    }
}
