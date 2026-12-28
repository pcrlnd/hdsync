//! The spectrogram canvas (ruler, axes, level meter, overview bar, labels, controls) and its helpers.

use super::{Pick, PitchApp, RenderKey};
use super::menus::rich;
use crate::config::{Config, NoteMarks, PlayMode, StepUnit};
use crate::playback::Which;
use crate::icons;
use crate::i18n::{tr, trf};
use crate::render::{self, Request, View};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, TextureOptions, Vec2};
use std::time::{Duration, Instant};

/// What each output frame is made of for `edit` (drawn when zoomed in on frame-based editing).
pub(super) struct FramePlan {
    edit: crate::cut::Edit,
    grid: crate::frames::FrameGrid,
    /// Length of the second track the plan was made for.
    len: f64,
    /// The original's frames the fills were copied from, if they were.
    fills: Option<crate::frames::FillSource>,
    pub(super) actions: Vec<crate::frames::FrameAction>,
}

pub(super) fn format_time(t: f64, millis: bool) -> String {
    let sign = if t < 0.0 { "-" } else { "" };
    let t = t.abs();
    let total_ms = (t * 1000.0).round() as u64;
    let (h, m, s, ms) = (total_ms / 3_600_000, total_ms / 60_000 % 60, total_ms / 1000 % 60, total_ms % 1000);
    if millis {
        format!("{sign}{h}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{sign}{h}:{m:02}:{s:02}")
    }
}

fn format_freq(f: f64) -> String {
    if f >= 1000.0 {
        let k = f / 1000.0;
        if (k - k.round()).abs() < 1e-6 { format!("{}k", k.round()) } else { format!("{}k", trim_num(k)) }
    } else {
        format!("{f:.0}")
    }
}

/// Visible fraction of the frequency axis at a vertical zoom step.
pub(super) fn freq_span(zoom: i32) -> f64 {
    2f64.powf(-(zoom.clamp(0, 10) as f64) / 2.0)
}

/// Visible window [u_lo, u_hi] of the frequency axis.
pub(super) fn freq_window(zoom: i32, scroll: f64) -> (f64, f64) {
    let span = freq_span(zoom);
    let lo = scroll.clamp(0.0, 1.0) * (1.0 - span);
    (lo, lo + span)
}

/// Width of the frequency scrollbar and of the square zoom buttons below it, in px.
const FREQ_SB_W: f32 = 16.0;

/// The scrollbar thumb inside `track`; with low frequencies at the bottom the window at the low end is at the bottom.
fn freq_thumb(track: Rect, zoom: i32, scroll: f64, low_at_top: bool) -> Rect {
    let h = ((track.height() as f64 * freq_span(zoom)) as f32).max(12.0).min(track.height());
    let travel = track.height() - h;
    let f = scroll.clamp(0.0, 1.0) as f32;
    let off = if low_at_top { f * travel } else { (1.0 - f) * travel };
    Rect::from_min_size(Pos2::new(track.left(), track.top() + off), Vec2::new(track.width(), h))
}

fn freq_scroll_from_offset(off: f32, travel: f32, low_at_top: bool) -> f64 {
    let t = (off / travel).clamp(0.0, 1.0) as f64;
    if low_at_top { t } else { 1.0 - t }
}

/// Fraction of the visible window one wheel notch scrolls the frequency axis.
const FREQ_WHEEL_STEP: f64 = 0.2;

/// New `freq_scroll` after `notches` wheel notches (positive = wheel up) at `zoom`: the window moves by
/// 20% of its own span per notch, towards higher frequencies for wheel up (towards lower ones with
/// `low_at_top`), clamped to the axis. Zoom 0 shows everything and does not scroll.
pub(super) fn freq_scroll_by_notches(zoom: i32, scroll: f64, notches: f64, low_at_top: bool) -> f64 {
    let span = freq_span(zoom);
    if span >= 1.0 {
        return scroll;
    }
    let dir = if low_at_top { -1.0 } else { 1.0 };
    let lo = (scroll.clamp(0.0, 1.0) * (1.0 - span) + dir * notches * FREQ_WHEEL_STEP * span).clamp(0.0, 1.0 - span);
    (lo / (1.0 - span)).clamp(0.0, 1.0)
}

/// Zoom by `by` steps (limits 0 to 10) keeping the frequency at `anchor_frac` of the visible window fixed;
/// `anchor_frac` runs from the low-frequency edge of the window (0) to the high one (1). Returns (zoom, scroll).
pub(super) fn freq_zoom_anchored(zoom: i32, scroll: f64, by: i32, anchor_frac: f64) -> (i32, f64) {
    let (lo, _) = freq_window(zoom, scroll);
    let frac = anchor_frac.clamp(0.0, 1.0);
    let anchor = lo + frac * freq_span(zoom);
    let new_zoom = (zoom + by).clamp(0, 10);
    let span = freq_span(new_zoom);
    if span >= 1.0 {
        return (new_zoom, 0.0);
    }
    let new_lo = (anchor - frac * span).clamp(0.0, 1.0 - span);
    (new_zoom, (new_lo / (1.0 - span)).clamp(0.0, 1.0))
}

/// A "nice" step (1, 2 or 5 times a power of ten) that is at least `target`.
fn nice_step(target: f64) -> f64 {
    let target = target.max(1e-9);
    let base = 10f64.powf(target.log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * base).find(|s| *s >= target * 0.9999).unwrap_or(10.0 * base)
}

/// A length of time for the label of the range a search compares: "5.1 s", "40 ms" below a second, "4 min 05 s"
/// from a minute and "1 h 02 min" from an hour.
fn format_span(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("{:.0} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else if seconds < 3600.0 {
        let s = seconds.round() as u64;
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        let m = (seconds / 60.0).round() as u64;
        format!("{} h {:02} min", m / 60, m % 60)
    }
}

/// Rounded box behind the track labels and the decoding indicator.
fn paint_label_box(painter: &egui::Painter, rect: Rect, light: bool) {
    paint_label_box_faded(painter, rect, light, 1.0);
}

/// `paint_label_box` with all its alpha multiplied by `opacity` (0 to 1).
fn paint_label_box_faded(painter: &egui::Painter, rect: Rect, light: bool, opacity: f32) {
    let bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
    painter.rect_filled(rect, 5.0, bg.gamma_multiply(opacity));
    if light {
        painter.rect_stroke(rect, 5.0, Stroke::new(1.0, Color32::from_black_alpha(40).gamma_multiply(opacity)), egui::StrokeKind::Inside);
    }
}

/// A full-width, centred button with the normal button look for the contents of a popup (menu popups draw buttons
/// without a frame).
pub(super) fn popup_button(ui: &mut egui::Ui, label: egui::WidgetText, enabled: bool) -> egui::Response {
    ui.scope(|ui| {
        popup_button_style(ui);
        let button = egui::Button::new((egui::Atom::grow(), label, egui::Atom::grow())).frame(true);
        ui.add_enabled(enabled, button)
    })
    .inner
}

/// Gives the buttons in `ui` (use it in a scope) the normal button look again, which menu popups remove.
pub(super) fn popup_button_style(ui: &mut egui::Ui) {
    let normal = ui.ctx().global_style();
    let style = ui.style_mut();
    style.spacing.button_padding = normal.spacing.button_padding;
    style.visuals.widgets.inactive = normal.visuals.widgets.inactive;
    style.visuals.widgets.hovered = normal.visuals.widgets.hovered;
    style.visuals.widgets.active = normal.visuals.widgets.active;
}

pub(super) fn step_seconds(zoom: i32) -> f64 {
    0.010 * 2f64.powi(-zoom)
}

pub(super) fn format_step(step: f64) -> String {
    if step >= 1.0 {
        format!("{step:.2} s/px")
    } else if step >= 0.001 {
        format!("{} ms/px", trim_num(step * 1000.0))
    } else {
        format!("{} µs/px", trim_num(step * 1e6))
    }
}

/// An FFT window in ms: whole ms from 10 on, else one decimal ("43 ms", "5.4 ms").
pub(super) fn format_window_ms(ms: f32) -> String {
    if ms >= 10.0 { format!("{ms:.0} ms") } else { format!("{ms:.1} ms") }
}

