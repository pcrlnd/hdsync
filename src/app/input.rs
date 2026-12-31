//! Keyboard, mouse-zoom and drag-and-drop handling.

use super::canvas::{freq_span, freq_window};
use super::{Pick, PitchApp, SearchStep};
use crate::history::Kind as EditKind;
use crate::config::{Envelope, PlayMode, StepUnit};
use crate::i18n::{tr, trf};
use crate::playback::Which;
use eframe::egui::{self, Key};
use std::path::PathBuf;

/// Whether a Cut event with these modifiers is Shift+Delete (and not Ctrl+X or Ctrl+Shift+Delete).
fn is_shift_cut(m: egui::Modifiers) -> bool {
    m.shift && !m.ctrl && !m.command && !m.mac_cmd
}

/// Whether the editing keys, Esc included, act: not while a menu or dropdown is open (it takes Esc itself).
/// Asked before the frame draws, so a menu that this frame's Esc closes still counts as open.
fn editing_keys_act(ctx: &egui::Context) -> bool {
    !egui::Popup::is_any_open(ctx)
}

impl PitchApp {
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        // A question on the screen waits for its answer.
        if ctx.egui_wants_keyboard_input() || self.pending.is_some() || self.picker.is_some() || self.downmix_prompt_needed() {
            return;
        }
        let editing = editing_keys_act(ctx);
        let events = ctx.input(|i| i.events.clone());
        let [s1, s10, s100, s1000] = self.move_steps();
        let len = self.timeline_len();
        for ev in events {
            // On Windows egui-winit turns Shift+Delete into a Cut event and sends no key event for it.
            if matches!(ev, egui::Event::Cut) {
                if editing && cfg!(target_os = "windows") && is_shift_cut(ctx.input(|i| i.modifiers)) {
                    self.delete_segment(true, true);
                }
                continue;
            }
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
                if editing { self.undo() }
            } else if ctrl && (key == Key::Y || (key == Key::Z && shift)) {
                if editing { self.redo() }
            } else if ctrl && is(Key::O) {
                self.open_dialog(if shift { 1 } else { 0 });
            } else if is(Key::ArrowLeft) {
                if shift { if editing { self.begin_move(); self.shift_offset(s1) } } else { self.pos += s1 }
            } else if is(Key::ArrowRight) {
                if shift { if editing { self.begin_move(); self.shift_offset(-s1) } } else { self.pos -= s1 }
            } else if is(Key::ArrowUp) {
                if shift { if editing { self.begin_move(); self.shift_offset(-s10) } } else { self.pos -= s10 }
            } else if is(Key::ArrowDown) {
                if shift { if editing { self.begin_move(); self.shift_offset(s10) } } else { self.pos += s10 }
            } else if is(Key::PageUp) {
                if shift { if editing { self.begin_move(); self.shift_offset(-s100) } } else { self.pos -= s100 }
            } else if is(Key::PageDown) {
                if shift { if editing { self.begin_move(); self.shift_offset(s100) } } else { self.pos += s100 }
            } else if is(Key::OpenBracket) || key == Key::OpenCurlyBracket || altgr_bracket == Some(true) {
                if shift { if editing { self.begin_move(); self.shift_offset(-s1000) } } else { self.pos -= s1000 }
            } else if is(Key::CloseBracket) || key == Key::CloseCurlyBracket || altgr_bracket == Some(false) {
                if shift { if editing { self.begin_move(); self.shift_offset(s1000) } } else { self.pos += s1000 }
            } else if is(Key::Home) {
                self.pos = 0.0;
            } else if is(Key::End) {
                self.pos = len.unwrap_or(self.pos);
            } else if is(Key::Num0) {
                if !shift { self.pos = 0.0 } else if editing { self.select_segment(self.shift_target()); self.record_new(EditKind::Reset(self.active)); self.reset_offset() }
            } else if let Some(d) = digit {
                if let Some(len) = len {
                    self.pos = len * 0.1 * (d + 1) as f64;
                }
            } else if is(Key::Plus) || is(Key::Equals) {
                if ctrl { self.brighter() } else { self.key_zoom(ctx, 1) }
            } else if is(Key::Minus) {
                if ctrl { self.darker() } else { self.key_zoom(ctx, -1) }
            } else if is(Key::R) && !ctrl {
                if editing { self.cfg.stretch_mode = self.cfg.stretch_mode.next() }
            } else if is(Key::S) {
                if editing { self.press_pick(Pick::Search(if ctrl { SearchStep::Sample } else if shift { SearchStep::Millisecond } else { SearchStep::View })) }
            } else if is(Key::T) && !ctrl && !shift && !modifiers.alt {
                if editing { self.press_pick(Pick::MatchPitch) }
            } else if is(Key::C) && !ctrl {
                if !editing {
                } else if shift {
                    self.select_segment(self.shift_target());
                    self.align_with_previous()
                } else {
                    self.press_pick(Pick::Cut)
                }
            } else if is(Key::Backspace) {
                self.jump_to_cut();
            } else if is(Key::Delete) {
                if !editing {
                } else if ctrl {
                    self.delete_cut();
                } else {
                    self.delete_segment(shift, true);
                }
            } else if is(Key::P) && !ctrl {
                if shift { self.play(Which::Original) } else { self.play_mode(PlayMode::Second) }
            } else if is(Key::O) && !ctrl && !shift {
                self.play_mode(PlayMode::Both);
            } else if is(Key::L) && !ctrl && !shift {
                self.play_mode(PlayMode::Split);
            } else if is(Key::Escape) {
                if !editing {
                } else if let Some(d) = &mut self.pane_drag {
                    // Escape cancels a pane drag and nothing else.
                    d.cancelled = true;
                } else {
                    self.pick = None;
                    self.stop_play();
                }
            } else if is(Key::Space) {
                self.space_key(ctx, ctrl || modifiers.alt);
            } else if is(Key::E) && ctrl {
                if shift { self.export_project_dialog(); } else { self.export_dialog() }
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
            } else if is(Key::H) && !ctrl && !shift && !modifiers.alt {
                self.toggle_shown(0);
            } else if is(Key::V) && !ctrl && !shift && !modifiers.alt {
                self.set_video_preview(!self.cfg.video_preview);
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
            StepUnit::Columns if v == 1.0 => tr("1 column").to_owned(),
            StepUnit::Columns => trf!("{count} columns", count = num(v)),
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

    /// Vertical zoom by `by` steps keeping the frequency at `anchor_frac` of the visible window fixed
    /// (0 = its low-frequency edge, 1 = the high one).
    pub(super) fn freq_zoom_at(&mut self, by: i32, anchor_frac: f64) {
        let (z, s) = super::canvas::freq_zoom_anchored(self.cfg.freq_zoom, self.cfg.freq_scroll, by, anchor_frac);
        self.cfg.freq_zoom = z;
        self.cfg.freq_scroll = s;
    }

    fn key_zoom(&mut self, ctx: &egui::Context, by: i32) {
        let ppp = ctx.pixels_per_point();
        // The pointer of the video window is not over the main picture.
        let hit = self.last_area.filter(|_| !self.vid.keys_from_video).and_then(|(area, cols)| {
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
        self.open_files(dropped, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame with a menu button, opened on request, asked the way `handle_keys` asks: before the draw. Returns
    /// whether the editing keys act and whether Esc was left for the menu.
    fn frame(ctx: &egui::Context, events: Vec<egui::Event>, open: bool) -> (bool, bool) {
        let raw = egui::RawInput { events, ..Default::default() };
        let mut seen = (false, false);
        let mut out = ctx.run_ui(raw, |ui| {
            seen = (editing_keys_act(ui.ctx()), ui.input(|i| i.key_pressed(Key::Escape)));
            let button = ui.button("x");
            let id = egui::Popup::default_response_id(&button);
            if open {
                egui::Popup::open_id(ui.ctx(), id);
            }
            egui::Popup::menu(&button).show(|ui| ui.label("entry"));
        });
        out.textures_delta.clear();
        seen
    }

    #[test]
    fn esc_that_closes_a_menu_is_not_an_editing_key() {
        let ctx = egui::Context::default();
        assert!(frame(&ctx, vec![], false).0);
        frame(&ctx, vec![], true);
        assert!(!frame(&ctx, vec![], false).0);
        let esc = egui::Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        assert_eq!(frame(&ctx, vec![esc], false), (false, true));
        assert!(frame(&ctx, vec![], false).0);
    }

    #[test]
    fn only_shift_delete_counts_as_a_cut_event() {
        let m = egui::Modifiers::default();
        assert!(is_shift_cut(egui::Modifiers { shift: true, ..m }));
        // Ctrl+X: a Cut event too, and it must do nothing.
        assert!(!is_shift_cut(egui::Modifiers { ctrl: true, command: true, ..m }));
        assert!(!is_shift_cut(egui::Modifiers { shift: true, ctrl: true, command: true, ..m }));
        assert!(!is_shift_cut(egui::Modifiers { shift: true, mac_cmd: true, command: true, ..m }));
        assert!(!is_shift_cut(m));
    }

    #[test]
    fn delete_target_is_the_segment_there_and_nothing_in_a_gap() {
        use crate::cut::{Edit, GapFill};
        let seg = |e: &mut Edit, t: f64| e.split(t, 0.01, GapFill::default()).unwrap();
        let mut e = Edit::new(0.0);
        assert_eq!(PitchApp::delete_target(&e, 0.5), Err("The only segment cannot be deleted."));
        seg(&mut e, 1.0);
        seg(&mut e, 2.0);
        assert_eq!(PitchApp::delete_target(&e, 0.5), Ok(0));
        assert_eq!(PitchApp::delete_target(&e, 1.5), Ok(1));
        assert_eq!(PitchApp::delete_target(&e, 2.5), Ok(2));
        // A gap before the last segment: nothing to delete there, the segments next to it are fine.
        e.offsets[2] = -0.5;
        assert_eq!(PitchApp::delete_target(&e, 2.2), Err("No segment here to delete."));
        assert_eq!(PitchApp::delete_target(&e, 1.9), Ok(1));
        assert_eq!(PitchApp::delete_target(&e, 2.6), Ok(2));
        // An overlap: the segment shift_target() gives (the one after).
        e.offsets[2] = 0.3;
        assert_eq!(PitchApp::delete_target(&e, 1.85), Ok(e.active_at(1.85)));
        assert_eq!(e.active_at(1.85), 2);
        // After deleting the first / last segment: silence outside the head / tail.
        let mut e = Edit::new(0.0);
        seg(&mut e, 1.0);
        seg(&mut e, 2.0);
        e.delete_segment(0, false, 5.0).unwrap();
        assert_eq!(PitchApp::delete_target(&e, 0.5), Err("No segment here to delete."));
        assert_eq!(PitchApp::delete_target(&e, 1.5), Ok(0));
        e.delete_segment(1, false, 5.0).unwrap();
        assert_eq!(PitchApp::delete_target(&e, 2.5), Err("The only segment cannot be deleted."));
        let mut e = Edit::new(0.0);
        seg(&mut e, 1.0);
        seg(&mut e, 2.0);
        e.delete_segment(2, false, 5.0).unwrap();
        assert_eq!(PitchApp::delete_target(&e, 2.5), Err("No segment here to delete."));
        assert_eq!(PitchApp::delete_target(&e, 1.5), Ok(1));
    }
}
