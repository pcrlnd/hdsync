//! How gaps between segments are filled: the controls (shared by the popup of a gap and the "New gaps"
//! section of the cut menu) and the popup itself.

use super::PitchApp;
use crate::cut::{GapFill, GapMode};
use eframe::egui::{self, Key};

/// A length in ms (stored in seconds) as a drag value, in a grid row.
fn ms_row(ui: &mut egui::Ui, enabled: bool, caption: &str, seconds: &mut f64, max_ms: f64, hint: &str) -> bool {
    let mut ms = *seconds * 1000.0;
    ui.add_enabled(enabled, egui::Label::new(caption));
    let changed = ui
        .add_enabled(enabled, egui::DragValue::new(&mut ms).range(0.0..=max_ms).speed(0.5).max_decimals(1).suffix(" ms"))
        .on_hover_text(hint)
        .changed();
    ui.end_row();
    if changed {
        *seconds = ms / 1000.0;
    }
    changed
}

/// A light horizontal divider between the modes.
pub(super) fn light_separator(ui: &mut egui::Ui) {
    ui.scope(|ui| {
        let stroke = &mut ui.style_mut().visuals.widgets.noninteractive.bg_stroke;
        stroke.color = stroke.color.gamma_multiply(0.4);
        ui.add(egui::Separator::default().spacing(6.0));
    });
}

fn pick(ui: &mut egui::Ui, fill: &mut GapFill, active: bool, mode: GapMode, label: &str, tip: &str) -> bool {
    let clicked = ui.radio(active && fill.mode == mode, label).on_hover_text(tip).clicked();
    if clicked {
        fill.mode = mode;
    }
    clicked
}

/// The mode and all the settings, each mode's settings under its own radio button; the ones the chosen mode does not
/// use are greyed out. With `active` false no mode is chosen and everything is greyed out (the values still show).
/// True when something changed.
pub(super) fn gap_controls(ui: &mut egui::Ui, fill: &mut GapFill, active: bool) -> bool {
    let mut changed = false;
    let base = ui.scope_id();
    let chosen = fill.mode;
    let on = |m: GapMode| active && chosen == m;
    changed |= pick(ui, fill, active, GapMode::Repeat, "Repeat", "The right segment is extended to the left: it replays the audio before the gap");
    ui.indent(base.with("gap_repeat_indent"), |ui| {
        ui.add_enabled_ui(on(GapMode::Repeat), |ui| {
            ui.label("Replays the audio before the gap; 5 ms crossfade");
        });
    });
    light_separator(ui);
    changed |= pick(ui, fill, active, GapMode::Silence, "Silence", "The left segment fades out, silence, the right segment fades in");
    ui.indent(base.with("gap_silence_indent"), |ui| {
        egui::Grid::new(base.with("gap_silence_grid")).num_columns(2).show(ui, |ui| {
            changed |= ms_row(ui, on(GapMode::Silence), "Fade", &mut fill.fade, 500.0, "Fade-out of the left segment and fade-in of the right one (0: hard cut)");
        });
    });
    light_separator(ui);
    changed |= pick(ui, fill, active, GapMode::Original, "Fill from original", "The original track plays in the gap, crossfaded with the segments on both sides");
    ui.indent(base.with("gap_original_indent"), |ui| {
        egui::Grid::new(base.with("gap_original_grid")).num_columns(2).show(ui, |ui| {
            let orig = on(GapMode::Original);
            changed |= ms_row(ui, orig, "Crossfade", &mut fill.crossfade, 2000.0, "The fill is heard this long before and after the gap, crossfaded with the segments");
            ui.add_enabled(orig, egui::Label::new("Level"));
            changed |= ui.add_enabled(orig, egui::Slider::new(&mut fill.level_db, -24.0..=12.0).step_by(0.5).suffix(" dB")).changed();
            ui.end_row();
        });
    });
    changed
}

impl PitchApp {
    /// The settings popup of the gap at cut `j`: closes with its button, Esc or a click outside.
    pub(super) fn gap_popup_window(&mut self, ctx: &egui::Context) {
        let Some((j, pos)) = self.gap_popup else { return };
        if j >= self.edit.gaps.len() {
            self.gap_popup = None;
            return;
        }
        let mut open = true;
        let mut fill = self.edit.gaps[j];
        let mut changed = false;
        let join = self.edit.join(j);
        let caption = if join.kind == crate::cut::JoinKind::Gap {
            format!("Gap {}  ({:.3} ms)", j + 1, (join.s - join.e) * 1000.0)
        } else {
            format!("Cut {}  (no gap now)", j + 1)
        };
        let shown = egui::Window::new(super::windows::title(ctx, caption))
            .id(egui::Id::NULL.with(("gap_popup", j)))
            .collapsible(false)
            .title_frame(super::windows::title_frame(ctx))
            .resizable(false)
            .fixed_pos(pos)
            .open(&mut open)
            .show(ctx, |ui| {
                changed = gap_controls(ui, &mut fill, true);
            });
        if changed {
            // A drag of a slider or value is one step; clicks and typed values are steps of their own.
            let dragging = ctx.input(|i| i.pointer.any_down());
            if dragging {
                self.record_held(crate::history::Kind::Gap(j));
            } else {
                self.record_new(crate::history::Kind::Gap(j));
            }
            self.cfg.remember_gap(&fill);
        }
        self.edit.gaps[j] = fill;
        if ctx.input(|i| i.pointer.any_released()) {
            self.end_gesture();
        }
        let outside = shown.is_some_and(|r| {
            ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !r.response.rect.contains(p)))
        });
        if !open || outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.gap_popup = None;
        }
    }
}
