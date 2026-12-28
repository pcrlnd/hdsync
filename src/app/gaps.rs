//! How gaps between segments are filled: the controls (shared by the popup of a gap and the "New gaps"
//! section of the cut menu) and the popup itself.

use super::PitchApp;
use crate::cut::{GapFill, GapMode, OriginalFx, MAX_REPEATS};
use crate::drc;
use crate::i18n::{tr, trf};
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

/// The limit of repeats for a gap with the settings of a [`GapFill`] (it depends on the crossfade).
pub(super) type RepeatLimit<'a> = &'a dyn Fn(&GapFill) -> u32;

/// After the repeat crossfade was edited: the stored repeats shrink to what the new crossfade allows at once (lowering
/// the crossfade later does not bring them back). Nothing else changes them but the repeats row itself.
fn crossfade_edited(fill: &mut GapFill, limit: RepeatLimit) {
    fill.repeats = fill.repeats.min(limit(fill).clamp(1, MAX_REPEATS)).max(1);
}

/// The "Repeats" row: the number really used (the stored one limited by the gap) as an integer drag value.
/// With `limit` (a gap) the range ends at its limit, without it (the defaults for new gaps) at the most there is.
fn repeats_row(ui: &mut egui::Ui, enabled: bool, fill: &mut GapFill, limit: Option<RepeatLimit>) -> bool {
    let max = limit.map_or(MAX_REPEATS, |f| f(fill)).clamp(1, MAX_REPEATS);
    let mut n = fill.repeats.clamp(1, max);
    let hint = match limit {
        Some(_) => trf!(
            "How many times the copied audio plays in the gap, crossfaded each time. The copied part gets shorter accordingly. \
             Limited so that the crossfades don't overlap (now at most {max})",
            max
        ),
        None => tr("How many times the copied audio plays in a new gap, crossfaded each time. The copied part gets shorter accordingly. \
                 There is no gap yet: the number is limited when it is used, so that the crossfades don't overlap (at most 100)")
            .to_owned(),
    };
    ui.add_enabled(enabled, egui::Label::new(tr("Repeats")));
    let changed = ui.add_enabled(enabled, egui::DragValue::new(&mut n).range(1..=max).speed(0.1)).on_hover_text(hint).changed();
    ui.end_row();
    if changed {
        fill.repeats = n;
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
/// `limit` gives the most repeats a gap allows for given settings (`None`: the defaults for new gaps, which have no
/// gap yet). True when something changed.
pub(super) fn gap_controls(ui: &mut egui::Ui, fill: &mut GapFill, active: bool, limit: Option<RepeatLimit>) -> bool {
    let mut changed = false;
    let base = ui.scope_id();
    let chosen = fill.mode;
    let on = |m: GapMode| active && chosen == m;
    changed |= pick(ui, fill, active, GapMode::Repeat, tr("Repeat"), tr("The audio before the gap is copied into it, crossfaded with the segments on both sides"));
    ui.indent(base.with("gap_repeat_indent"), |ui| {
        egui::Grid::new(base.with("gap_repeat_grid")).num_columns(2).show(ui, |ui| {
            let crossfade = ms_row(
                ui,
                on(GapMode::Repeat),
                tr("Crossfade"),
                &mut fill.repeat_crossfade,
                2000.0,
                tr("The copy is heard this long before and after the gap, crossfaded with the segments; it is also the crossfade between the copies \
                 when the audio repeats more than once (0: hard cuts)"),
            );
            if let (true, Some(limit)) = (crossfade, limit) {
                crossfade_edited(fill, limit);
            }
            changed |= crossfade;
            changed |= repeats_row(ui, on(GapMode::Repeat), fill, limit);
        });
    });
    light_separator(ui);
    changed |= pick(ui, fill, active, GapMode::Silence, tr("Silence"), tr("The left segment fades out, silence, the right segment fades in"));
    ui.indent(base.with("gap_silence_indent"), |ui| {
        egui::Grid::new(base.with("gap_silence_grid")).num_columns(2).show(ui, |ui| {
            changed |= ms_row(ui, on(GapMode::Silence), tr("Fade"), &mut fill.fade, 500.0, tr("Fade-out of the left segment and fade-in of the right one (0: hard cut)"));
        });
    });
    light_separator(ui);
    changed |= pick(ui, fill, active, GapMode::Original, tr("Fill from original"), tr("The original track plays in the gap, crossfaded with the segments on both sides"));
    ui.indent(base.with("gap_original_indent"), |ui| {
        egui::Grid::new(base.with("gap_original_grid")).num_columns(2).show(ui, |ui| {
            let orig = on(GapMode::Original);
            changed |= ms_row(ui, orig, tr("Crossfade"), &mut fill.crossfade, 2000.0, tr("The fill is heard this long before and after the gap, crossfaded with the segments"));
        });
    });
    changed
}

/// One labelled drag value of the original's gain and compressor, in a grid row.
fn fx_row(ui: &mut egui::Ui, caption: &str, value: &mut f64, range: (f64, f64), speed: f64, decimals: usize, suffix: &str, hint: &str) -> bool {
    ui.label(caption);
    let changed = ui
        .add(egui::DragValue::new(value).range(range.0..=range.1).speed(speed).max_decimals(decimals).suffix(suffix))
        .on_hover_text(hint)
        .changed();
    ui.end_row();
    changed
}

/// The gain and compressor (DRC) of the original track, heard whenever the original plays and used for every gap
/// filled from it (the controls of the Original popup in the bottom bar). The compressor's settings are greyed out while it is off.
/// True when something changed.
pub(super) fn original_fx_controls(ui: &mut egui::Ui, fx: &mut OriginalFx) -> bool {
    let mut changed = false;
    let base = ui.scope_id();
    let all = tr("Heard whenever the original plays, and used for the gaps filled from it, in playback and in the export (the export only has the fills)");
    egui::Grid::new(base.with("original_fx_gain_grid")).num_columns(2).show(ui, |ui| {
        changed |= fx_row(
            ui,
            tr("Gain"),
            &mut fx.gain_db,
            drc::GAIN_DB,
            0.1,
            1,
            " dB",
            &trf!("Gain of the original, after the compressor (it does not change how hard it compresses). {all}", all),
        );
    });
    changed |= ui
        .checkbox(&mut fx.drc, tr("Compress (DRC)"))
        .on_hover_text(trf!(
            "Dynamic range compressor on the original. It listens to the original's mono mixdown. {all}. \
             Playback starts the compressor up to the pre-roll (10 x (attack + release), 1 to 30 s) before the play \
             position, so it sounds the same wherever it starts (the export runs it from the start of the file). The panes show the \
             compressed original once the compressor's gain curve has been computed (the gain alone until then)",
            all
        ))
        .changed();
    ui.add_enabled_ui(fx.drc, |ui| {
        egui::Grid::new(base.with("original_fx_drc_grid")).num_columns(2).show(ui, |ui| {
            changed |= fx_row(ui, tr("Threshold"), &mut fx.threshold_db, drc::THRESHOLD_DB, 0.2, 1, " dB", tr("Level above which the compressor reduces the gain"));
            changed |= fx_row(ui, tr("Ratio"), &mut fx.ratio, drc::RATIO, 0.05, 2, ":1", tr("How much the level above the threshold is reduced: 3:1 lets 3 dB over the threshold become 1 dB"));
            changed |= fx_row(ui, tr("Knee"), &mut fx.knee_db, drc::KNEE_DB, 0.1, 1, " dB", tr("Width of the soft knee around the threshold (0: hard knee)"));
            changed |= fx_row(ui, tr("Attack"), &mut fx.attack_ms, drc::ATTACK_MS, 0.2, 1, " ms", tr("How fast the gain goes down when the level rises"));
            changed |= fx_row(ui, tr("Release"), &mut fx.release_ms, drc::RELEASE_MS, 2.0, 0, " ms", tr("How fast the gain comes back up when the level falls"));
        });
    });
    if changed {
        *fx = fx.clamped();
    }
    changed
}

impl PitchApp {
    /// The gain and compressor of the original's fills as the contents of a popup, writing to
    /// `self.edit.original_fx` the way a gap's settings are written (one undo step per drag or click).
    pub(super) fn original_fx_ui(&mut self, ui: &mut egui::Ui) {
        let mut fx = self.edit.original_fx;
        let changed = original_fx_controls(ui, &mut fx);
        if changed {
            let dragging = ui.ctx().input(|i| i.pointer.any_down());
            if dragging {
                self.record_held(crate::history::Kind::OriginalFx);
            } else {
                self.record_new(crate::history::Kind::OriginalFx);
            }
            self.edit.original_fx = fx;
        }
        if ui.ctx().input(|i| i.pointer.any_released()) {
            self.end_gesture();
        }
    }

    /// The settings popup of the gap at cut `j`: closes with its button, Esc or a click outside.
    pub(super) fn gap_popup_window(&mut self, ctx: &egui::Context) {
        #[cfg(debug_assertions)]
        if self.debug.open_gap && self.gap_popup.is_none() && !self.edit.gaps.is_empty() {
            self.debug.open_gap = false;
            self.gap_popup = Some((0, egui::Pos2::new(120.0, 140.0)));
        }
        let Some((j, pos)) = self.gap_popup else { return };
        if j >= self.edit.gaps.len() {
            self.gap_popup = None;
            return;
        }
        let mut open = true;
        let mut fill = self.edit.gaps[j];
        let mut changed = false;
        let join = self.edit.join(j);
        let edit = &self.edit;
        let limit = |f: &GapFill| edit.max_repeats(j, f);
        let caption = if join.kind == crate::cut::JoinKind::Gap {
            trf!("Gap {n}  ({ms} ms)", n = j + 1, ms = format!("{:.3}", (join.s - join.e) * 1000.0))
        } else {
            trf!("Cut {n}  (no gap now)", n = j + 1)
        };
        let shown = super::windows::window_new(ctx, caption, true)
            .id(egui::Id::NULL.with(("gap_popup", j)))
            .collapsible(false)
            .title_frame(super::windows::title_frame(ctx))
            .resizable(false)
            .fixed_pos(pos)
            .open(&mut open)
            .show(ctx, |ui| {
                changed = gap_controls(ui, &mut fill, true, Some(&limit));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::Edit;

    /// A 110 ms gap between two long segments.
    fn edit(fill: GapFill) -> Edit {
        Edit { cuts: vec![5.0], resume: vec![5.0], head: None, tail: None, offsets: vec![0.0, -0.110], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 }
    }

    #[test]
    fn raising_the_crossfade_reduces_the_stored_repeats_and_lowering_does_not_bring_them_back() {
        let mut fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.010, repeats: 12, ..GapFill::default() };
        let e = edit(fill);
        let limit = |f: &GapFill| e.max_repeats(0, f);
        // Opening the popup changes nothing: the rule only runs when the crossfade was edited.
        assert_eq!((limit(&fill), fill.repeats), (12, 12));
        // Raise the crossfade to 20 ms: (20 + 110 + 20) / 20 - 1 = 6.5, so 6.
        fill.repeat_crossfade = 0.020;
        crossfade_edited(&mut fill, &limit);
        assert_eq!(fill.repeats, 6);
        // Lowering it again keeps 6.
        fill.repeat_crossfade = 0.010;
        crossfade_edited(&mut fill, &limit);
        assert_eq!((fill.repeats, limit(&fill)), (6, 12));
        // A crossfade that allows more than stored changes nothing; at least 1 remains.
        fill.repeat_crossfade = 2.0;
        crossfade_edited(&mut fill, &limit);
        assert_eq!(fill.repeats, 1);
        // A limit of 0 (never given) still leaves 1.
        fill.repeats = 5;
        crossfade_edited(&mut fill, &|_| 0);
        assert_eq!(fill.repeats, 1);
    }
}
