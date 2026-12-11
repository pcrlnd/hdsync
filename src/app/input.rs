//! Keyboard, mouse-zoom and drag-and-drop handling.

use super::canvas::{freq_span, freq_window};
use super::{PitchApp, SearchStep};
use crate::history::Kind as EditKind;
use crate::config::{Envelope, PlayMode, StepUnit};
use crate::playback::Which;
use eframe::egui::{self, Key};
use std::path::PathBuf;

impl PitchApp {
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.picker.is_some() || self.downmix_prompt_needed() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        let [s1, s10, s100, s1000] = self.move_steps();
        let len = self.timeline_len();
        for ev in events {
            let egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } = ev else { continue };
            let is = |k: Key| key == k || physical_key == Some(k);
            let shift = modifiers.shift;
            if modifiers.alt {
                if let Some(p) = physical_key {
                    if p != Key::OpenBracket && p != Key::CloseBracket {
                        let open = match key {
                            Key::OpenBracket | Key::OpenCurlyBracket => Some(true),
                            Key::CloseBracket | Key::CloseCurlyBracket => Some(false),
                            _ => None,
                        };
                        if let Some(open) = open {
                            self.bracket_keys.retain(|(k, _)| *k != p);
                            self.bracket_keys.push((p, open));
                        }
                    }
                }
            }
            let altgr_bracket: Option<bool> = if shift && modifiers.alt {
                physical_key.and_then(|p| self.bracket_keys.iter().find(|(k, _)| *k == p).map(|&(_, open)| open))
            } else {
                None
            };
            let ctrl = modifiers.ctrl || modifiers.command;
            let digit = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9]
                .iter()
                .position(|k| is(*k));
            // Logical keys only: on a QWERTZ keyboard the physical Z key types Y.
            if ctrl && key == Key::Z && !shift {
                self.undo();
            } else if ctrl && (key == Key::Y || (key == Key::Z && shift)) {
                self.redo();
            } else if ctrl && is(Key::O) {
                self.open_dialog(if shift { 1 } else { 0 });
            } else if is(Key::ArrowLeft) {
                if shift { self.begin_move(); self.offset += s1 } else { self.pos += s1 }
            } else if is(Key::ArrowRight) {
                if shift { self.begin_move(); self.offset -= s1 } else { self.pos -= s1 }
            } else if is(Key::ArrowUp) {
                if shift { self.begin_move(); self.offset -= s10 } else { self.pos -= s10 }
            } else if is(Key::ArrowDown) {
                if shift { self.begin_move(); self.offset += s10 } else { self.pos += s10 }
            } else if is(Key::PageUp) {
                if shift { self.begin_move(); self.offset -= s100 } else { self.pos -= s100 }
            } else if is(Key::PageDown) {
                if shift { self.begin_move(); self.offset += s100 } else { self.pos += s100 }
            } else if is(Key::OpenBracket) || key == Key::OpenCurlyBracket || altgr_bracket == Some(true) {
                if shift { self.begin_move(); self.offset -= s1000 } else { self.pos -= s1000 }
            } else if is(Key::CloseBracket) || key == Key::CloseCurlyBracket || altgr_bracket == Some(false) {
                if shift { self.begin_move(); self.offset += s1000 } else { self.pos += s1000 }
            } else if is(Key::Home) {
                self.pos = 0.0;
            } else if is(Key::End) {
                self.pos = len.unwrap_or(self.pos);
            } else if is(Key::Num0) {
                if shift { self.select_segment(self.shift_target()); self.record_new(EditKind::Reset(self.active)); self.offset = 0.0 } else { self.pos = len.unwrap_or(self.pos) }
            } else if let Some(d) = digit {
                if let Some(len) = len {
                    self.pos = len * 0.1 * (d + 1) as f64;
                }
            } else if is(Key::Plus) || is(Key::Equals) {
                if ctrl { self.brighter() } else { self.key_zoom(ctx, 1) }
            } else if is(Key::Minus) {
                if ctrl { self.darker() } else { self.key_zoom(ctx, -1) }
            } else if is(Key::R) && !ctrl {
                self.cfg.stretch_mode = self.cfg.stretch_mode.next();
            } else if is(Key::S) {
                self.start_search(if ctrl { SearchStep::Sample } else if shift { SearchStep::Millisecond } else { SearchStep::View });
            } else if is(Key::C) && !ctrl {
                if shift { self.select_segment(self.shift_target()); self.align_with_previous() } else { self.toggle_cut_mode() }
            } else if is(Key::Backspace) {
                self.jump_to_cut();
            } else if is(Key::Delete) {
                self.delete_cut();
            } else if is(Key::P) && !ctrl {
                if shift { self.play(Which::Original) } else { self.play_mode(PlayMode::Second) }
            } else if is(Key::O) && !ctrl && !shift {
                self.play_mode(PlayMode::Both);
            } else if is(Key::L) && !ctrl && !shift {
                self.play_mode(PlayMode::Split);
            } else if is(Key::Escape) {
                if let Some(d) = &mut self.pane_drag {
                    // Escape cancels a pane drag and nothing else.
                    d.cancelled = true;
                } else {
                    self.cut_mode = false;
                    self.stop_play();
                }
            } else if is(Key::Space) {
                if self.play_position().is_some() || self.play_rx.is_some() {
                    self.stop_play();
                }
            } else if is(Key::E) && ctrl {
                if shift { self.export_project_dialog() } else { self.export_dialog() }
            } else if is(Key::E) && !ctrl {
                // RMS -> Peak -> hidden -> RMS; a level meter that is the only visible pane is never hidden.
                let cfg = &mut self.cfg;
                if !cfg.show_level_meter {
                    cfg.show_level_meter = true;
                    cfg.envelope = Envelope::Rms;
                } else if cfg.envelope == Envelope::Peak && (cfg.show_spectrogram || cfg.show_waveform) {
                    cfg.show_level_meter = false;
                } else {
                    cfg.envelope = cfg.envelope.next();
                }
            } else if is(Key::F1) {
                self.show_shortcuts = !self.show_shortcuts;
            }
        }
        self.clamp_pos();
    }

    /// Shift + a movement key: selects the segment to move and starts or continues its undo step.
    fn begin_move(&mut self) {
        self.select_segment(self.shift_target());
        self.record(EditKind::Move(self.active));
    }

    /// Steps of the four movement key pairs, in seconds.
    pub(super) fn move_steps(&self) -> [f64; 4] {
        let unit = match self.cfg.step_unit {
            StepUnit::Columns => self.step(),
            StepUnit::Ms => 0.001,
        };
        self.cfg.move_steps.map(|s| s * unit)
    }

    /// A step as text, in its unit: "1 column", "250 ms", "5 s".
    pub(super) fn step_text(&self, i: usize) -> String {
        let v = self.cfg.move_steps[i];
        let num = |v: f64| {
            let s = format!("{v:.3}");
            s.trim_end_matches('0').trim_end_matches('.').to_owned()
        };
        match self.cfg.step_unit {
            StepUnit::Columns if v == 1.0 => "1 column".to_owned(),
            StepUnit::Columns => format!("{} columns", num(v)),
            StepUnit::Ms if v >= 1000.0 => format!("{} s", num(v / 1000.0)),
            StepUnit::Ms => format!("{} ms", num(v)),
        }
    }

    /// Switches the step unit, converting the steps so they move by the same time at the current zoom.
    pub(super) fn set_step_unit(&mut self, unit: StepUnit) {
        if unit == self.cfg.step_unit {
            return;
        }
        let col_ms = self.step() * 1000.0;
        let round = |v: f64| if v >= 10.0 { v.round() } else { (v * 1000.0).round() / 1000.0 };
        self.cfg.move_steps = self.cfg.move_steps.map(|s| match unit {
            StepUnit::Ms => round(s * col_ms).max(0.001),
            StepUnit::Columns => round(s / col_ms).max(0.001),
        });
        self.cfg.step_unit = unit;
    }

    pub(super) fn brighter(&mut self) {
        self.cfg.brightness = (self.cfg.brightness * 1.5).min(4000.0);
    }

    pub(super) fn darker(&mut self) {
        self.cfg.brightness = (self.cfg.brightness / 1.5).max(1.0);
    }

    /// Vertical zoom by `by` steps, keeping the centre of the visible window fixed.
    pub(super) fn freq_zoom(&mut self, by: i32) {
        let (lo, hi) = freq_window(self.cfg.freq_zoom, self.cfg.freq_scroll);
        let centre = (lo + hi) / 2.0;
        self.cfg.freq_zoom = (self.cfg.freq_zoom + by).clamp(0, 10);
        let span = freq_span(self.cfg.freq_zoom);
        self.cfg.freq_scroll = if span < 1.0 {
            ((centre - span / 2.0).clamp(0.0, 1.0 - span) / (1.0 - span)).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    fn key_zoom(&mut self, ctx: &egui::Context, by: i32) {
        let ppp = ctx.pixels_per_point();
        let hit = self.last_area.and_then(|(area, cols)| {
            let p = ctx.input(|i| i.pointer.latest_pos())?;
            area.contains(p).then_some((((p.x - area.left()) * ppp) as f64, cols))
        });
        match hit {
            Some((col, cols)) => self.zoom_at(by, Some(col), cols),
            None => self.zoom(by),
        }
    }

    pub(super) fn zoom(&mut self, by: i32) {
        self.cfg.zoom = (self.cfg.zoom + by).clamp(-8, 8);
    }

    /// Zoom so that the time under column `anchor_col` stays under it
    /// (same mapping as `View::column_time`). No anchor means the centre.
    pub(super) fn zoom_at(&mut self, by: i32, anchor_col: Option<f64>, cols: usize) {
        let old = self.cfg.zoom;
        let old_step = self.step();
        self.zoom(by);
        if let Some(col) = anchor_col {
            if self.cfg.zoom != old {
                let half = (cols / 2) as f64;
                let t = self.pos + (col - half) * old_step;
                self.pos = t - (col - half) * self.step();
                self.clamp_pos();
            }
        }
    }

    pub(super) fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.open_dropped(dropped);
    }

    /// Opens files that were dropped on the window (or handed over by the OS): a project, or up to two tracks.
    pub(super) fn open_dropped(&mut self, dropped: Vec<PathBuf>) {
        if dropped.is_empty() {
            return;
        }
        if let Some(list) = dropped.iter().find(|p| crate::project::is_project(p)) {
            self.open_project(list);
            return;
        }
        let mut slots = if dropped.len() >= 2 {
            vec![0, 1]
        } else if self.tracks[0].is_none() {
            vec![0]
        } else {
            vec![1]
        };
        for path in dropped.into_iter().take(2) {
            let slot = slots.remove(0);
            self.open_path(slot, path);
            if self.picker.is_some() {
                break;
            }
        }
    }
}