/// Milliseconds as "250 ms" or "5 s".
fn format_ms(ms: f64) -> String {
    if ms >= 1000.0 { format!("{} s", trim_num(ms / 1000.0)) } else { format!("{} ms", trim_num(ms)) }
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Pane indices: the arrays of rows, visibility and heights are in this order.
const SPEC: usize = 0;
const METER: usize = 1;
const WAVE: usize = 2;

/// Rows of [spectrogram, level meter, waveform] out of `total`. `frac` holds the level meter's and the waveform's
/// share of the height (the spectrogram's entry is unused); the spectrogram takes the rest (at least 20 %). When it
/// is hidden the two shares are scaled up to fill the height. Hidden panes get 0 rows, every visible pane at least
/// `min_rows` as far as `total` allows.
fn pane_rows(total: usize, min_rows: usize, show: [bool; 3], frac: [f32; 3]) -> [usize; 3] {
    let vis: Vec<usize> = (0..3).filter(|&i| show[i]).collect();
    let mut out = [0usize; 3];
    match vis.len() {
        0 => return out,
        1 => {
            out[vis[0]] = total;
            return out;
        }
        _ => {}
    }
    let others: f32 = [METER, WAVE].iter().filter(|&&i| show[i]).map(|&i| frac[i]).sum();
    let mut w = [0f32; 3];
    for &i in &vis {
        w[i] = if i == SPEC { (1.0 - others).max(0.2) } else { frac[i].max(0.0) };
    }
    let sum: f32 = w.iter().sum::<f32>().max(1e-6);
    let mins = min_rows.min(total / vis.len()) as f32;
    let mut r = [0f32; 3];
    for &i in &vis {
        r[i] = total as f32 * w[i] / sum;
    }
    for _ in 0..3 {
        let low: Vec<usize> = vis.iter().copied().filter(|&i| r[i] < mins).collect();
        if low.is_empty() {
            break;
        }
        let need: f32 = low.iter().map(|&i| mins - r[i]).sum();
        for &i in &low {
            r[i] = mins;
        }
        let rest: Vec<usize> = vis.iter().copied().filter(|i| !low.contains(i)).collect();
        let pool: f32 = rest.iter().map(|&i| r[i] - mins).sum();
        if pool <= 0.0 {
            break;
        }
        for &i in &rest {
            r[i] -= need * (r[i] - mins) / pool;
        }
    }
    // The spectrogram (else the last pane) takes what rounding leaves.
    let rem = if show[SPEC] { SPEC } else { *vis.last().unwrap() };
    let mut used = 0;
    for &i in vis.iter().filter(|&&i| i != rem) {
        out[i] = r[i].round() as usize;
        used += out[i];
    }
    out[rem] = total.saturating_sub(used);
    out
}

/// Moves the divider between the neighbouring panes `upper` and `lower` by `dy` (fraction of the height),
/// changing the stored shares of the level meter and the waveform. `lo` is the smallest share (fraction).
fn drag_divider(cfg: &mut Config, upper: usize, lower: usize, dy: f32, show: [bool; 3], lo: f32) {
    let get = |cfg: &Config, i: usize| if i == METER { cfg.meter_fraction } else { cfg.waveform_fraction };
    let set = |cfg: &mut Config, i: usize, v: f32| {
        if i == METER {
            cfg.meter_fraction = v;
        } else {
            cfg.waveform_fraction = v;
        }
    };
    if upper == SPEC || lower == SPEC {
        // The pane above the spectrogram grows when the divider moves down, the one below when it moves up.
        let (x, grow) = if lower == SPEC { (upper, dy) } else { (lower, -dy) };
        let other = [METER, WAVE].into_iter().find(|&i| i != x && show[i]).map_or(0.0, |i| get(cfg, i));
        let hi = (1.0 - lo - other).min(0.6).max(lo);
        let v = (get(cfg, x) + grow).clamp(lo, hi);
        set(cfg, x, v);
    } else {
        // Level meter above the waveform: the two share their combined height (all of it without the spectrogram).
        let total = cfg.meter_fraction + cfg.waveform_fraction;
        let scale = if show[SPEC] { 1.0 } else { total };
        let (lo, hi) = (lo * scale, (total - lo * scale).max(lo * scale));
        let v = (get(cfg, upper) + dy * scale).clamp(lo, hi);
        set(cfg, upper, v);
        set(cfg, lower, total - v);
    }
}

/// Side of the square gutter buttons, the gap between them and the offset of the first one below the pane top
/// (the pane's label sits above it).
const GB: f32 = 18.0;

/// Height of the time ruler, and of the frame strip and the gap below it (frame-based editing).
const RULER_H: f32 = 22.0;
const FRAME_STRIP_H: f32 = 6.0;
const FRAME_STRIP_GAP: f32 = 2.0;
const GB_GAP: f32 = 2.0;
const GB_TOP: f32 = 16.0;

/// Extra gap between the flip button (slot 1) and the first preset / the "kHz" button (slot 2).
const GB_SEP: f32 = 6.0;

/// Top of gutter button slot `k` in a pane starting at `pane_top`.
fn slot_top(pane_top: f32, k: usize) -> f32 {
    pane_top + GB_TOP + k as f32 * (GB + GB_GAP) + if k >= 2 { GB_SEP } else { 0.0 }
}

/// How many gutter button slots (at most 6) fit under the label in a pane `h` px high (a slot needs 4 px of room below).
fn gutter_slots(h: f32) -> usize {
    (1..=6).rev().find(|&n| h >= slot_top(0.0, n - 1) + GB + 4.0).unwrap_or(0)
}

/// Tick label candidates for the widest possible one (Hz labels at all presets and zooms, dB and wave labels).
const WIDEST_TICKS: [&str; 6] = ["23.995k", "888", "-2.5", "-48", "-6", "20k"];

/// Widths of the left gutter, measured in the fonts in use, independent of zoom, panes and values:
/// (preset button width, gutter width). The gutter holds 4 px, the button, 6 px clearance, the widest tick
/// label and 6 px of padding.
fn gutter_metrics(painter: &egui::Painter) -> (f32, f32) {
    let width = |t: &str| painter.layout_no_wrap(t.to_owned(), FontId::proportional(11.0), Color32::WHITE).size().x;
    let btn = PRESETS.iter().map(|(l, _)| *l).chain(["kHz"]).map(width).fold(0.0, f32::max).ceil() + 10.0;
    let tick = WIDEST_TICKS.iter().map(|t| width(t)).fold(0.0, f32::max);
    (btn, (4.0 + btn + 6.0 + tick + 6.0).ceil())
}

/// The preset buttons of the spectrogram gutter: label and maximum frequency.
const PRESETS: [(&str, u32); 4] = [("4k", 4000), ("8k", 8000), ("16k", 16000), ("24k", 24000)];

/// Moves `pane` to the drop `slot` (0 = above the first visible pane, n = below the last) among the visible
/// panes; hidden panes keep their place relative to their neighbours as far as possible.
fn move_pane(order: [usize; 3], show: [bool; 3], pane: usize, slot: usize) -> [usize; 3] {
    let vis: Vec<usize> = order.iter().copied().filter(|&i| show[i]).collect();
    let Some(idx) = vis.iter().position(|&i| i == pane) else { return order };
    let rest: Vec<usize> = vis.iter().copied().filter(|&i| i != pane).collect();
    let at = if slot > idx { slot - 1 } else { slot }.min(rest.len());
    let mut base: Vec<usize> = order.iter().copied().filter(|&i| i != pane).collect();
    let Some(&last) = rest.last() else { return order };
    if at < rest.len() {
        let pos = base.iter().position(|&i| i == rest[at]).unwrap();
        base.insert(pos, pane);
    } else {
        let pos = base.iter().position(|&i| i == last).unwrap();
        base.insert(pos + 1, pane);
    }
    [base[0], base[1], base[2]]
}

/// A pane being dragged by its label to a new place.
#[derive(Clone, Copy)]
pub(super) struct PaneDrag {
    pub pane: usize,
    /// Escape was pressed: nothing moves on release.
    pub cancelled: bool,
}

impl PitchApp {
    pub(super) fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(full, Sense::click_and_drag());
        let painter = ui.painter_at(full);
        let visuals = ui.visuals().clone();

        let ppp = ctx.pixels_per_point();
        let (preset_w, gutter) = gutter_metrics(&painter);
        let ruler = RULER_H;
        // Frame-based editing: the copy / re-encode strip gets its own band between the ruler and the panes.
        let band = if self.frames().is_some() { FRAME_STRIP_H + FRAME_STRIP_GAP } else { 0.0 };
        let min_pane = 80.0_f32;
        let min_rows = (min_pane * ppp).round() as usize;
        let (bar_h, bar_gap, bar_pad, base_margin) = (12.0, 4.0, 3.0, FREQ_SB_W + 4.0);
        // With note marks on, the right margin also holds the labels, right of the frequency scrollbar.
        let show = [self.cfg.show_spectrogram, self.cfg.show_level_meter, self.cfg.show_waveform];
        // At least one pane stays visible, whatever the config says.
        let show = if show.iter().any(|s| *s) { show } else { [true, false, false] };
        let [has_spec, has_meter, has_wave] = show;
        // Without the spectrogram there is no frequency scrollbar and no note marks: the margin is small.
        let margin = if !has_spec {
            4.0
        } else if self.cfg.note_marks == NoteMarks::Off {
            base_margin
        } else {
            let w = painter.layout_no_wrap("C#10".to_owned(), FontId::proportional(11.0), Color32::WHITE).size().x;
            base_margin + w.ceil() + 4.0
        };
        let row_h = ui.spacing().interact_size.y;
        let controls_gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
        let controls_avail = full.width() - 2.0 * bar_pad;
        let bar_layout = bar_rows(self.controls_widths, controls_gap, controls_avail);
        let controls_h = bar_layout.len() as f32 * row_h + (bar_layout.len() - 1) as f32 * bar_gap;
        let area = Rect::from_min_max(
            Pos2::new(full.left() + gutter, full.top() + ruler + band),
            Pos2::new(
                (full.right() - margin).max(full.left() + gutter + 1.0),
                (full.bottom() - bar_h - bar_gap - controls_h - bar_gap - bar_pad).max(full.top() + ruler + band + 1.0),
            ),
        );
        let cols = ((area.width() * ppp).floor() as usize).max(1);
        self.last_area = Some((area, cols));
        let total_rows = (area.height() * ppp).floor().max(1.0) as usize;
        let frac = |cfg: &Config| [0.0, cfg.meter_fraction, cfg.waveform_fraction];
        // The panes in the configured order, the visible ones from top to bottom.
        let pane_order = self.cfg.pane_order_indices();
        let order: Vec<usize> = pane_order.iter().copied().filter(|&i| show[i]).collect();

        // Overview bar: the whole timeline, the visible part highlighted.
        let bar_rect = Rect::from_min_size(Pos2::new(area.left(), area.bottom() + bar_gap), Vec2::new(area.width(), bar_h));
        let row_rect = Rect::from_min_size(Pos2::new(full.left() + bar_pad, bar_rect.bottom() + bar_gap), Vec2::new(controls_avail, controls_h));
        let timeline = self.timeline_len().filter(|l| *l > 0.0);
        let bar_resp = ui
            .interact(bar_rect, ui.scope_id().with("overview"), Sense::click_and_drag())
            .on_hover_text(tr("Drag to scroll, click to jump"));
        if let Some(len) = timeline {
            if bar_resp.dragged() {
                self.pos += bar_resp.drag_delta().x as f64 / bar_rect.width() as f64 * len;
                self.clamp_pos();
            } else if bar_resp.clicked() {
                if let Some(p) = bar_resp.interact_pointer_pos() {
                    self.pos = ((p.x - bar_rect.left()) / bar_rect.width()) as f64 * len;
                    self.clamp_pos();
                }
            }
        }

        // Dividers between the neighbouring panes: (y, highlighted).
        let mut dividers: Vec<(f32, bool)> = Vec::new();
        let mut blocked = bar_resp.dragged();
        {
            let rows = pane_rows(total_rows, min_rows, show, frac(&self.cfg));
            let mut above = 0usize;
            for (k, pair) in order.windows(2).enumerate() {
                above += rows[pair[0]];
                let boundary = area.top() + above as f32 / ppp;
                let handle = Rect::from_center_size(Pos2::new(area.center().x, boundary), Vec2::new(area.width(), 8.0)).intersect(area);
                let r = ui.interact(handle, ui.scope_id().with(("divider", k)), Sense::drag());
                let r = r.on_hover_cursor(egui::CursorIcon::ResizeVertical);
                if r.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                    let dy = r.drag_delta().y / area.height().max(1.0);
                    let lo = (min_pane / area.height().max(1.0)).min(0.3);
                    drag_divider(&mut self.cfg, pair[0], pair[1], dy, show, lo);
                    blocked = true;
                }
                dividers.push((boundary, r.hovered() || r.dragged()));
            }
        }

        let rows = pane_rows(total_rows, min_rows, show, frac(&self.cfg));
        let [spec_rows, env_rows, wave_rows] = rows;
        let size_of = |rows: usize| Vec2::new(cols as f32 / ppp, rows as f32 / ppp);
        let mut rects = [Rect::from_min_size(area.min, size_of(0)); 3];
        let mut pane_y = area.top();
        for &i in &order {
            rects[i] = Rect::from_min_size(Pos2::new(area.left(), pane_y), size_of(rows[i]));
            pane_y += rows[i] as f32 / ppp;
        }
        let [spec_rect, env_rect, wave_rect] = rects;

        // Gutter button slots in use per pane. The spectrogram has the curve and flip buttons and, below them, the
        // four presets (six slots) or, when those do not fit, one "kHz" button that opens them (three slots).
        let spec_fit = gutter_slots(spec_rect.height()).max(1);
        let spec_slots = if spec_fit >= 6 { 6 } else if spec_fit >= 3 { 3 } else { spec_fit };
        let env_slots = gutter_slots(env_rect.height()).min(2);

        // Pane drag handles: the labels. The drop slot is the pane boundary nearest to the pointer.
        let drop_zone = Rect::from_min_max(Pos2::new(full.left(), area.top()), Pos2::new(area.right(), area.bottom()));
        let slot_at = |y: f32| -> usize {
            let mut bounds: Vec<f32> = order.iter().map(|&i| rects[i].top()).collect();
            bounds.push(order.last().map_or(area.bottom(), |&i| rects[i].bottom()));
            (0..bounds.len()).min_by(|&a, &b| (bounds[a] - y).abs().total_cmp(&(bounds[b] - y).abs())).unwrap_or(0)
        };
        if order.len() > 1 {
            let mut stopped = None;
            let mut dragging = false;
            for &p in &order {
                let handle = Rect::from_min_size(Pos2::new(full.left() + 2.0, rects[p].top()), Vec2::new(38.0, rects[p].height().min(GB_TOP)));
                let mut r = ui.interact(handle, ui.scope_id().with(("pane_drag", p)), Sense::drag());
                if self.pane_drag.is_none() {
                    r = r.on_hover_text(tr("Drag to move this pane"));
                }
                let r = r.on_hover_cursor(egui::CursorIcon::Grab);
                if r.drag_started() {
                    self.pane_drag = Some(PaneDrag { pane: p, cancelled: false });
                }
                if r.dragged() {
                    dragging = true;
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                if r.drag_stopped() {
                    stopped = Some(p);
                }
            }
            if let Some(d) = self.pane_drag {
                if stopped.is_some() {
                    self.pane_drag = None;
                    let target = ctx.pointer_latest_pos().filter(|p| drop_zone.contains(*p));
                    if let (false, Some(pos)) = (d.cancelled, target) {
                        let new = move_pane(pane_order, show, d.pane, slot_at(pos.y));
                        if new != pane_order {
                            self.cfg.set_pane_order(new);
                        }
                    }
                } else if !dragging {
                    self.pane_drag = None;
                }
            }
        } else {
            self.pane_drag = None;
        }

        // Frequency scrollbar in the right margin, next to the spectrogram (not without it).
        // The zoom buttons sit stacked at its bottom end (FREQ_SB_W squares, x from +2 to +2+FREQ_SB_W: the right
        // margin is at least FREQ_SB_W + 4 wide and the note labels start at +2+FREQ_SB_W+4), the track is
        // shorter by their height.
        let zb = FREQ_SB_W;
        let zoom_rects = [
            Rect::from_min_size(Pos2::new(area.right() + 2.0, spec_rect.bottom() - 2.0 * zb - 2.0), Vec2::splat(zb)),
            Rect::from_min_size(Pos2::new(area.right() + 2.0, spec_rect.bottom() - zb), Vec2::splat(zb)),
        ];
        let sb_rect = Rect::from_min_max(Pos2::new(area.right() + 2.0, spec_rect.top()), Pos2::new(area.right() + 2.0 + FREQ_SB_W, zoom_rects[0].top() - 2.0));
        let freq_ctl = if has_spec {
            let zoom_resps = [
                ui.interact(zoom_rects[0], ui.scope_id().with("freq_zoom_in"), Sense::click()).on_hover_text(tr("Zoom the frequency axis in")),
                ui.interact(zoom_rects[1], ui.scope_id().with("freq_zoom_out"), Sense::click()).on_hover_text(tr("Zoom the frequency axis out")),
            ];
            if zoom_resps[0].clicked() && self.cfg.freq_zoom < 10 {
                self.freq_zoom(1);
            }
            if zoom_resps[1].clicked() && self.cfg.freq_zoom > 0 {
                self.freq_zoom(-1);
            }
            let sb_resp = ui
                .interact(sb_rect, ui.scope_id().with("freq_scroll"), Sense::click_and_drag())
                .on_hover_text(tr("Drag to move the frequency range"));
            self.freq_scrollbar_interact(sb_rect, &sb_resp);
            self.freq_wheel(ui, full, area, spec_rect);
            blocked = blocked || sb_resp.dragged();
            Some((zoom_resps, sb_resp))
        } else {
            None
        };
        let view = self.view();

        // The time under the pointer, for the Shift moves.
        self.hover_t = response
            .hover_pos()
            .filter(|p| area.contains(*p))
            .map(|p| view.pos + ((p.x - area.left()) as f64 * ppp as f64 - (cols / 2) as f64) * view.step);
        // Mouse: drag moves the picture, Shift+drag moves the second track.
        self.mouse_input(ui, &response, blocked || self.pick.is_some(), area, cols, ppp, &view);
        // An action waits for a click: the click does it at the clicked time.
        if let Some(pick) = self.pick.filter(|_| response.clicked_by(egui::PointerButton::Primary)) {
            if let Some(p) = response.interact_pointer_pos().filter(|p| area.contains(*p)) {
                let c = (p.x - area.left()) as f64 * ppp as f64;
                self.click_pick(pick, view.pos + (c - (cols / 2) as f64) * view.step);
            }
        }
        self.sync_edit();
        let view = self.view();

        // Ask for a new picture when something changed.
        self.submit_render(&ctx, cols, spec_rows, env_rows, wave_rows, &view);

        // Background and picture.
        let gutter_bg = visuals.faint_bg_color;
        painter.rect_filled(full, 0.0, visuals.panel_fill);
        painter.rect_filled(Rect::from_min_max(full.min, Pos2::new(full.right(), area.top())), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(area.right(), area.top()), full.max), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(full.left(), area.top()), Pos2::new(area.left(), full.bottom())), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(area.left(), area.bottom()), Pos2::new(area.right(), full.bottom())), 0.0, gutter_bg);
        let light = view.light;
        Self::paint_overview_bar(&painter, &visuals, bar_rect, &bar_resp, timeline, &view, cols, light, bar_h);
        painter.rect_filled(area, 0.0, if light { Color32::WHITE } else { crate::render::DARK_BG });
        let tint = |a: u8| if light { Color32::from_black_alpha(a) } else { Color32::from_white_alpha(a) };
        if let Some(tex) = &self.texture {
            let size = tex.resolution_vec2() / ppp;
            // Draw the picture where its own view belongs, so it moves with the lines while a new one is rendered.
            let mut left = 0.0;
            let mut width = size.x;
            if let Some((sv, scols)) = &self.shown_view {
                let ratio = sv.step / view.step;
                let left_px = (sv.pos - view.pos) / view.step + (cols / 2) as f64 - (*scols / 2) as f64 * ratio;
                left = (left_px.round() / ppp as f64) as f32;
                width = (*scols as f64 * ratio / ppp as f64) as f32;
            }
            let img = Rect::from_min_size(Pos2::new(area.left() + left, area.top()), Vec2::new(width, size.y));
            painter.with_clip_rect(area).image(tex.id(), img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }

        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let small = FontId::proportional(11.0);
        let mono = FontId::monospace(11.0);
        let grid = tint(30);
        let col_x = |c: f64| area.left() + ((c + 0.5) / ppp as f64) as f32;
        let time_x = |t: f64| col_x((t - view.pos) / view.step + (cols / 2) as f64);

        // Time grid and ruler.
        Self::paint_time_ruler(&painter, &view, cols, area, full, &time_x, ppp, !self.frame_lines_visible(&view), grid, weak, text_color, &mono);

        // Frame boundaries (frame-based editing, zoomed in); the copy / re-encode strip is drawn last.
        self.paint_frames(&painter, area, &view, cols, &time_x, light);

        // Frequency grid.
        if has_spec {
            Self::paint_freq_axis(&painter, &view, area, full, spec_rect, Self::stack_bottom(spec_rect, spec_slots), 4.0 + preset_w, &tint, &small, weak);
        }

        // Note marks right of the frequency scrollbar.
        let mut note_strip_hover = false;
        if let Some((zoom_resps, sb_resp)) = &freq_ctl {
            if let Some(a) = match self.cfg.note_marks {
                NoteMarks::Off => None,
                NoteMarks::A440 => Some(440.0),
                NoteMarks::A432 => Some(432.0),
            } {
                // Pointer in the tick strip (inside the spectrogram's right edge, up to the scrollbar) or in the label
                // column (right of the scrollbar), over the spectrogram's height. The scrollbar and zoom buttons in
                // between are excluded by x.
                let col_rect = Rect::from_min_max(Pos2::new(sb_rect.right(), spec_rect.top()), Pos2::new(full.right(), spec_rect.bottom()));
                let strip_rect = Rect::from_min_max(Pos2::new(area.right() - 14.0, spec_rect.top()), Pos2::new(sb_rect.left(), spec_rect.bottom()));
                let hover = response.hover_pos();
                note_strip_hover = hover.is_some_and(|p| strip_rect.contains(p));
                let hover_y = hover.filter(|p| (col_rect.contains(*p) || strip_rect.contains(*p)) && !sb_resp.hovered()).map(|p| p.y);
                if note_strip_hover {
                    painter.rect_filled(strip_rect, 0.0, tint(18));
                }
                let label_bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
                let label_fg = if light { Color32::from_gray(30) } else { Color32::from_gray(230) };
                Self::paint_note_marks(&painter, &view, area, spec_rect, sb_rect, a, &tint, &small, weak, text_color, hover_y, label_bg, label_fg);
            }

            // Frequency scrollbar.
            self.paint_freq_scrollbar(&painter, &visuals, light, sb_rect, sb_resp);
            self.paint_freq_zoom_buttons(&painter, &visuals, light, &zoom_rects, zoom_resps, text_color);
        }

        // Gutter buttons under the "Hz", "dB" and "wave" labels, which always sit at the top of their pane (only the
        // content and the scale ticks flip): the axis curve button, then the flip button, and
        // in the spectrogram the maximum frequency presets (none for the waveform).
        {
            let ico = |pane: Rect, slot: usize, w: f32| {
                Rect::from_min_size(Pos2::new(full.left() + 4.0, slot_top(pane.top(), slot)), Vec2::new(w, GB))
            };
            if has_spec {
                let log = self.cfg.log_frequency;
                let tip = if log { tr("Frequency axis: logarithmic (click for linear)") } else { tr("Frequency axis: linear (click for logarithmic)") };
                if Self::toggle_icon(ui, &painter, &visuals, ico(spec_rect, 0, GB), "freq_axis_toggle", log, tip) {
                    self.cfg.log_frequency = !log;
                }
                if spec_fit >= 2 {
                    let flipped = self.cfg.low_frequencies_at_top;
                    let tip = if flipped { tr("Spectrogram: low frequencies at the top (click to put them at the bottom)") } else { tr("Spectrogram: low frequencies at the bottom (click to put them at the top)") };
                    if Self::flip_button(ui, &painter, &visuals, ico(spec_rect, 1, GB), "spec_flip", flipped, tip) {
                        self.cfg.low_frequencies_at_top = !flipped;
                    }
                }
                if spec_slots == 6 {
                    for (k, (label, x)) in PRESETS.into_iter().enumerate() {
                        let active = self.cfg.max_frequency == x && self.cfg.freq_zoom == 0;
                        let tip = self.preset_tip(x);
                        if Self::text_button(ui, &painter, &visuals, ico(spec_rect, 2 + k, preset_w), &format!("preset_{x}"), label, active, &tip).clicked() {
                            self.apply_preset(x);
                        }
                    }
                } else if spec_slots == 3 {
                    let rect = ico(spec_rect, 2, preset_w);
                    let resp = Self::text_button(ui, &painter, &visuals, rect, "preset_menu", "kHz", false, tr("Show 0-4, 8, 16 or 24 kHz"));
                    egui::Popup::menu(&resp).show(|ui| {
                        for (label, x) in PRESETS {
                            let active = self.cfg.max_frequency == x && self.cfg.freq_zoom == 0;
                            let tip = self.preset_tip(x);
                            if ui.add(egui::Button::new(label).selected(active)).on_hover_text(tip).clicked() {
                                self.apply_preset(x);
                                ui.close();
                            }
                        }
                    });
                }
            }
            if has_meter && env_slots >= 1 {
                let lin = self.cfg.meter_linear;
                let tip = if lin { tr("Level meter: linear amplitude (click for dB scale)") } else { tr("Level meter: dB scale (click for linear amplitude)") };
                if Self::toggle_icon(ui, &painter, &visuals, ico(env_rect, 0, GB), "meter_scale_toggle", !lin, tip) {
                    self.cfg.meter_linear = !lin;
                }
                if env_slots >= 2 {
                    let down = self.cfg.meter_grows_down;
                    let tip = if down { tr("Level meter: bars grow down from the top (click to make them grow up from the bottom)") } else { tr("Level meter: bars grow up from the bottom (click to make them grow down from the top)") };
                    if Self::flip_button(ui, &painter, &visuals, ico(env_rect, 1, GB), "meter_flip", down, tip) {
                        self.cfg.meter_grows_down = !down;
                    }
                }
            }
        }

        // Dividers between the panes.
        for (y, active) in &dividers {
            let stroke = if *active { Stroke::new(2.0, tint(140)) } else { Stroke::new(1.0, tint(70)) };
            painter.line_segment([Pos2::new(area.left(), *y), Pos2::new(area.right(), *y)], stroke);
        }

        // Pane drag: the dragged pane and where it would land.
        if let Some(d) = self.pane_drag.filter(|d| !d.cancelled) {
            if let Some(pos) = ctx.pointer_latest_pos().filter(|p| drop_zone.contains(*p)) {
                let slot = slot_at(pos.y);
                if move_pane(pane_order, show, d.pane, slot) != pane_order {
                    let sel = visuals.selection.stroke.color;
                    let r = rects[d.pane];
                    painter.rect_filled(Rect::from_min_max(Pos2::new(full.left(), r.top()), Pos2::new(area.right(), r.bottom())), 0.0, sel.gamma_multiply(0.15));
                    let y = order.get(slot).map_or(area.bottom(), |&i| rects[i].top());
                    painter.line_segment([Pos2::new(full.left(), y), Pos2::new(area.right(), y)], Stroke::new(2.0, sel));
                }
            }
        }

        // Level meter and waveform scales.
        if has_meter {
            let stack = Self::stack_bottom(env_rect, env_slots);
            Self::paint_level_meter_scale(&painter, &view, area, full, env_rect, stack, &tint, &small, weak);
        }
        if has_wave {
            Self::paint_wave_scale(&painter, area, full, wave_rect, wave_rect.top(), &tint, &small, weak);
        }

        // Cuts, gaps, overlaps and the active segment; a click on a gap's label opens its settings.
        self.paint_track_bounds(&painter, area, &time_x, light);
        let gap_labels = self.paint_cuts(&painter, area, bar_rect, timeline, &time_x, light, &small);
        for (j, rect) in gap_labels {
            let r = ui
                .interact(rect, ui.scope_id().with(("gap_label", j)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(tr("Click to change how this gap is filled"));
            if r.clicked() {
                self.gap_popup = Some((j, Pos2::new(rect.left(), rect.bottom() + 4.0)));
            }
        }

        // An action waits for a click: crosshair, the range it compares and a preview line at the mouse.
        if let Some(pick) = self.pick {
            if let Some(p) = response.hover_pos().filter(|p| area.contains(*p)) {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                // Keep the note line clear while the pointer is in the note tick strip.
                if !note_strip_hover {
                    let col = (p.x - area.left()) as f64 * ppp as f64;
                    let mut t = view.pos + (col - (cols / 2) as f64) * view.step;
                    let mut p = p;
                    if pick == Pick::Cut {
                        // The line sits where the cut will really be (a frame boundary in frame mode).
                        t = self.cut_time(t);
                        p = Pos2::new(time_x(t), p.y);
                    }
                    let range = match pick {
                        Pick::MatchFx { start: Some(s) } => Some((s.min(t), s.max(t))),
                        _ => self.pick_span(pick).map(|s| (t - s / 2.0, t + s / 2.0)),
                    };
                    Self::paint_pick_preview(&painter, area, pick, range, t, p, 1.0, &time_x, &small, light);
                }
            }
            // The chosen start stays visible when the mouse is elsewhere.
            if let Pick::MatchFx { start: Some(s) } = pick {
                if !response.hover_pos().is_some_and(|p| area.contains(p)) {
                    let x = time_x(s);
                    if x >= area.left() && x <= area.right() {
                        let c = if light { Color32::from_rgb(0x15, 0x80, 0x3D) } else { icons::GREEN };
                        painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, c));
                    }
                }
            }
        }

        // Position line (playhead) and the search range.
        self.paint_position_lines(&painter, area, full.top() + RULER_H, &col_x, cols, light);
        if let Some((centre, span, t0, pick)) = self.search_flash {
            let age = t0.elapsed().as_secs_f32();
            if age >= 1.0 {
                self.search_flash = None;
            } else {
                // The same highlight as while the action waited for the click, fading out.
                let h = small.size + 4.0;
                let p = Pos2::new(time_x(centre), area.top() + h + 8.0);
                Self::paint_pick_preview(&painter, area, pick, Some((centre - span / 2.0, centre + span / 2.0)), centre, p, 1.0 - age, &time_x, &small, light);
                ctx.request_repaint();
            }
        }

        // What is playing: the played range as a band, and the moving line.
        if !self.preparing_or_playing() {
            self.play_range = None;
        }
        if let Some((a, b)) = self.play_range {
            let (xa, xb) = (time_x(a), time_x(b));
            let band = Rect::from_min_max(Pos2::new(xa.max(area.left()), area.top()), Pos2::new(xb.min(area.right()), area.bottom()));
            if band.width() > 0.0 {
                painter.rect_filled(band, 0.0, icons::SKY.gamma_multiply(0.12));
            }
            for x in [xa, xb] {
                if x >= area.left() && x <= area.right() {
                    painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, icons::SKY.gamma_multiply(0.5)));
                }
            }
            if let Some(len) = timeline {
                let w = bar_rect.width() as f64;
                let x0 = bar_rect.left() + ((a / len).clamp(0.0, 1.0) * w) as f32;
                let x1 = bar_rect.left() + ((b / len).clamp(0.0, 1.0) * w) as f32;
                let r = Rect::from_min_max(Pos2::new(x0, bar_rect.bottom() - 3.0), Pos2::new(x1.max(x0 + 2.0), bar_rect.bottom()));
                painter.rect_filled(r, 1.0, icons::SKY);
            }
            ctx.request_repaint();
        }
        // (Playing until stopped, the position line itself moves.)
        if let Some(played) = self.play_position().filter(|_| self.cont.is_none()) {
            let x = time_x(self.play_start + played);
            if x >= area.left() && x <= area.right() {
                painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.5, icons::SKY));
            }
            ctx.request_repaint();
        }

        // Track labels and decoding progress.
        let label_bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
        let label_text = if light { Color32::from_gray(30) } else { Color32::from_gray(230) };
        let eyes = self.paint_track_labels(ui, &ctx, &painter, area, light, &small, label_text);
        // The eye of a label shows or hides its track; the click does not reach the picture (see the gap labels).
        for (i, rect) in eyes {
            let can = !self.is_shown(i) || self.can_hide(i);
            // A greyed eye still takes the click, so it never reaches the picture.
            let r = ui.interact(rect, ui.scope_id().with(("track_eye", i)), Sense::click());
            let text = if !can {
                tr("At least one track stays visible")
            } else {
                match (i, self.is_shown(i)) {
                    (0, true) => tr("Hide the original (H)"),
                    (0, false) => tr("Show the original (H)"),
                    (_, true) => tr("Hide the second track"),
                    (_, false) => tr("Show the second track"),
                }
            };
            let r = if can { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r };
            r.clone().on_hover_text(text);
            if can && r.clicked() {
                self.toggle_shown(i);
            }
        }

        // Cursor readout.
        Self::paint_cursor_readout(&painter, &response, area, spec_rect, env_rect, wave_rect, &view, cols, ppp, &mono, light, label_bg, label_text);

        // The copy / re-encode strip, in its own band above the panes.
        if band > 0.0 {
            let strip = Rect::from_min_size(Pos2::new(area.left(), full.top() + RULER_H), Vec2::new(area.width(), FRAME_STRIP_H));
            self.paint_frame_strip(&ctx, &painter, strip, &view, cols, ppp, &time_x, light);
        }

        // Zoom and brightness controls below the overview bar.
        self.controls_row(ui, &ctx, row_rect, row_h, bar_gap, &bar_layout);

        if self.tracks.iter().all(Option::is_none) {
            self.welcome(&ctx, area.center());
        }
    }

    fn freq_scrollbar_interact(&mut self, sb_rect: Rect, sb_resp: &egui::Response) {
        let low_top = self.cfg.low_frequencies_at_top;
        let thumb = freq_thumb(sb_rect, self.cfg.freq_zoom, self.cfg.freq_scroll, low_top);
        let travel = sb_rect.height() - thumb.height();
        if travel > 0.5 {
            let mut off = thumb.top() - sb_rect.top();
            let mut moved = false;
            if sb_resp.dragged() {
                off += sb_resp.drag_delta().y;
                moved = true;
            } else if sb_resp.clicked() {
                if let Some(p) = sb_resp.interact_pointer_pos().filter(|p| !thumb.contains(*p)) {
                    off = p.y - sb_rect.top() - thumb.height() / 2.0;
                    moved = true;
                }
            }
            if moved {
                self.cfg.freq_scroll = freq_scroll_from_offset(off, travel, low_top);
            }
        }
    }

    /// The wheel beside the spectrogram picture (left gutter and right column, at the pane's height): plain
    /// scrolls the frequency axis by a fifth of the visible span per notch, Ctrl/Cmd zooms it around the mouse.
    fn freq_wheel(&mut self, ui: &egui::Ui, full: Rect, area: Rect, spec_rect: Rect) {
        let left = Rect::from_min_max(Pos2::new(full.left(), spec_rect.top()), Pos2::new(area.left(), spec_rect.bottom()));
        let right = Rect::from_min_max(Pos2::new(area.right(), spec_rect.top()), Pos2::new(full.right(), spec_rect.bottom()));
        let layer = ui.layer_id();
        let ctx = ui.ctx();
        let Some(pos) = ctx.pointer_hover_pos().filter(|_| ctx.rect_contains_pointer(layer, left) || ctx.rect_contains_pointer(layer, right)) else {
            return;
        };
        let (notches, pinch, ctrl) = ui.input(|i| {
            // Same notch conversion as the picture's wheel: Line = 1, Point = 1/50, Page = 10.
            let mut notches = 0.0f32;
            for e in &i.events {
                if let egui::Event::MouseWheel { unit, delta, .. } = e {
                    let d = delta.x + delta.y;
                    notches += match unit {
                        egui::MouseWheelUnit::Line => d,
                        egui::MouseWheelUnit::Point => d / 50.0,
                        egui::MouseWheelUnit::Page => d * 10.0,
                    };
                }
            }
            (notches, i.zoom_delta(), i.modifiers.ctrl || i.modifiers.command)
        });
        let low_top = self.cfg.low_frequencies_at_top;
        if ctrl || pinch != 1.0 {
            // Ctrl+wheel: one step per notch; pinch: one step per 0.12 of ln(zoom) like the time axis.
            // egui also reports Ctrl+wheel as a zoom, so the pinch counts only without wheel notches.
            let add = if notches != 0.0 { notches } else if pinch != 1.0 { pinch.ln() / 0.12 } else { 0.0 };
            self.freq_zoom_accum += add;
            let h = spec_rect.height().max(1.0);
            let from_low = if low_top { (pos.y - spec_rect.top()) / h } else { (spec_rect.bottom() - pos.y) / h };
            let frac = from_low.clamp(0.0, 1.0) as f64;
            while self.freq_zoom_accum >= 1.0 {
                self.freq_zoom_at(1, frac);
                self.freq_zoom_accum -= 1.0;
            }
            while self.freq_zoom_accum <= -1.0 {
                self.freq_zoom_at(-1, frac);
                self.freq_zoom_accum += 1.0;
            }
        } else {
            self.freq_zoom_accum = 0.0;
            if notches != 0.0 {
                self.cfg.freq_scroll = freq_scroll_by_notches(self.cfg.freq_zoom, self.cfg.freq_scroll, notches as f64, low_top);
            }
        }
    }

    fn mouse_input(&mut self, ui: &mut egui::Ui, response: &egui::Response, blocked: bool, area: Rect, cols: usize, ppp: f32, view: &View) {
        if response.drag_started() {
            self.end_gesture();
        }
        if response.drag_started() && !blocked && ui.input(|i| i.modifiers.shift) {
            if let Some(p) = response.interact_pointer_pos().filter(|p| area.contains(*p)) {
                let t = view.pos + ((p.x - area.left()) as f64 * ppp as f64 - (cols / 2) as f64) * view.step;
                self.select_segment(self.edit.active_at(t));
            }
        }
        if response.drag_started() {
            // Frame mode: the offset only takes whole frames, so the drag is followed unsnapped from here.
            self.drag_base = self.offset;
            self.drag_raw = 0.0;
        }
        // Only a drag that started inside the picture moves the timeline.
        let started_inside = ui.input(|i| i.pointer.press_origin()).is_some_and(|p| area.contains(p));
        if response.dragged() && !blocked && started_inside {
            let dx = response.drag_delta().x as f64 * ppp as f64 * view.step;
            if ui.input(|i| i.modifiers.shift) {
                self.sync_edit();
                self.record_held(crate::history::Kind::Move(self.active));
                match self.frames() {
                    Some(grid) => {
                        self.drag_raw -= dx;
                        self.offset = grid.snap_offset(self.drag_base + self.drag_raw);
                    }
                    None => self.offset -= dx,
                }
            } else {
                self.drag_base = self.offset;
                self.drag_raw = 0.0;
                self.pos -= dx
            }
            self.clamp_pos();
        }
        if response.drag_stopped() {
            self.end_gesture();
        }
        if response.hover_pos().is_some_and(|p| area.contains(p)) {
            let (scroll, zoom, shift, plain, notches) = ui.input(|i| {
                // egui has no raw scroll delta, so read the wheel events directly.
                // Shift may turn vertical wheel motion into horizontal, so sum both axes.
                let mut notches = 0.0f32;
                for e in &i.events {
                    if let egui::Event::MouseWheel { unit, delta, .. } = e {
                        let d = delta.x + delta.y;
                        notches += match unit {
                            egui::MouseWheelUnit::Line => d,
                            egui::MouseWheelUnit::Point => d / 50.0,
                            egui::MouseWheelUnit::Page => d * 10.0,
                        };
                    }
                }
                (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, !i.modifiers.any(), notches)
            });
            let anchor = response.hover_pos().map(|p| ((p.x - area.left()) * ppp) as f64);
            if zoom != 1.0 {
                self.zoom_accum += zoom.ln();
                while self.zoom_accum > 0.12 {
                    self.zoom_at(1, anchor, cols);
                    self.zoom_accum -= 0.12;
                }
                while self.zoom_accum < -0.12 {
                    self.zoom_at(-1, anchor, cols);
                    self.zoom_accum += 0.12;
                }
            } else if plain && self.pick.is_some_and(Pick::uses_window) {
                // An action waits for a click: the plain wheel resizes the range it will compare.
                self.resize_search_window(notches);
            } else if shift {
                // Shift+wheel zooms the time axis, one level per notch.
                if notches != 0.0 {
                    self.zoom_accum += notches;
                    while self.zoom_accum >= 1.0 {
                        self.zoom_at(1, anchor, cols);
                        self.zoom_accum -= 1.0;
                    }
                    while self.zoom_accum <= -1.0 {
                        self.zoom_at(-1, anchor, cols);
                        self.zoom_accum += 1.0;
                    }
                }
            } else if scroll != Vec2::ZERO {
                let px = (scroll.x + scroll.y) as f64 * ppp as f64;
                self.pos -= px * view.step;
                self.clamp_pos();
            }
        }
    }

    fn submit_render(&mut self, ctx: &egui::Context, cols: usize, spec_rows: usize, env_rows: usize, wave_rows: usize, view: &View) {
        // The picture is wider than the view (overscan) and rendered from a position on the column grid,
        // so scrolling by less than the overscan or a fraction of a column needs no new picture.
        let max_side = ctx.input(|i| i.max_texture_side);
        let cols = cols + 2 * crate::render::overscan_pad(cols, max_side);
        let mut view = view.clone();
        view.pos = crate::render::snap_pos(view.pos, view.step);
        let view = &view;
        let key = RenderKey {
            cols,
            spec_rows,
            env_rows,
            wave_rows,
            view: view.clone(),
            ids: [0, 1].map(|i| self.tracks[i].as_ref().map(|t| t.source.id())),
        };
        let versions = [
            self.tracks[0].as_ref().map_or(0, |t| t.source.version()),
            self.tracks[1].as_ref().map_or(0, |t| t.source.version()),
            self.cache.envelopes.version(),
        ];
        let data_changed = versions != self.last_versions && !self.last_complete;
        // While the picture scrolls with the sound, a new position alone asks for at most 30 pictures a second (the
        // columns are cached; building the picture takes the cores the audio callback also needs).
        let only_moved = self.cont.is_some()
            && self.last_key.as_ref().is_some_and(|k| {
                let mut v = k.view.clone();
                v.pos = key.view.pos;
                v == key.view && (k.cols, k.spec_rows, k.env_rows, k.wave_rows, &k.ids) == (cols, spec_rows, env_rows, wave_rows, &key.ids)
            });
        let min_gap = Duration::from_millis(33);
        if only_moved && self.last_key.as_ref() != Some(&key) && self.last_submit.elapsed() < min_gap {
            ctx.request_repaint_after(min_gap.saturating_sub(self.last_submit.elapsed()));
        } else if self.last_key.as_ref() != Some(&key)
            || (data_changed && self.last_submit.elapsed() > Duration::from_millis(120))
        {
            self.generation += 1;
            self.renderer.submit(Request {
                generation: self.generation,
                cols,
                spec_rows,
                env_rows,
                wave_rows,
                view: view.clone(),
                tracks: self.sources(),
            });
            self.last_key = Some(key);
            self.last_versions = versions;
            self.last_submit = Instant::now();
            self.last_complete = false;
        } else if data_changed {
            ctx.request_repaint_after(Duration::from_millis(130));
        }
        if let Some(out) = self.renderer.poll() {
            if out.generation >= self.shown_generation {
                self.shown_generation = out.generation;
                self.shown_view = Some((out.view, out.cols));
                if out.generation == self.generation {
                    self.last_complete = out.complete;
                }
                match &mut self.texture {
                    Some(t) => t.set(out.image, TextureOptions::NEAREST),
                    None => self.texture = Some(ctx.load_texture("spectrogram", out.image, TextureOptions::NEAREST)),
                }
            }
        }
    }

    fn paint_overview_bar(painter: &egui::Painter, visuals: &egui::Visuals, bar_rect: Rect, bar_resp: &egui::Response, timeline: Option<f64>, view: &View, cols: usize, light: bool, bar_h: f32) {
        let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
        painter.rect_filled(bar_rect, 4.0, track);
        if let Some(len) = timeline {
            let (v0, v1) = (view.column_time(0, cols), view.column_time(cols, cols));
            let w = bar_rect.width() as f64;
            let x0 = ((v0 / len).clamp(0.0, 1.0) * w) as f32;
            let x1 = ((v1 / len).clamp(0.0, 1.0) * w) as f32;
            let width = (x1 - x0).max(6.0).min(bar_rect.width());
            let left = (bar_rect.left() + x0).min(bar_rect.right() - width);
            let active = bar_resp.hovered() || bar_resp.dragged();
            let base = visuals.selection.bg_fill;
            let color = if active {
                Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
            } else {
                base
            };
            painter.rect_filled(Rect::from_min_size(Pos2::new(left, bar_rect.top()), Vec2::new(width, bar_h)), 4.0, color);
        }
    }

    fn paint_time_ruler(painter: &egui::Painter, view: &View, cols: usize, area: Rect, full: Rect, time_x: &dyn Fn(f64) -> f32, ppp: f32, grid_lines: bool, grid: Color32, weak: Color32, text_color: Color32, mono: &FontId) {
        let min_gap = 110.0 * view.step * ppp as f64;
        let nice = [
            0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0,
            300.0, 600.0, 900.0, 1800.0, 3600.0,
        ];
        let interval = nice.iter().copied().find(|v| *v >= min_gap).unwrap_or(7200.0);
        let t0 = view.column_time(0, cols);
        let t1 = view.column_time(cols, cols);
        let mut k = (t0 / interval).floor() as i64;
        while (k as f64) * interval <= t1 {
            let t = k as f64 * interval;
            k += 1;
            let x = time_x(t);
            if x < area.left() || x > area.right() {
                continue;
            }
            if grid_lines {
                painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, grid));
            }
            painter.line_segment([Pos2::new(x, full.top() + RULER_H - 5.0), Pos2::new(x, full.top() + RULER_H)], Stroke::new(1.0, weak));
            painter.text(Pos2::new(x + 3.0, full.top() + 3.0), Align2::LEFT_TOP, format_time(t, interval < 1.0), mono.clone(), text_color);
        }
    }

    fn paint_freq_axis(painter: &egui::Painter, view: &View, area: Rect, full: Rect, spec_rect: Rect, stack_bottom: f32, btn_right: f32, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32) {
        let spec_h = spec_rect.height() as f64;
        let (fa, fb) = (view.freq_at(0.0), view.freq_at(1.0));
        let (vis_lo, vis_hi) = (fa.min(fb), fa.max(fb));
        let linear_ticks = |lo: f64, hi: f64| -> Vec<f64> {
            let step = nice_step((hi - lo) * 45.0 / spec_h.max(1.0));
            let first = (lo / step).ceil() as i64;
            (first..).map(|i| i as f64 * step).take_while(|f| *f <= hi).filter(|f| *f > 0.0 && *f < view.fmax).collect()
        };
        let ticks: Vec<f64> = if view.log_freq {
            let in_view = |f: &f64| *f >= vis_lo && *f <= vis_hi && *f < view.fmax;
            let base: Vec<f64> = [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0].into_iter().filter(in_view).collect();
            if base.len() >= 3 {
                base
            } else {
                let fine: Vec<f64> = (0..6)
                    .flat_map(|d| [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0].map(|m| m * 10f64.powi(d)))
                    .filter(in_view)
                    .collect();
                if fine.len() >= 3 { fine } else { linear_ticks(vis_lo, vis_hi) }
            }
        } else {
            linear_ticks(vis_lo, vis_hi)
        };
        for f in ticks {
            let y = spec_rect.top() + (view.freq_to_v(f) * spec_h) as f32;
            painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(22)));
            Self::tick_label(painter, area, full.left() + btn_right, y, stack_bottom, format_freq(f), small, weak);
        }
        painter.text(Pos2::new(full.left() + 4.0, spec_rect.top() + 2.0), Align2::LEFT_TOP, "Hz", small.clone(), weak);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_note_marks(painter: &egui::Painter, view: &View, area: Rect, spec_rect: Rect, sb_rect: Rect, a: f64, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32, text_color: Color32, hover_y: Option<f32>, label_bg: Color32, label_fg: Color32) {
        const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
        let spec_h = spec_rect.height() as f64;
        let (fa, fb) = (view.freq_at(0.0), view.freq_at(1.0));
        let (vis_lo, vis_hi) = (fa.min(fb).max(16.0), fa.max(fb));
        let freq = |n: i32| a * 2f64.powf((n - 69) as f64 / 12.0);
        // Notes in the visible range, as (midi number, y).
        let notes: Vec<(i32, f32)> = (0..=140)
            .filter(|n| {
                let f = freq(*n);
                f >= 16.0 && f < view.fmax && f >= vis_lo && f <= vis_hi
            })
            .map(|n| (n, spec_rect.top() + (view.freq_to_v(freq(n)) * spec_h) as f32))
            .collect();
        let label_h = painter.layout_no_wrap("C4".to_owned(), small.clone(), Color32::WHITE).size().y;
        let need = label_h + 2.0;
        let plan = plan_note_marks(&notes, need);
        // The semitone nearest to the pointer, among all visible ones.
        let hot = hover_y.and_then(|py| notes.iter().copied().min_by(|a, b| (a.1 - py).abs().total_cmp(&(b.1 - py).abs()))).map(|(n, _)| n);
        let name_of = |n: i32| format!("{}{}", NAMES[n.rem_euclid(12) as usize], n / 12 - 1);
        for ((n, y), (tick, label)) in notes.iter().zip(plan) {
            if Some(*n) == hot {
                let hl = text_color;
                painter.line_segment([Pos2::new(area.right() - 12.0, *y), Pos2::new(area.right(), *y)], Stroke::new(2.0, hl));
            }
            let is_a = n.rem_euclid(12) == 9;
            if tick {
                let len = if is_a { 8.0 } else { 5.0 };
                painter.line_segment([Pos2::new(area.right() - len, *y), Pos2::new(area.right(), *y)], Stroke::new(1.0, tint(150)));
            }
            if label {
                let name = name_of(*n);
                painter.text(Pos2::new(sb_rect.right() + 4.0, *y), Align2::LEFT_CENTER, name, small.clone(), if is_a { text_color } else { weak });
            }
        }
        // Line across the spectrogram and a label box for the hovered note.
        if let Some(n) = hot {
            let y = notes.iter().find(|(m, _)| *m == n).map(|(_, y)| *y).unwrap_or(0.0);
            let line = if text_color.r() > 128 { Color32::from_white_alpha(200) } else { Color32::from_black_alpha(200) };
            painter.with_clip_rect(spec_rect).line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, line));
            let galley = painter.layout_no_wrap(format!("{}  {:.1} Hz", name_of(n), freq(n)), small.clone(), label_fg);
            let size = galley.size() + Vec2::new(10.0, 6.0);
            let top = (y - size.y / 2.0).min(spec_rect.bottom() - size.y).max(spec_rect.top());
            let r = Rect::from_min_size(Pos2::new(area.right() - size.x - 18.0, top), size);
            painter.rect_filled(r, 4.0, label_bg);
            if label_fg.r() < 128 {
                painter.rect_stroke(r, 4.0, Stroke::new(1.0, Color32::from_black_alpha(40)), egui::StrokeKind::Inside);
            }
            painter.galley(r.min + Vec2::new(5.0, 3.0), galley, label_fg);
        }
    }

    fn paint_freq_scrollbar(&self, painter: &egui::Painter, visuals: &egui::Visuals, light: bool, sb_rect: Rect, sb_resp: &egui::Response) {
        let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
        painter.rect_filled(sb_rect, 5.0, track);
        let thumb = freq_thumb(sb_rect, self.cfg.freq_zoom, self.cfg.freq_scroll, self.cfg.low_frequencies_at_top);
        let base = visuals.selection.bg_fill;
        let color = if sb_resp.hovered() || sb_resp.dragged() {
            Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
        } else {
            base
        };
        painter.rect_filled(thumb, 5.0, color);
    }

    /// Small clickable icon (or tiny text without icons), highlighted when `active`. True when clicked.
    #[allow(clippy::too_many_arguments)]
    /// Axis-scale toggle drawn as a vector curve: a straight line (linear) or a logarithmic curve.
    fn toggle_icon(ui: &mut egui::Ui, painter: &egui::Painter, visuals: &egui::Visuals, rect: Rect, id: &str, log_curve: bool, tip: &str) -> bool {
        let (resp, color) = Self::gutter_button(ui, painter, visuals, rect, id, tip);
        let inner = rect.shrink(4.5);
        let pts: Vec<Pos2> = if log_curve {
            const K: f32 = 20.0;
            (0..=16)
                .map(|i| {
                    let x = i as f32 / 16.0;
                    let y = (1.0 + K * x).ln() / (1.0 + K).ln();
                    Pos2::new(inner.left() + x * inner.width(), inner.bottom() - y * inner.height())
                })
                .collect()
        } else {
            vec![inner.left_bottom(), inner.right_top()]
        };
        painter.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
        resp.clicked()
    }

    /// The permanent button background of the small gutter buttons; returns the response and the icon colour.
    fn gutter_button(ui: &mut egui::Ui, painter: &egui::Painter, visuals: &egui::Visuals, rect: Rect, id: &str, tip: &str) -> (egui::Response, Color32) {
        let resp = ui.interact(rect, ui.scope_id().with(id), Sense::click()).on_hover_text(tip);
        let hovered = resp.hovered();
        let w = if resp.is_pointer_button_down_on() { &visuals.widgets.active } else if hovered { &visuals.widgets.hovered } else { &visuals.widgets.inactive };
        painter.rect_filled(rect, 4.0, w.weak_bg_fill);
        if w.bg_stroke.width > 0.0 {
            painter.rect_stroke(rect, 4.0, w.bg_stroke, egui::StrokeKind::Inside);
        }
        let base = icons::icon_color(icons::CYAN, visuals.text_color());
        let color = if hovered { visuals.strong_text_color() } else { base.gamma_multiply(0.85) };
        (resp, color)
    }

    /// Bottom edge of the label + gutter button stack at the top of a pane with `n` button slots in use (the pane
    /// top when nothing is stacked).
    fn stack_bottom(pane: Rect, n: usize) -> f32 {
        if n == 0 { pane.top() } else { slot_top(pane.top(), n - 1) + GB }
    }

    fn preset_tip(&self, x: u32) -> String {
        // The lowest rate among the open tracks, for the presets above its Nyquist frequency.
        let low = self.tracks.iter().flatten().map(|t| t.source.rate()).min();
        let mut tip = trf!("Show 0-{khz} kHz", khz = x / 1000);
        if let Some(rate) = low.filter(|r| r / 2 < x) {
            let (rate_khz, nyquist_khz) = (rate as f64 / 1000.0, rate as f64 / 2000.0);
            tip.push('\n');
            tip += &trf!("A track is {rate_khz} kHz: it has nothing above {nyquist_khz} kHz", rate_khz, nyquist_khz);
        }
        tip
    }

    fn apply_preset(&mut self, x: u32) {
        self.cfg.max_frequency = x;
        self.cfg.freq_zoom = 0;
        self.cfg.freq_scroll = 0.0;
    }

    /// Gutter button with a short text, highlighted when `selected`.
    #[allow(clippy::too_many_arguments)]
    fn text_button(ui: &mut egui::Ui, painter: &egui::Painter, visuals: &egui::Visuals, rect: Rect, id: &str, label: &str, selected: bool, tip: &str) -> egui::Response {
        let (resp, color) = Self::gutter_button(ui, painter, visuals, rect, id, tip);
        if selected {
            painter.rect_filled(rect, 4.0, visuals.selection.bg_fill);
        }
        let c = if selected { visuals.selection.stroke.color } else { color };
        painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), c);
        resp
    }

    /// Right-aligned scale tick label in the gutter; skipped only when it would really overlap the label/button
    /// stack (which ends at `stack_bottom` and reaches right to `btn_right`, an absolute x).
    #[allow(clippy::too_many_arguments)]
    fn tick_label(painter: &egui::Painter, area: Rect, btn_right: f32, y: f32, stack_bottom: f32, text: String, small: &FontId, weak: Color32) {
        let galley = painter.layout_no_wrap(text, small.clone(), weak);
        let left = area.left() - 6.0 - galley.size().x;
        if left < btn_right + 2.0 && y - galley.size().y / 2.0 < stack_bottom + 1.0 {
            return;
        }
        painter.galley(Pos2::new(area.left() - 6.0 - galley.size().x, y - galley.size().y / 2.0), galley, weak);
    }

    /// Flip-vertical button: a dashed mirror axis with a triangle above (pointing up) and one below (pointing
    /// down); the filled triangle shows the state (top = normal, bottom = flipped). True when clicked.
    fn flip_button(ui: &mut egui::Ui, painter: &egui::Painter, visuals: &egui::Visuals, rect: Rect, id: &str, flipped: bool, tip: &str) -> bool {
        let (resp, color) = Self::gutter_button(ui, painter, visuals, rect, id, tip);
        let c = rect.center();
        let stroke = Stroke::new(1.2, color);
        // Dashed axis.
        let half = 6.5;
        let mut x = c.x - half;
        while x < c.x + half {
            painter.line_segment([Pos2::new(x, c.y), Pos2::new((x + 2.0).min(c.x + half), c.y)], stroke);
            x += 3.5;
        }
        let (hw, h, gap) = (3.5, 4.5, 1.5);
        let up = vec![Pos2::new(c.x, c.y - gap - h), Pos2::new(c.x - hw, c.y - gap), Pos2::new(c.x + hw, c.y - gap)];
        let down = vec![Pos2::new(c.x, c.y + gap + h), Pos2::new(c.x - hw, c.y + gap), Pos2::new(c.x + hw, c.y + gap)];
        for (pts, filled) in [(up, !flipped), (down, flipped)] {
            if filled {
                painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
            } else {
                painter.add(egui::Shape::closed_line(pts, stroke));
            }
        }
        resp.clicked()
    }

    /// Waveform scale: the centre line, lines at +-0.5 (-6 dBFS) and the "wave" label.
    fn paint_wave_scale(painter: &egui::Painter, area: Rect, full: Rect, wave_rect: Rect, stack_bottom: f32, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32) {
        let (mid, half) = (wave_rect.center().y, wave_rect.height() / 2.0);
        painter.line_segment([Pos2::new(area.left(), mid), Pos2::new(area.right(), mid)], Stroke::new(1.0, tint(40)));
        for y in [mid - 0.5 * half, mid + 0.5 * half] {
            painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(18)));
            if wave_rect.height() > 60.0 {
                Self::tick_label(painter, area, full.left() + 4.0 + GB, y, stack_bottom, "-6".to_string(), small, weak);
            }
        }
        painter.text(Pos2::new(full.left() + 4.0, wave_rect.top() + 2.0), Align2::LEFT_TOP, tr("wave"), small.clone(), weak);
    }

    fn paint_freq_zoom_buttons(&self, painter: &egui::Painter, visuals: &egui::Visuals, light: bool, rects: &[Rect; 2], resps: &[egui::Response; 2], text_color: Color32) {
        let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
        let base = visuals.selection.bg_fill;
        let enabled = [self.cfg.freq_zoom < 10, self.cfg.freq_zoom > 0];
        for (i, (rect, glyph, plain)) in [(rects[0], icons::PLUS, "+"), (rects[1], icons::MINUS, "\u{2212}")].into_iter().enumerate() {
            let fill = if enabled[i] && resps[i].hovered() {
                Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
            } else {
                track
            };
            painter.rect_filled(rect, 5.0, fill);
            let c = if enabled[i] { text_color } else { text_color.gamma_multiply(0.35) };
            let (txt, font) = if icons::icons_shown() { (glyph, FontId::proportional(12.0)) } else { (plain, FontId::proportional(13.0)) };
            painter.text(rect.center(), Align2::CENTER_CENTER, txt, font, c);
        }
    }

    fn paint_level_meter_scale(painter: &egui::Painter, view: &View, area: Rect, full: Rect, env_rect: Rect, stack_bottom: f32, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32) {
            // (dB label, bar height as a fraction of the strip, label always shown)
            let marks: Vec<(f32, f32, bool)> = if view.meter_linear {
                // Linear amplitude: the lines at 0.75, 0.5 and 0.25, labelled with their level in dB.
                [0.75f32, 0.5, 0.25].into_iter().map(|a| (20.0 * a.log10(), a, a == 0.5)).collect()
            } else {
                [-12.0f32, -24.0, -36.0, -48.0].into_iter().map(|db| (db, (db + render::ENV_RANGE_DB) / render::ENV_RANGE_DB, db as i32 % 24 == 0)).collect()
            };
            for (db, f, always) in marks {
                let frac = f * env_rect.height();
                let y = if view.meter_down { env_rect.top() + frac } else { env_rect.bottom() - frac };
                painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(18)));
                if env_rect.height() > 60.0 || always {
                    let label = if (db - db.round()).abs() < 0.05 { format!("{db:.0}") } else { format!("{db:.1}") };
                    Self::tick_label(painter, area, full.left() + 4.0 + GB, y, stack_bottom, label, small, weak);
                }
            }
            painter.text(Pos2::new(full.left() + 4.0, env_rect.top() + 2.0), Align2::LEFT_TOP, "dB", small.clone(), weak);
    }

    /// The highlight of an action: the range it compares (`span`, search and pitch match), a line at `p.x` (the time
    /// `t`) and a label with the action's icon, the time and the range length. Drawn at the mouse while the action
    /// waits for a click (`opacity` 1) and fading out after it ran (`opacity` from 1 to 0).
    #[allow(clippy::too_many_arguments)]
    fn paint_pick_preview(painter: &egui::Painter, area: Rect, pick: Pick, range: Option<(f64, f64)>, t: f64, p: Pos2, opacity: f32, time_x: &dyn Fn(f64) -> f32, font: &FontId, light: bool) {
        let c = match (pick, light) {
            (Pick::Cut, true) => Color32::from_rgb(0xC2, 0x41, 0x0C),
            (Pick::Cut, false) => icons::AMBER,
            (Pick::Search(_), true) => Color32::from_rgb(0x0E, 0x74, 0x90),
            (Pick::Search(_), false) => icons::CYAN,
            (Pick::MatchPitch, true) => Color32::from_rgb(0x6D, 0x28, 0xD9),
            (Pick::MatchPitch, false) => icons::VIOLET,
            (Pick::MatchFx { .. }, true) => Color32::from_rgb(0x15, 0x80, 0x3D),
            (Pick::MatchFx { .. }, false) => icons::GREEN,
        }
        .gamma_multiply(opacity);
        let base = c;
        if let Some((ra, rb)) = range {
            let (x0, x1) = (time_x(ra).max(area.left()), time_x(rb).min(area.right()));
            if x1 > x0 {
                painter.rect_filled(Rect::from_min_max(Pos2::new(x0, area.top()), Pos2::new(x1, area.bottom())), 0.0, base.gamma_multiply(0.12));
            }
            for ex in [time_x(ra), time_x(rb)] {
                if ex >= area.left() && ex <= area.right() {
                    painter.line_segment([Pos2::new(ex, area.top()), Pos2::new(ex, area.bottom())], Stroke::new(1.0, c));
                }
            }
        }
        if p.x >= area.left() && p.x <= area.right() {
            painter.line_segment([Pos2::new(p.x, area.top()), Pos2::new(p.x, area.bottom())], Stroke::new(1.0, c));
        }
        let mut text = format_time(t, true);
        if let Some((ra, rb)) = range {
            text = format!("{text} \u{b7} {}", format_span(rb - ra));
        }
        let galley = painter.layout_no_wrap(icons::prefixed(pick.icon(), &text), font.clone(), c);
        let x = if p.x + 8.0 + galley.size().x + 6.0 > area.right() { p.x - 8.0 - galley.size().x - 6.0 } else { p.x + 8.0 };
        let r = Rect::from_min_size(Pos2::new(x, p.y - galley.size().y - 8.0), galley.size() + Vec2::new(6.0, 2.0));
        if r.right() >= area.left() && r.left() <= area.right() {
            paint_label_box_faded(painter, r, light, opacity);
            painter.galley(r.min + Vec2::new(3.0, 1.0), galley, c);
        }
    }

    /// Frame-based editing, zoomed in so that a frame is at least 6 pixels wide: thin lines at the output frame
    /// boundaries.
    /// Whether the frame boundaries are drawn: frame mode is on and a frame is at least 6 pixels wide.
    fn frame_lines_visible(&self, view: &View) -> bool {
        self.frames().is_some_and(|g| g.duration() / view.step >= 6.0)
    }

    /// The frame boundaries as thin lines over the comparison.
    fn paint_frames(&self, painter: &egui::Painter, area: Rect, view: &View, cols: usize, time_x: &dyn Fn(f64) -> f32, light: bool) {
        if !self.frame_lines_visible(view) {
            return;
        }
        let Some(grid) = self.frames() else { return };
        let d = grid.duration();
        let painter = painter.with_clip_rect(area);
        let (t0, t1) = (view.column_time(0, cols), view.column_time(cols, cols));
        let m0 = (t0 / d).floor().max(0.0) as usize;
        let m1 = (t1 / d).ceil().max(0.0) as usize;
        let line = if light { Color32::from_black_alpha(28) } else { Color32::from_white_alpha(28) };
        for m in m0..=m1 {
            let x = time_x(m as f64 * d);
            painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, line));
        }
    }

    /// The strip in its band above the panes with each frame's fate (copied, in grey, or re-encoded, in amber; both
    /// alternate between two shades by frame index), at every zoom level, with a tooltip. `strip` is the band's rect
    /// (the panes' width).
    #[allow(clippy::too_many_arguments)]
    fn paint_frame_strip(&mut self, ctx: &egui::Context, painter: &egui::Painter, strip: Rect, view: &View, cols: usize, ppp: f32, time_x: &dyn Fn(f64) -> f32, light: bool) {
        let Some(grid) = self.frames() else { return };
        let d = grid.duration();
        let Some(plan) = self.frame_plan_for(grid) else { return };
        let painter = painter.with_clip_rect(strip);
        let (t0, t1) = (view.column_time(0, cols), view.column_time(cols, cols));
        let m0 = (t0 / d).floor().max(0.0) as usize;
        let m1 = ((t1 / d).ceil().max(0.0) as usize).min(plan.actions.len().saturating_sub(1));
        let copy_shades = if light { [Color32::from_gray(120), Color32::from_gray(160)] } else { [Color32::from_gray(110), Color32::from_gray(150)] };
        let amber = |a: u8| Color32::from_rgba_unmultiplied(icons::AMBER.r(), icons::AMBER.g(), icons::AMBER.b(), a);
        let encoded = [amber(200), amber(130)];
        let is_encode = |a: &crate::frames::FrameAction| matches!(a, crate::frames::FrameAction::Encode);
        if !plan.actions.is_empty() && m0 <= m1 {
            if d / view.step >= 6.0 {
                for m in m0..=m1 {
                    let color = if is_encode(&plan.actions[m]) { encoded[m % 2] } else { copy_shades[m % 2] };
                    let (x, x1) = (time_x(m as f64 * d), time_x((m + 1) as f64 * d));
                    painter.rect_filled(Rect::from_min_max(Pos2::new(x, strip.top()), Pos2::new(x1, strip.bottom())), 0.0, color);
                }
            } else {
                // Narrower than 6 px: one state per pixel column (0 nothing, 1 copy, 2 re-encoded), runs drawn as one rect.
                let col_of = |t: f64| (t - view.pos) / view.step + (cols / 2) as f64;
                let mut state = vec![0u8; cols];
                for m in m0..=m1 {
                    let (a, b) = (col_of(m as f64 * d), col_of((m + 1) as f64 * d));
                    let c0 = a.floor().max(0.0) as usize;
                    let c1 = ((b.ceil() as i64 - 1).max(c0 as i64) as usize).min(cols - 1);
                    if c0 >= cols {
                        continue;
                    }
                    let v = if is_encode(&plan.actions[m]) { 2 } else { 1 };
                    for s in &mut state[c0..=c1] {
                        *s = (*s).max(v);
                    }
                }
                let mut c = 0;
                while c < cols {
                    let v = state[c];
                    let mut e = c;
                    while e + 1 < cols && state[e + 1] == v {
                        e += 1;
                    }
                    if v != 0 {
                        let color = if v == 2 { encoded[0] } else { copy_shades[0] };
                        let (x, x1) = (strip.left() + c as f32 / ppp, strip.left() + (e + 1) as f32 / ppp);
                        painter.rect_filled(Rect::from_min_max(Pos2::new(x, strip.top()), Pos2::new(x1, strip.bottom())), 0.0, color);
                    }
                    c = e + 1;
                }
            }
        }
        // Tooltip of the frame under the pointer in the strip.
        if let Some(p) = ctx.input(|i| i.pointer.hover_pos()).filter(|p| strip.contains(*p)) {
            let t = view.pos + ((p.x - strip.left()) as f64 * ppp as f64 - (cols / 2) as f64) * view.step;
            let m = (t / d).floor();
            if m >= 0.0 {
                let m = m as usize;
                if let Some(action) = plan.actions.get(m) {
                    let text = match action {
                        crate::frames::FrameAction::Copy(n) => trf!("Frame {m}\ncopy of source frame {n}", m, n),
                        crate::frames::FrameAction::CopyOriginal(n) => trf!("Frame {m}\ncopy of original frame {n}", m, n),
                        crate::frames::FrameAction::Encode => trf!("Frame {m}\nre-encoded", m),
                    };
                    egui::Tooltip::always_open(ctx.clone(), painter.layer_id(), egui::Id::unique("frame_strip_tip"), egui::PopupAnchor::Pointer).show(|ui| {
                        ui.label(text);
                    });
                }
            }
        }
    }

    /// The plan of the output frames for the current edit (see `frames::plan`), made again only when the edit, the
    /// grid or the second track's length changed.
    pub(super) fn frame_plan_for(&mut self, grid: crate::frames::FrameGrid) -> Option<&FramePlan> {
        let len = self.tracks[1].as_ref().and_then(super::Track::duration)?;
        let fills = self.fill_copy();
        let fresh = self.frame_plan.as_ref().is_some_and(|p| p.grid == grid && p.len == len && p.fills == fills && p.edit == self.edit);
        if !fresh {
            let d = grid.duration();
            let source_frames = (((len - grid.phase) / d).floor().max(0.0)) as usize + grid.lead;
            let end = track_bounds(&self.edit, crate::config::StretchMode::Untouched, self.ratio, len).1;
            let actions = crate::frames::plan_with_fills(&self.edit, &grid, source_frames, end, fills);
            self.frame_plan = Some(FramePlan { edit: self.edit.clone(), grid, len, fills, actions });
        }
        self.frame_plan.as_ref()
    }

    fn paint_position_lines(&self, painter: &egui::Painter, area: Rect, ruler_bottom: f32, col_x: &dyn Fn(f64) -> f32, cols: usize, light: bool) {
        let cx = col_x((cols / 2) as f64);
        if self.cfg.show_position_line {
            let c = if light { Color32::from_black_alpha(170) } else { Color32::from_white_alpha(190) };
            painter.line_segment([Pos2::new(cx, area.top()), Pos2::new(cx, area.bottom())], Stroke::new(1.0, c));
            painter.add(egui::Shape::convex_polygon(
                vec![Pos2::new(cx - 4.0, ruler_bottom - 5.0), Pos2::new(cx + 4.0, ruler_bottom - 5.0), Pos2::new(cx, ruler_bottom)],
                c,
                Stroke::NONE,
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Draws the cuts; returns the labels of the gaps (cut index and rectangle), which can be clicked.
    fn paint_cuts(&self, painter: &egui::Painter, area: Rect, bar_rect: Rect, timeline: Option<f64>, time_x: &dyn Fn(f64) -> f32, light: bool, small: &FontId) -> Vec<(usize, Rect)> {
        let marker = if light { Color32::from_rgb(0xC2, 0x41, 0x0C) } else { icons::AMBER };
        let overlap_color = if light { Color32::from_rgb(0x03, 0x69, 0xA1) } else { icons::SKY };
        let edit = &self.edit;
        let mut gap_labels = Vec::new();
        if edit.cuts.is_empty() && edit.head.is_none() && edit.tail.is_none() {
            return gap_labels;
        }
        let original_color = self.sample_colors(self.cfg.color_scheme, light)[0];
        let repeat_color = if light { Color32::from_rgb(0x7E, 0x22, 0xCE) } else { Color32::from_rgb(0xC0, 0x84, 0xFC) };
        // The active segment: a bar along the top edge.
        let clip = |x: f32| x.clamp(area.left(), area.right());
        let shown = if self.hover_t.is_some() { self.shift_target() } else { self.active };
        let (lo, hi) = edit.span(shown.min(edit.len() - 1));
        let x0 = if lo.is_finite() { clip(time_x(lo)) } else { area.left() };
        let x1 = if hi.is_finite() { clip(time_x(hi)) } else { area.right() };
        if x1 > x0 {
            painter.rect_filled(Rect::from_min_max(Pos2::new(x0, area.top()), Pos2::new(x1, area.top() + 3.0)), 0.0, overlap_color.gamma_multiply(0.7));
        }
        let line = Stroke::new(1.5, marker.gamma_multiply(0.85));
        let thin = Stroke::new(1.0, marker.gamma_multiply(0.7));
        let in_view = |x: f32| x >= area.left() && x <= area.right();
        let placed: std::cell::RefCell<Vec<Rect>> = std::cell::RefCell::new(Vec::new());
        let label = |text: String, x: f32, y: f32| -> Rect {
            let galley = painter.layout_no_wrap(text, small.clone(), marker);
            let tx = (x - galley.size().x / 2.0).clamp(area.left() + 10.0, (area.right() - galley.size().x - 10.0).max(area.left() + 10.0));
            let size = galley.size() + Vec2::new(16.0, 8.0);
            let mut placed = placed.borrow_mut();
            let mut row = 0.0;
            let r = loop {
                let r = Rect::from_min_size(Pos2::new(tx - 8.0, y + row), size);
                let hit = placed.iter().any(|p| p.intersects(r.expand2(Vec2::new(4.0, 0.0))));
                if !hit || r.bottom() + size.y + 3.0 > area.bottom() {
                    break r;
                }
                row += size.y + 3.0;
            };
            placed.push(r);
            paint_label_box(painter, r, light);
            painter.galley(Pos2::new(tx, r.top() + 4.0), galley, marker);
            r
        };
        let second_color = self.sample_colors(self.cfg.color_scheme, light)[2];
        let falling = Stroke::new(1.5, second_color.gamma_multiply(0.75));
        let rising = Stroke::new(1.5, second_color);
        let (curve_top, curve_bottom) = (area.top() + 4.0, area.top() + 32.0);
        let label_y = area.top() + 36.0;
        // A fade curve: the real gain sampled over `range`, clipped to the comparison area.
        let curve = |range: (f64, f64), gain: &dyn Fn(f64) -> f64, stroke: Stroke| {
            let (xa, xb) = (time_x(range.0), time_x(range.1));
            let (vl, vr) = (xa.max(area.left()), xb.min(area.right()));
            if !(xb > xa) || vr <= vl {
                return;
            }
            let n = (((vr - vl) / 2.0) as usize).clamp(16, 128);
            let points: Vec<Pos2> = (0..=n)
                .map(|i| {
                    let x = vl + (vr - vl) * i as f32 / n as f32;
                    let t = range.0 + (range.1 - range.0) * ((x - xa) / (xb - xa)) as f64;
                    let g = gain(t).clamp(0.0, 1.0) as f32;
                    Pos2::new(x, curve_bottom + (curve_top - curve_bottom) * g)
                })
                .collect();
            painter.add(egui::Shape::line(points, stroke));
        };
        // Where the first segment starts and the last one ends, when audio was removed there.
        let ends = [edit.head_fade().map(|f| (f.0, f, true)), edit.tail_fade().map(|f| (f.1, f, false))];
        for (t, fade, is_head) in ends.into_iter().flatten() {
            let x = time_x(t);
            if in_view(x) {
                painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], thin);
            }
            if is_head {
                curve(fade, &|t| edit.head_gain(t), rising);
            } else {
                curve(fade, &|t| edit.tail_gain(t), falling);
            }
            if let Some(len) = timeline {
                let m = bar_rect.left() + ((t / len).clamp(0.0, 1.0) as f32) * bar_rect.width();
                painter.line_segment([Pos2::new(m, bar_rect.top()), Pos2::new(m, bar_rect.bottom())], thin);
            }
        }
        for j in edit.joins() {
            let (xe, xs) = (time_x(j.e), time_x(j.s));
            match j.kind {
                crate::cut::JoinKind::Seamless | crate::cut::JoinKind::Joined => {
                    if in_view(xe) {
                        painter.line_segment([Pos2::new(xe, area.top()), Pos2::new(xe, area.bottom())], line);
                        painter.add(egui::Shape::convex_polygon(
                            vec![Pos2::new(xe - 4.0, area.bottom() + 5.0), Pos2::new(xe + 4.0, area.bottom() + 5.0), Pos2::new(xe, area.bottom())],
                            marker,
                            Stroke::NONE,
                        ));
                    }
                }
                crate::cut::JoinKind::Gap => {
                    let (l, r) = (clip(xe), clip(xs));
                    let tint = match j.mode {
                        crate::cut::GapMode::Silence => marker.gamma_multiply(0.16),
                        crate::cut::GapMode::Repeat => repeat_color.gamma_multiply(0.22),
                        crate::cut::GapMode::Original => original_color.gamma_multiply(0.2),
                    };
                    if r > l || in_view(xe) || in_view(xs) {
                        painter.rect_filled(Rect::from_min_max(Pos2::new(l, area.top()), Pos2::new(r.max(l + 1.0), area.bottom())), 0.0, tint);
                    }
                    for x in [xe, xs] {
                        if in_view(x) {
                            painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], thin);
                        }
                    }
                    // Gain curves: the left segment down, the right one up and, for the original, the fill.
                    curve(j.a_fade, &|t| j.out_gain(t), falling);
                    curve(j.b_fade, &|t| j.in_gain(t), rising);
                    if j.mode == crate::cut::GapMode::Original {
                        let range = (j.fill_in.0, j.fill_out.1);
                        curve(range, &|t| j.fill_gain(t), Stroke::new(1.5, original_color));
                    }
                    if let Some(rep) = j.repeat {
                        // Every copy has its own curve; the ones narrower than 2 px are not worth drawing.
                        for copy in 0..rep.count {
                            let range = rep.copy_range(copy);
                            if time_x(range.1) - time_x(range.0) >= 2.0 {
                                curve(range, &|t| rep.gain(copy, t), Stroke::new(1.5, repeat_color));
                            }
                        }
                    }
                    if r >= area.left() && l <= area.right() {
                        // `GapMode::label` is also written to project files, so the shown names are picked here.
                        let name = match j.mode {
                            crate::cut::GapMode::Repeat => tr("repeat"),
                            crate::cut::GapMode::Silence => tr("silence"),
                            crate::cut::GapMode::Original => tr("original"),
                        };
                        let mode = match j.repeat {
                            Some(rep) if rep.count > 1 => format!("{name} \u{d7}{}", rep.count),
                            _ => name.to_owned(),
                        };
                        let text = trf!("gap {ms} ms \u{b7} {mode}", ms = format!("{:.3}", (j.s - j.e) * 1000.0), mode);
                        let rect = label(text, (l + r) / 2.0, label_y);
                        painter.rect_stroke(rect, 5.0, Stroke::new(1.0, marker.gamma_multiply(0.6)), egui::StrokeKind::Inside);
                        gap_labels.push((j.index, rect));
                    }
                }
                crate::cut::JoinKind::Overlap => {
                    let (xl, xh) = (time_x(j.a_fade.0), time_x(j.a_fade.1));
                    let (l, r) = (clip(xl), clip(xh));
                    painter.rect_filled(Rect::from_min_max(Pos2::new(l, area.top()), Pos2::new(r.max(l + 1.0), area.bottom())), 0.0, overlap_color.gamma_multiply(0.18));
                    for x in [xl, xh] {
                        if in_view(x) {
                            painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], thin);
                        }
                    }
                    curve(j.a_fade, &|t| j.out_gain(t), falling);
                    curve(j.b_fade, &|t| j.in_gain(t), rising);
                    if r >= area.left() && l <= area.right() {
                        label(trf!("overlap {ms} ms", ms = format!("{:.3}", (j.e - j.s) * 1000.0)), (l + r) / 2.0, label_y);
                    }
                }
            }
            if let Some(len) = timeline {
                let bx = |t: f64| bar_rect.left() + ((t / len).clamp(0.0, 1.0) as f32) * bar_rect.width();
                match j.kind {
                    crate::cut::JoinKind::Seamless | crate::cut::JoinKind::Joined => {
                        painter.line_segment([Pos2::new(bx(j.e), bar_rect.top()), Pos2::new(bx(j.e), bar_rect.bottom())], Stroke::new(1.5, marker));
                    }
                    kind => {
                        let (a, b) = if kind == crate::cut::JoinKind::Gap { (j.e, j.s) } else { (j.a_fade.0, j.a_fade.1) };
                        let color = if kind == crate::cut::JoinKind::Gap { marker } else { overlap_color };
                        let (xa, xb) = (bx(a), bx(b));
                        painter.rect_filled(Rect::from_min_max(Pos2::new(xa, bar_rect.top()), Pos2::new(xb.max(xa + 2.0), bar_rect.bottom())), 1.0, color.gamma_multiply(0.6));
                        let m = bx(j.mid());
                        painter.line_segment([Pos2::new(m, bar_rect.top()), Pos2::new(m, bar_rect.bottom())], Stroke::new(1.5, marker));
                    }
                }
            }
        }
        gap_labels
    }

    /// Dashed lines where each shown track's audio starts and ends on the timeline. The second track's start and end
    /// that come from a deleted head or tail already have a line (see `paint_cuts`), so they are skipped here.
    fn paint_track_bounds(&self, painter: &egui::Painter, area: Rect, time_x: &dyn Fn(f64) -> f32, light: bool) {
        let [c1, _, c2] = self.sample_colors(self.cfg.color_scheme, light);
        let mut lines: Vec<(f64, Color32, f32)> = Vec::new();
        if self.is_shown(0) {
            if let Some(len) = self.tracks[0].as_ref().and_then(|t| t.duration()) {
                lines.push((0.0, c1, 0.0));
                lines.push((len, c1, 0.0));
            }
        }
        if self.is_shown(1) {
            if let Some(len) = self.tracks[1].as_ref().and_then(|t| t.duration()) {
                let (start, end) = track_bounds(&self.edit, self.cfg.stretch_mode, self.ratio, len);
                if self.edit.head.is_none() {
                    lines.push((start, c2, 10.0));
                }
                if self.edit.tail.is_none() {
                    lines.push((end, c2, 10.0));
                }
            }
        }
        // 4 px dash, 16 px gap (20% line, 80% gap); the second track is shifted half a period, from the same top y.
        for (t, color, offset) in lines {
            let x = time_x(t);
            if x >= area.left() && x <= area.right() {
                let points = [Pos2::new(x, area.top()), Pos2::new(x, area.bottom())];
                painter.extend(egui::Shape::dashed_line_with_offset(&points, Stroke::new(1.0, color.gamma_multiply(0.85)), &[4.0], &[16.0], offset));
            }
        }
    }

    fn paint_track_labels(&self, ui: &egui::Ui, ctx: &egui::Context, painter: &egui::Painter, area: Rect, light: bool, small: &FontId, label_text: Color32) -> Vec<(usize, Rect)> {
        let mut eyes = Vec::new();
        let mut y = area.top() + 8.0;
        let weak = label_text.gamma_multiply(0.6);
        let layout = |text: String, color: Color32| painter.layout_no_wrap(text, small.clone(), color);
        // The stream column starts at the same x for every track.
        let name_w = self.tracks.iter().flatten().map(|t| layout(t.name.clone(), label_text).size().x).fold(0.0, f32::max);
        for (i, track) in self.tracks.iter().enumerate() {
            let Some(track) = track else { continue };
            let [c1, _, c2] = self.sample_colors(self.cfg.color_scheme, light);
            let color = if i == 0 { c1 } else { c2 };
            // A hidden track's row is drawn weaker.
            let shown = self.is_shown(i);
            let (color, label_text, weak) = if shown { (color, label_text, weak) } else { (color.gamma_multiply(0.45), label_text.gamma_multiply(0.5), weak.gamma_multiply(0.5)) };
            let name = layout(track.name.clone(), label_text);
            let stream = layout(track.stream.summary(), label_text);
            let matched = track.matched.as_ref().map(|m| layout(m.describe(&track.stream), weak));
            let stream_x = 41.0 + name_w + 18.0;
            let matched_x = stream_x + stream.size().x + 18.0;
            let text_w = matched.as_ref().map_or(stream_x + stream.size().x, |m| matched_x + m.size().x);
            let waiting = track.awaiting_downmix.then(|| layout(tr("waiting for the downmix choice").to_owned(), weak));
            let text_w = waiting.as_ref().map_or(text_w, |w| text_w.max(matched_x + w.size().x));
            let mut h = name.size().y + 8.0;
            let progress = track.progress.as_ref().filter(|p| !p.is_finished());
            if progress.is_some() {
                h += 14.0;
            }
            let width = (text_w + 7.0).max(if progress.is_some() { 260.0 } else { 0.0 });
            let bg = Rect::from_min_size(Pos2::new(area.left() + 8.0, y), Vec2::new(width, h));
            paint_label_box(&painter, bg, light);
            // The eye is drawn with any icon setting; it is greyed out when this track cannot be hidden.
            let eye_rect = Rect::from_min_size(bg.min + Vec2::new(2.0, 0.0), Vec2::new(20.0, 20.0));
            let can = !shown || self.can_hide(i);
            let eye_color = if can { label_text } else { label_text.gamma_multiply(0.4) };
            painter.text(Pos2::new(bg.min.x + 12.0, bg.min.y + 4.0 + 6.5), Align2::CENTER_CENTER, if shown { icons::EYE } else { icons::EYE_OFF }, small.clone(), eye_color);
            eyes.push((i, eye_rect));
            painter.rect_filled(Rect::from_min_size(bg.min + Vec2::new(26.0, 7.0), Vec2::splat(9.0)), 2.0, color);
            painter.galley(bg.min + Vec2::new(41.0, 4.0), name, label_text);
            painter.galley(bg.min + Vec2::new(stream_x, 4.0), stream, label_text);
            if let Some(w) = waiting {
                painter.galley(bg.min + Vec2::new(matched_x, 4.0), w, icons::ORANGE);
            }
            if let Some(m) = matched {
                painter.galley(bg.min + Vec2::new(matched_x, 4.0), m, weak);
            }
            if let Some(p) = progress {
                let bar = Rect::from_min_size(bg.min + Vec2::new(8.0, h - 12.0), Vec2::new(width - 16.0, 6.0));
                painter.rect_filled(bar, 3.0, Color32::from_white_alpha(40));
                match p.fraction() {
                    Some(f) => {
                        painter.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * f, bar.height())), 3.0, color);
                    }
                    None => {
                        let t = ui.input(|i| i.time) as f32;
                        let seg = bar.width() * 0.25;
                        let x = bar.left() + ((t * 0.6).fract() * (bar.width() + seg)) - seg;
                        let r = Rect::from_min_max(Pos2::new(x.max(bar.left()), bar.top()), Pos2::new((x + seg).min(bar.right()), bar.bottom()));
                        painter.rect_filled(r, 3.0, color);
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            if let Some(err) = track.progress.as_ref().and_then(|p| p.error()).filter(|e| e != "cancelled") {
                painter.text(bg.right_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, icons::prefixed(icons::TRIANGLE_ALERT, &err.to_string()), small.clone(), icons::ORANGE);
            }
            y += h + 6.0;
        }
        eyes
    }

    fn paint_cursor_readout(painter: &egui::Painter, response: &egui::Response, area: Rect, spec_rect: Rect, env_rect: Rect, wave_rect: Rect, view: &View, cols: usize, ppp: f32, mono: &FontId, light: bool, label_bg: Color32, label_text: Color32) {
        if let Some(p) = response.hover_pos().filter(|p| area.contains(*p)) {
            let c = (p.x - area.left()) as f64 * ppp as f64;
            let t = view.pos + (c - (cols / 2) as f64) * view.step;
            let mut text = format_time(t, true);
            if p.y >= spec_rect.top() && p.y < spec_rect.bottom() {
                let f = view.freq_at(((p.y - spec_rect.top()) / spec_rect.height()) as f64);
                text += &format!("   {} Hz", f.round());
            }
            else if env_rect.height() > 0.0 && p.y >= env_rect.top() && p.y < env_rect.bottom() {
                let frac = if view.meter_down { (p.y - env_rect.top()) / env_rect.height() } else { (env_rect.bottom() - p.y) / env_rect.height() };
                let frac = frac.clamp(0.0, 1.0);
                let db = if view.meter_linear {
                    if frac <= 0.0 { f32::NEG_INFINITY } else { 20.0 * frac.log10() }
                } else {
                    frac * render::ENV_RANGE_DB - render::ENV_RANGE_DB
                };
                if db == f32::NEG_INFINITY {
                    text += "   -inf dB";
                } else {
                    text += &format!("   {db:.1} dB");
                }
            } else if wave_rect.height() > 0.0 && p.y >= wave_rect.top() && p.y < wave_rect.bottom() {
                // Amplitude at the pointer height; the pane's half-height is full scale.
                let half = wave_rect.height() / 2.0;
                let off = (wave_rect.center().y - p.y).abs();
                if off < 0.5 {
                    text += "   -inf dBFS";
                } else {
                    text += &format!("   {:.1} dBFS", 20.0 * (off / half).min(1.0).log10());
                }
            }
            let galley = painter.layout_no_wrap(text, mono.clone(), if light { Color32::from_gray(30) } else { Color32::from_gray(235) });
            let r = Rect::from_min_size(area.right_top() + Vec2::new(-galley.size().x - 18.0, 8.0), galley.size() + Vec2::new(10.0, 6.0));
            painter.rect_filled(r, 4.0, label_bg);
            if light {
                painter.rect_stroke(r, 4.0, Stroke::new(1.0, Color32::from_black_alpha(40)), egui::StrokeKind::Inside);
            }
            painter.galley(r.min + Vec2::new(5.0, 3.0), galley, label_text);
        }
    }

    /// The Steps button: how far the movement keys move the timeline and the second track.
    fn steps_menu(&mut self, ui: &mut egui::Ui) {
        let steps = format!("{} / {} / {} / {}", self.step_text(0), self.step_text(1), self.step_text(2), self.step_text(3));
        ui.menu_button(rich(icons::MOVE_HORIZONTAL, icons::ORANGE, tr("Steps"), ui), |ui| {
            ui.horizontal(|ui| {
                let mut unit = self.cfg.step_unit;
                ui.selectable_value(&mut unit, StepUnit::Columns, tr("Columns"))
                    .on_hover_text(tr("The steps follow the time zoom"));
                ui.selectable_value(&mut unit, StepUnit::Ms, tr("Milliseconds"))
                    .on_hover_text(tr("The steps stay the same at any zoom"));
                self.set_step_unit(unit);
            });
            ui.add_space(4.0);
            let (suffix, max) = match self.cfg.step_unit {
                StepUnit::Columns => (format!(" {}", tr("col")), 1_000_000.0),
                StepUnit::Ms => (" ms".to_owned(), 3_600_000.0),
            };
            let col_ms = self.step() * 1000.0;
            egui::Grid::new("steps_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                for (i, keys) in [tr("Left / Right"), tr("Up / Down"), "PgUp / PgDn", "[ / ]"].iter().enumerate() {
                    ui.label(RichText::new(*keys).strong());
                    let v = &mut self.cfg.move_steps[i];
                    let speed = (*v * 0.02).max(0.01);
                    ui.add(egui::DragValue::new(v).range(0.001..=max).speed(speed).max_decimals(3).suffix(&suffix));
                    let other = match self.cfg.step_unit {
                        StepUnit::Columns => format_ms(*v * col_ms),
                        StepUnit::Ms => trf!("{n} columns", n = trim_num(*v / col_ms)),
                    };
                    ui.label(RichText::new(format!("= {other}")).weak());
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            ui.label(RichText::new(tr("With Shift the same keys move the second track.")).small().weak());
            if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, tr("Default: 1 / 10 / 100 / 1000 columns"), ui)).clicked() {
                self.cfg.step_unit = StepUnit::Columns;
                self.cfg.move_steps = crate::config::DEFAULT_MOVE_STEPS;
            }
        })
        .response
        .on_hover_text(trf!("How far the movement keys move: {steps}", steps));
    }

    /// Master volume: speaker icon (click toggles mute) and a slider; applies to the playback output at once.
    fn volume_control(&mut self, ui: &mut egui::Ui) {
        let mut db = self.cfg.play_volume_db;
        let muted = self.muted;
        let glyph = if muted || db <= -40.0 { icons::VOLUME_X } else { icons::VOLUME_2 };
        let mute_tip = if muted { tr("Unmute") } else { tr("Mute") };
        let tip = trf!("Playback volume: {db} dB (does not affect the export). Double-click: 0 dB", db = format!("{db:+.0}"));
        let mut toggle = false;
        ui.spacing_mut().item_spacing.x = 4.0;
        if icons::icons_shown() {
            let b = egui::Button::new(icons::icon(glyph, icons::GREEN)).frame(false);
            toggle |= ui.add(b).on_hover_text(mute_tip).clicked();
        } else {
            toggle |= ui.small_button(mute_tip).clicked();
        }
        ui.spacing_mut().slider_width = 90.0;
        let r = ui.add_enabled(!muted, egui::Slider::new(&mut db, -40.0..=0.0).step_by(1.0).show_value(false)).on_hover_text(&tip);
        if !muted && r.double_clicked() {
            db = 0.0;
        }
        // Fixed width (measured with "-66. dB") so the controls to the right don't jump while sliding; value is left-aligned next to the slider.
        let font = egui::TextStyle::Body.resolve(ui.style());
        let w = ui.fonts_mut(|f| f.layout_no_wrap("-66. dB".to_owned(), font, egui::Color32::WHITE)).size().x.ceil();
        let h = ui.spacing().interact_size.y;
        ui.allocate_ui_with_layout(egui::vec2(w, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(w);
            ui.set_min_height(h);
            let mut text = egui::RichText::new(format!("{db:+.0} dB"));
            if muted {
                text = text.color(ui.visuals().weak_text_color());
            }
            ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
        });
        if toggle {
            self.muted = !self.muted;
        }
        self.cfg.play_volume_db = db;
        // Cheap atomic store each frame keeps the player in sync.
        if let Some(p) = &self.player {
            if self.muted {
                p.set_silent();
            } else {
                p.set_volume_db(self.cfg.play_volume_db);
            }
        }
    }

    /// Play / stop button and the Playback menu (length, channels).
    fn playback_controls(&mut self, ui: &mut egui::Ui, size: Vec2) {
        let playing = self.preparing_or_playing();
        let play_tip = match self.cfg.play_mode {
            PlayMode::Second => tr("Play from the position line: second track only (P). P: second track only, O: both mixed, L: original left / second right, Shift+P: original only"),
            PlayMode::Both => tr("Play from the position line: both mixed (O). P: second track only, O: both mixed, L: original left / second right, Shift+P: original only"),
            PlayMode::Split => tr("Play from the position line: original left / second right (L). P: second track only, O: both mixed, L: original left / second right, Shift+P: original only"),
        };
        let (glyph, tip) = if playing { (icons::SQUARE, tr("Stop (Esc)")) } else { (icons::PLAY, play_tip) };
        let any = self.tracks.iter().any(Option::is_some);
        let btn = egui::Button::new(icons::icon(glyph, icons::GREEN)).min_size(size);
        if ui.add_enabled(any || playing, btn).on_hover_text(tip).clicked() {
            if playing {
                self.stop_play();
            } else {
                self.play(Which::Both);
            }
        }
        let summary = format!("{:.2} s", self.cfg.play_seconds);
        ui.menu_button(rich(icons::HEADPHONES, icons::GREEN, tr("Playback"), ui), |ui| {
            egui::Grid::new("playback_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label(RichText::new(tr("Length")).strong());
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.cfg.play_seconds).range(0.5..=60.0).speed(0.05).max_decimals(2).suffix(" s"));
                    if ui.small_button(tr("Default")).on_hover_text("5 s").clicked() {
                        self.cfg.play_seconds = crate::playback::DEFAULT_SECONDS;
                    }
                });
                ui.end_row();
            });
            ui.add_space(4.0);
            let cur = self.cfg.play_mode;
            egui::Grid::new("playback_keys").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                for (key, text, mode) in [
                    ("P", tr("second track only"), Some(PlayMode::Second)),
                    ("O", tr("both tracks mixed"), Some(PlayMode::Both)),
                    ("L", tr("original left, second track right"), Some(PlayMode::Split)),
                    ("Shift+P", tr("original only"), None),
                    ("Esc", tr("stop"), None),
                ] {
                    ui.label(RichText::new(key).strong().monospace());
                    if mode == Some(cur) {
                        ui.label(format!("{text} · {}", tr("play button")));
                    } else {
                        ui.label(text);
                    }
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            ui.label(RichText::new(tr("Keys play from the mouse position over the picture, otherwise from the position line.")).small().weak());
            ui.label(RichText::new(tr("Space: play until stopped / stop")).strong());
            ui.label(RichText::new(tr("From the position line, in the play mode above; P, O, L and Shift+P then switch what is heard.")).small().weak());
        })
        .response
        .on_hover_text(trf!("Playback: {summary}", summary));
        self.volume_control(ui);
        self.original_fx_button(ui);
    }

    /// The "Original" button: a popup with the gain and compressor of the original's fills. It stays open while
    /// you edit in it and closes on a click outside, Esc or the button again.
    fn original_fx_button(&mut self, ui: &mut egui::Ui) {
        let fx = self.edit.original_fx;
        let mut state = String::from(tr("Original"));
        let mut parts = Vec::new();
        if fx.gain_db != 0.0 {
            parts.push(format!("{:+.1} dB", fx.gain_db));
        }
        if fx.drc {
            parts.push("DRC".to_owned());
        }
        if !parts.is_empty() {
            state += &format!(" {}", parts.join(" \u{b7} "));
        }
        let tip = tr("Gain and compressor (DRC) of the original track: heard whenever the original plays, and used for the \
                   gaps filled from it, in playback and in the export. The level meter and the waveform show it; the \
                   spectrogram shows the original unchanged");
        let stay_open = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let enabled = self.tracks[0].is_some();
        let copied = self.fill_copy().is_some();
        ui.add_enabled_ui(enabled && !copied, |ui| {
            let response = egui::containers::menu::MenuButton::new(rich(icons::SLIDERS, icons::GREEN, &state, ui))
                .config(stay_open)
                .ui(ui, |ui| {
                    ui.label(RichText::new(tr("Original track")).strong());
                    self.match_button(ui);
                    self.original_fx_ui(ui);
                })
                .0;
            #[cfg(debug_assertions)]
            if self.debug.open_original && enabled && !copied {
                // Kept open every frame: opened once, it closes again before the first screenshot.
                egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&response));
            }
            response
                .on_hover_text(tip)
                .on_disabled_hover_text(if copied { tr(super::FILL_COPY_FX_NOTE).to_owned() } else { trf!("{tip}. Open the original track first", tip) });
        });
    }

    /// The "Match to second track" button at the top of the Original popup (see `match_fx`). Arms the two-click selector
    /// (`Pick::MatchFx`) whatever the action mode is, and closes the popup.
    fn match_button(&mut self, ui: &mut egui::Ui) {
        let blocker = self.match_blocker();
        let armed = matches!(self.pick, Some(Pick::MatchFx { .. }));
        let text = if self.matching.is_some() {
            tr("Matching\u{2026}")
        } else if let Some(Pick::MatchFx { start }) = self.pick {
            if start.is_some() { tr("Click the end in the comparison\u{2026}") } else { tr("Click the start in the comparison\u{2026}") }
        } else {
            tr("Match to second track")
        };
        let label = rich(icons::GAUGE, icons::GREEN, text, ui);
        let response = popup_button(ui, label, blocker.is_none());
        ui.add_space(4.0);
        let response = match blocker {
            Some(why) => response.on_disabled_hover_text(why),
            None => response.on_hover_text(
                tr("Click, then click the start and the end of the range in the comparison (zoom and scroll in between as \
                 needed): sets Gain, and the compressor's Threshold and Ratio if it helps, so the original's level behaves \
                 like the second track's within that range. Knee, Attack and Release are kept. A starting point to \
                 fine-tune by ear"),
            ),
        };
        if response.clicked() {
            if armed {
                self.pick = None;
            } else if blocker.is_none() {
                self.pick = Some(Pick::MatchFx { start: None });
                self.message = None;
                ui.close();
            }
        }
    }

    fn controls_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, row_rect: Rect, row_h: f32, bar_gap: f32, layout: &[Vec<usize>]) {
        let small = Vec2::new(row_h, row_h);
        let group_a = |this: &mut Self, ui: &mut egui::Ui| {
            let btn = |t: &str| egui::Button::new(t).min_size(small);
            if ui.add_enabled(this.cfg.zoom > -8, btn(icons::MINUS)).on_hover_text(tr("Zoom out")).clicked() {
                this.zoom(-1);
            }
            ui.label(rich(icons::RULER, icons::CYAN, tr("Zoom"), ui))
                .on_hover_text(trf!("{step} (+ / - keys, Shift+wheel)", step = format_step(this.step())));
            if ui.add_enabled(this.cfg.zoom < 8, btn(icons::PLUS)).on_hover_text(tr("Zoom in")).clicked() {
                this.zoom(1);
            }
            ui.separator();
            if ui.add_enabled(this.cfg.brightness > 1.0, btn(icons::MINUS)).on_hover_text(tr("Darker")).clicked() {
                this.darker();
            }
            ui.label(rich(icons::CONTRAST, icons::YELLOW, tr("Brightness"), ui))
                .on_hover_text(format!("x{:.0} (Ctrl++ / Ctrl+-)", this.cfg.brightness));
            if ui.add_enabled(this.cfg.brightness < 4000.0, btn(icons::PLUS)).on_hover_text(tr("Brighter")).clicked() {
                this.brighter();
            }
            ui.separator();
            this.steps_menu(ui);
        };
        let group_c = |this: &mut Self, ui: &mut egui::Ui| {
            this.playback_controls(ui, small);
        };
        // Group D: show or hide the panes. The last visible pane cannot be hidden.
        let group_d = |this: &mut Self, ui: &mut egui::Ui| {
            ui.set_min_height(row_h);
            let shown = [this.cfg.show_spectrogram, this.cfg.show_level_meter, this.cfg.show_waveform];
            let count = shown.iter().filter(|s| **s).count();
            let items = [
                (tr("Spectrogram"), icons::AUDIO_LINES, icons::VIOLET),
                (tr("Level meter"), icons::CHART_COLUMN, icons::GREEN),
                (tr("Waveform"), icons::AUDIO_WAVEFORM, icons::SKY),
            ];
            for (i, (label, glyph, color)) in items.into_iter().enumerate() {
                let last = shown[i] && count == 1;
                let text = ui
                    .scope(|ui| {
                        if !shown[i] {
                            let weak = ui.visuals().weak_text_color();
                            ui.visuals_mut().override_text_color = Some(weak);
                        }
                        rich(glyph, color, label, ui)
                    })
                    .inner;
                let mut checked = shown[i];
                let resp = ui.add_enabled(!last, egui::Checkbox::new(&mut checked, text));
                if last {
                    resp.on_disabled_hover_text(tr("At least one pane must stay visible"));
                } else {
                    resp.on_hover_text(match (i, shown[i]) {
                        (0, true) => tr("Hide the spectrogram"),
                        (0, false) => tr("Show the spectrogram"),
                        (1, true) => tr("Hide the level meter"),
                        (1, false) => tr("Show the level meter"),
                        (_, true) => tr("Hide the waveform"),
                        (_, false) => tr("Show the waveform"),
                    });
                }
                if checked != shown[i] {
                    match i {
                        0 => this.cfg.show_spectrogram = checked,
                        1 => this.cfg.show_level_meter = checked,
                        _ => this.cfg.show_waveform = checked,
                    }
                }
            }
        };
        let row_clip = row_rect.intersect(ui.clip_rect());
        let mut widths = [0.0_f32; 3];
        for (r, groups) in layout.iter().enumerate() {
            let rect = Rect::from_min_size(
                row_rect.min + Vec2::new(0.0, r as f32 * (row_h + bar_gap)),
                Vec2::new(row_rect.width(), row_h),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                for (k, &g) in groups.iter().enumerate() {
                    if k > 0 {
                        ui.separator();
                    }
                    widths[g] = match g {
                        0 => ui.horizontal(|ui| group_a(self, ui)).response.rect.width(),
                        1 => ui.horizontal(|ui| group_c(self, ui)).response.rect.width(),
                        _ => ui.horizontal(|ui| group_d(self, ui)).response.rect.width(),
                    };
                }
            });
        }
        if (0..3).any(|i| (widths[i] - self.controls_widths[i]).abs() > 0.5) {
            self.controls_widths = widths;
            ctx.request_repaint();
        }
    }
}

/// Splits the bottom bar's groups (0 = A zoom/brightness, 1 = C playback, 2 = D panes) into rows.
/// Everything on one row if it fits; else the playback moves off row 1 first: row 1 is A plus D if it fits
/// (playback alone on row 2), else A alone and then C, D flow greedily onto the following rows. A group wider
/// than `avail` gets its own row (and is clipped).
fn bar_rows(w: [f32; 3], gap: f32, avail: f32) -> Vec<Vec<usize>> {
    if w.iter().sum::<f32>() + 2.0 * gap <= avail {
        return vec![vec![0, 1, 2]];
    }
    if w[0] + gap + w[2] <= avail {
        return vec![vec![0, 2], vec![1]];
    }
    let mut rows = vec![vec![0]];
    let mut used = 0.0_f32;
    let mut cur: Vec<usize> = Vec::new();
    for g in [1, 2] {
        if !cur.is_empty() && used + gap + w[g] > avail {
            rows.push(std::mem::take(&mut cur));
        }
        used = if cur.is_empty() { w[g] } else { used + gap + w[g] };
        cur.push(g);
    }
    rows.push(cur);
    rows
}

/// Decides which notes get a tick and which a label. Input: (midi number, y) per visible note and the
/// vertical space one label needs. Output: (tick, label) per input note, in the same order.
/// A is always ticked; other notes are ticked when at least 3 px from the previous tick. Labels are
/// placed greedily by priority (A, E, other white keys, sharps), each only if it keeps `need` from
/// all labels placed so far.
fn plan_note_marks(notes: &[(i32, f32)], need: f32) -> Vec<(bool, bool)> {
    let is_a = |n: i32| n.rem_euclid(12) == 9;
    let mut out = vec![(false, false); notes.len()];
    // Ticks, walking in y order.
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&i, &j| notes[i].1.total_cmp(&notes[j].1));
    let mut last: Option<f32> = None;
    for &i in &order {
        let (n, y) = notes[i];
        if is_a(n) || last.is_none_or(|l| (y - l).abs() >= 3.0) {
            out[i].0 = true;
            last = Some(y);
        }
    }
    // Labels, by priority and then by distance from A4 (so A4 wins, then the A's around it).
    let priority = |n: i32| match n.rem_euclid(12) {
        9 => 1,
        4 => 2,
        0 | 2 | 5 | 7 | 11 => 3,
        _ => 4,
    };
    let mut by_prio: Vec<usize> = (0..notes.len()).collect();
    by_prio.sort_by_key(|&i| (priority(notes[i].0), (notes[i].0 - 69).abs(), notes[i].0));
    let mut placed: Vec<f32> = Vec::new();
    let mut labelled_a: Vec<i32> = Vec::new();
    let visible_a = |m: i32| notes.iter().any(|(n, _)| *n == m);
    for i in by_prio {
        let (n, y) = notes[i];
        if !is_a(n) {
            // Only in octaves whose bounding A's are labelled (or not visible).
            let below = n - (n - 9).rem_euclid(12);
            let ok = |m: i32| !visible_a(m) || labelled_a.contains(&m);
            if !(ok(below) && ok(below + 12)) {
                continue;
            }
        }
        if placed.iter().all(|p| (p - y).abs() >= need) {
            placed.push(y);
            out[i].1 = true;
            if is_a(n) {
                labelled_a.push(n);
            }
        }
    }
    out
}

/// Timeline times where the second track's audio starts and ends as heard: the first segment's start and the last
/// segment's end, each moved by its delay; without a head or tail they are the start and the end of the track (`len`
/// seconds of source, mapped by the stretch mode and ratio).
pub(super) fn track_bounds(edit: &crate::cut::Edit, mode: crate::config::StretchMode, ratio: f64, len: f64) -> (f64, f64) {
    let last = edit.len() - 1;
    let start = edit.head.unwrap_or(0.0) - edit.offsets[0];
    let end = edit.tail.unwrap_or_else(|| render::timeline_time(mode, ratio, len, 0.0)) - edit.offsets[last];
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::{bar_rows, drag_divider, gutter_slots, move_pane, pane_rows, plan_note_marks, track_bounds, METER, SPEC, WAVE};
    use crate::config::{Config, StretchMode};

    #[test]
    fn window_ms_formatting() {
        use super::format_window_ms;
        assert_eq!(format_window_ms(43.0), "43 ms");
        assert_eq!(format_window_ms(10.0), "10 ms");
        assert_eq!(format_window_ms(5.4), "5.4 ms");
        assert_eq!(format_window_ms(9.96), "10.0 ms");
    }

    #[test]
    fn wheel_scrolls_a_fifth_of_the_span() {
        use super::{freq_scroll_by_notches, freq_span, freq_window};
        // Zoom 2: span 0.5; one notch up from the bottom moves the window by 0.1.
        let s = freq_scroll_by_notches(2, 0.0, 1.0, false);
        let (lo, hi) = freq_window(2, s);
        assert!((lo - 0.1).abs() < 1e-9 && (hi - 0.6).abs() < 1e-9);
        // Low frequencies at the top: wheel up goes the other way.
        let s = freq_scroll_by_notches(2, 1.0, 1.0, true);
        assert!((freq_window(2, s).0 - 0.4).abs() < 1e-9);
        let s = freq_scroll_by_notches(2, 0.5, 1.0, true);
        assert!((freq_window(2, s).0 - 0.15).abs() < 1e-9);
        // Fractions of a notch are proportional.
        let s = freq_scroll_by_notches(4, 0.5, 0.5, false);
        assert!((freq_window(4, s).0 - (0.375 + 0.1 * freq_span(4))).abs() < 1e-9);
        // Clamped at both ends.
        assert_eq!(freq_scroll_by_notches(2, 0.95, 5.0, false), 1.0);
        assert_eq!(freq_scroll_by_notches(2, 0.05, -5.0, false), 0.0);
        assert_eq!(freq_scroll_by_notches(2, 0.05, 5.0, true), 0.0);
        // Zoom 0: nothing.
        assert_eq!(freq_scroll_by_notches(0, 0.0, 3.0, false), 0.0);
        assert_eq!(freq_scroll_by_notches(0, 0.3, 3.0, true), 0.3);
    }

    #[test]
    fn anchored_zoom_keeps_the_anchor_frequency() {
        use super::{freq_span, freq_window, freq_zoom_anchored};
        for &(zoom, scroll, by, frac) in &[(2, 0.5, 1, 0.25), (3, 0.2, 2, 0.8), (6, 0.9, -2, 0.5), (4, 0.0, 1, 0.0), (4, 1.0, 1, 1.0)] {
            let (lo, _) = freq_window(zoom, scroll);
            let anchor = lo + frac * freq_span(zoom);
            let (z, s) = freq_zoom_anchored(zoom, scroll, by, frac);
            assert_eq!(z, zoom + by);
            let (nlo, _) = freq_window(z, s);
            assert!((nlo + frac * freq_span(z) - anchor).abs() < 1e-9, "{zoom} {scroll} {by} {frac}");
        }
        // Zooming out near an edge clamps the window to the axis.
        let (z, s) = freq_zoom_anchored(2, 0.0, -1, 0.9);
        assert_eq!(z, 1);
        assert_eq!(s, 0.0);
        // Limits.
        assert_eq!(freq_zoom_anchored(10, 0.4, 1, 0.5), (10, {
            let (_, s) = freq_zoom_anchored(10, 0.4, 0, 0.5);
            s
        }));
        assert_eq!(freq_zoom_anchored(0, 0.0, -1, 0.5), (0, 0.0));
        assert_eq!(freq_zoom_anchored(1, 0.7, -1, 0.5), (0, 0.0));
    }

    #[test]
    fn track_bounds_follow_delay_stretch_and_head() {
        let mut e = crate::cut::Edit::new(0.0);
        assert_eq!(track_bounds(&e, StretchMode::Untouched, 1.0, 10.0), (0.0, 10.0));
        // A positive offset reads the second track later, so it is heard earlier.
        e.offsets[0] = 0.5;
        assert_eq!(track_bounds(&e, StretchMode::Untouched, 1.0, 10.0), (-0.5, 9.5));
        // Resample: the length shrinks by the ratio.
        e.offsets[0] = -1.0;
        assert_eq!(track_bounds(&e, StretchMode::Resample, 2.0, 10.0), (1.0, 6.0));
        // A deleted head and tail.
        e.head = Some(2.0);
        e.tail = Some(4.0);
        assert_eq!(track_bounds(&e, StretchMode::Resample, 2.0, 10.0), (3.0, 5.0));
    }

    #[test]
    fn pane_rows_split_and_hide() {
        let frac = [0.0, 0.15, 0.20];
        let all = pane_rows(1000, 80, [true; 3], frac);
        assert_eq!(all, [650, 150, 200]);
        assert_eq!(pane_rows(1000, 80, [true, false, false], frac), [1000, 0, 0]);
        assert_eq!(pane_rows(1000, 80, [false, false, true], frac), [0, 0, 1000]);
        let no_spec = pane_rows(1000, 80, [false, true, true], frac);
        assert_eq!(no_spec[SPEC], 0);
        assert_eq!(no_spec[METER] + no_spec[WAVE], 1000);
        assert!(no_spec[METER] > 400 && no_spec[METER] < 500, "{no_spec:?}");
        // Tiny shares are raised to the minimum, the total stays.
        let small = pane_rows(600, 80, [true; 3], [0.0, 0.05, 0.05]);
        assert_eq!(small.iter().sum::<usize>(), 600);
        assert!(small.iter().all(|r| *r >= 80), "{small:?}");
    }

    #[test]
    fn dividers_move_the_shares() {
        let mut cfg = Config::default();
        // Meter below the spectrogram, waveform below the meter: the divider between the last two keeps their sum.
        let sum = cfg.meter_fraction + cfg.waveform_fraction;
        drag_divider(&mut cfg, METER, WAVE, 0.05, [true; 3], 0.1);
        assert!((cfg.meter_fraction - 0.20).abs() < 1e-6 && (cfg.meter_fraction + cfg.waveform_fraction - sum).abs() < 1e-6);
        // Divider above the waveform, spectrogram above it: dragging up grows the waveform.
        let w = cfg.waveform_fraction;
        drag_divider(&mut cfg, SPEC, WAVE, -0.02, [true; 3], 0.1);
        assert!((cfg.waveform_fraction - (w + 0.02)).abs() < 1e-6);
        // Never below the minimum.
        drag_divider(&mut cfg, SPEC, WAVE, 5.0, [true; 3], 0.1);
        assert!((cfg.waveform_fraction - 0.1).abs() < 1e-6);
    }

    #[test]
    fn move_pane_cases() {
        let all = [true; 3];
        assert_eq!(move_pane([0, 1, 2], all, 2, 0), [2, 0, 1]);
        assert_eq!(move_pane([0, 1, 2], all, 0, 3), [1, 2, 0]);
        assert_eq!(move_pane([0, 1, 2], all, 0, 0), [0, 1, 2]);
        assert_eq!(move_pane([0, 1, 2], all, 0, 1), [0, 1, 2]);
        assert_eq!(move_pane([0, 1, 2], all, 1, 0), [1, 0, 2]);
        assert_eq!(move_pane([0, 1, 2], all, 1, 3), [0, 2, 1]);
        assert_eq!(move_pane([0, 1, 2], [true, false, true], 2, 0), [2, 0, 1]);
        assert_eq!(move_pane([0, 1, 2], [true, false, true], 0, 2), [1, 2, 0]);
        assert_eq!(move_pane([0, 1, 2], [false, false, true], 2, 0), [0, 1, 2]);
    }

    #[test]
    fn gutter_slots_by_height() {
        assert_eq!(gutter_slots(30.0), 0);
        assert_eq!(gutter_slots(38.0), 1);
        assert_eq!(gutter_slots(58.0), 2);
        assert_eq!(gutter_slots(83.0), 2);
        assert_eq!(gutter_slots(84.0), 3);
        assert_eq!(gutter_slots(103.0), 3);
        assert_eq!(gutter_slots(104.0), 4);
        assert_eq!(gutter_slots(143.0), 5);
        assert_eq!(gutter_slots(144.0), 6);
    }

    fn notes(px: f32) -> Vec<(i32, f32)> {
        (21..=108).map(|n| (n, 1000.0 - (n - 21) as f32 * px)).collect()
    }
    fn label_ys(notes: &[(i32, f32)], plan: &[(bool, bool)]) -> Vec<f32> {
        let mut v: Vec<f32> = notes.iter().zip(plan).filter(|(_, p)| p.1).map(|(n, _)| n.1).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v
    }

    #[test]
    fn crowded_labels_only_some_a() {
        let ns = notes(1.0);
        let plan = plan_note_marks(&ns, 14.0);
        let ys = label_ys(&ns, &plan);
        assert!(ys.windows(2).all(|w| w[1] - w[0] >= 14.0));
        let labelled: Vec<i32> = ns.iter().zip(&plan).filter(|(_, p)| p.1).map(|(n, _)| n.0).collect();
        assert!(labelled.contains(&69));
        assert!(labelled.iter().all(|n| n.rem_euclid(12) == 9));
        assert!(labelled.len() < 8);
    }

    #[test]
    fn bar_rows_cases() {
        let w = [100.0, 80.0, 120.0];
        assert_eq!(bar_rows(w, 10.0, 400.0), vec![vec![0, 1, 2]]);
        // Playback moves off row 1 first.
        assert_eq!(bar_rows(w, 10.0, 250.0), vec![vec![0, 2], vec![1]]);
        assert_eq!(bar_rows(w, 10.0, 230.0), vec![vec![0, 2], vec![1]]);
        // A and D no longer fit together: A alone, then C and D flow.
        assert_eq!(bar_rows(w, 10.0, 215.0), vec![vec![0], vec![1, 2]]);
        assert_eq!(bar_rows(w, 10.0, 205.0), vec![vec![0], vec![1], vec![2]]);
        assert_eq!(bar_rows([100.0, 50.0, 60.0], 10.0, 125.0), vec![vec![0], vec![1, 2]]);
        assert_eq!(bar_rows(w, 10.0, 90.0), vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn linear_like_layout() {
        let ns: Vec<(i32, f32)> = (21..=108)
            .map(|n| (n, if n <= 69 { 5000.0 - (69 - n) as f32 } else { 5000.0 - (n - 69) as f32 * 40.0 }))
            .collect();
        let plan = plan_note_marks(&ns, 14.0);
        let ys = label_ys(&ns, &plan);
        assert!(ys.windows(2).all(|w| w[1] - w[0] >= 14.0));
        let labelled: Vec<i32> = ns.iter().zip(&plan).filter(|(_, p)| p.1).map(|(n, _)| n.0).collect();
        assert!(labelled.contains(&69));
        assert!(labelled.iter().any(|n| *n > 81 && n.rem_euclid(12) != 9));
        assert!(labelled.iter().all(|n| *n >= 69 || n.rem_euclid(12) == 9));
    }

    #[test]
    fn roomy_labels_everything() {
        let ns = notes(40.0);
        let plan = plan_note_marks(&ns, 14.0);
        assert!(plan.iter().all(|p| p.0 && p.1));
    }

    #[test]
    fn medium_labels_a_and_others() {
        let ns = notes(8.0);
        let plan = plan_note_marks(&ns, 14.0);
        let ys = label_ys(&ns, &plan);
        assert!(ys.windows(2).all(|w| w[1] - w[0] >= 14.0));
        let labelled: Vec<i32> = ns.iter().zip(&plan).filter(|(_, p)| p.1).map(|(n, _)| n.0).collect();
        assert!(labelled.iter().filter(|n| n.rem_euclid(12) == 9).count() == 8);
        assert!(labelled.iter().any(|n| n.rem_euclid(12) != 9));
    }
}
