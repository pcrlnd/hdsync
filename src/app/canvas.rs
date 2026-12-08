//! The spectrogram canvas (ruler, axes, level meter, overview bar, labels, controls) and its helpers.

use super::{PitchApp, RenderKey};
use super::menus::{rich, rich_after};
use crate::config::{DecodeMode, Envelope};
use crate::icons;
use crate::render::{self, Request, View};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, Sense, Stroke, TextureOptions, Vec2, WidgetText};
use std::time::{Duration, Instant};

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

fn format_range(a: f64, b: f64) -> String {
    if b >= 1000.0 {
        format!("{} \u{2013} {} kHz", trim_num(a / 1000.0), trim_num(b / 1000.0))
    } else {
        format!("{a:.0} \u{2013} {b:.0} Hz")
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

/// A "nice" step (1, 2 or 5 times a power of ten) that is at least `target`.
fn nice_step(target: f64) -> f64 {
    let target = target.max(1e-9);
    let base = 10f64.powf(target.log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * base).find(|s| *s >= target * 0.9999).unwrap_or(10.0 * base)
}

/// Rounded box behind the track labels and the decoding indicator.
fn paint_label_box(painter: &egui::Painter, rect: Rect, light: bool) {
    let bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
    painter.rect_filled(rect, 5.0, bg);
    if light {
        painter.rect_stroke(rect, 5.0, Stroke::new(1.0, Color32::from_black_alpha(40)), egui::StrokeKind::Inside);
    }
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

fn trim_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl PitchApp {
    pub(super) fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(full, Sense::click_and_drag());
        let painter = ui.painter_at(full);
        let visuals = ui.visuals().clone();

        let ppp = ctx.pixels_per_point();
        let gutter = 50.0;
        let ruler = 22.0;
        let min_pane = 80.0_f32;
        let min_rows = (min_pane * ppp).round() as usize;
        let (bar_h, bar_gap, bar_pad, margin) = (12.0, 4.0, 3.0, 12.0);
        let row_h = ui.spacing().interact_size.y;
        let controls_gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
        let controls_avail = (full.right() - margin) - (full.left() + gutter);
        let controls_wrapped = self.controls_widths[0] + controls_gap + self.controls_widths[1] > controls_avail;
        let controls_h = if controls_wrapped { row_h * 2.0 + bar_gap } else { row_h };
        let area = Rect::from_min_max(
            Pos2::new(full.left() + gutter, full.top() + ruler),
            Pos2::new(
                (full.right() - margin).max(full.left() + gutter + 1.0),
                (full.bottom() - bar_h - bar_gap - controls_h - bar_gap - bar_pad).max(full.top() + ruler + 1.0),
            ),
        );
        let cols = ((area.width() * ppp).floor() as usize).max(1);
        self.last_area = Some((area, cols));
        if self.start_view {
            self.start_view = false;
            let lead = (cols as f64 * 0.05).round();
            self.pos = ((cols / 2) as f64 - lead).max(0.0) * self.step();
            self.clamp_pos();
        }
        let total_rows = (area.height() * ppp).floor().max(1.0) as usize;
        let has_meter = self.cfg.envelope != Envelope::Off;
        let meter_on_top = self.cfg.meter_on_top;
        let env_rows_for = |fraction: f32| -> usize {
            if has_meter {
                let rows = (total_rows as f32 * fraction).round() as usize;
                let hi = total_rows.saturating_sub(min_rows);
                let lo = min_rows.min(hi);
                rows.clamp(lo, hi)
            } else {
                0
            }
        };

        // Overview bar: the whole timeline, the visible part highlighted.
        let bar_rect = Rect::from_min_size(Pos2::new(area.left(), area.bottom() + bar_gap), Vec2::new(area.width(), bar_h));
        let row_rect = Rect::from_min_size(Pos2::new(area.left(), bar_rect.bottom() + bar_gap), Vec2::new(area.width(), controls_h));
        let timeline = self.timeline_len().filter(|l| *l > 0.0);
        let bar_resp = ui
            .interact(bar_rect, ui.scope_id().with("overview"), Sense::click_and_drag())
            .on_hover_text("Drag to scroll, click to jump");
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

        // Divider between the spectrogram and the level meter.
        let mut divider_resp = None;
        if has_meter {
            let env_rows = env_rows_for(self.cfg.meter_fraction);
            let boundary = if meter_on_top {
                area.top() + env_rows as f32 / ppp
            } else {
                area.bottom() - env_rows as f32 / ppp
            };
            let handle = Rect::from_center_size(Pos2::new(area.center().x, boundary), Vec2::new(area.width(), 8.0)).intersect(area);
            let r = ui.interact(handle, ui.scope_id().with("divider"), Sense::drag());
            let r = r.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if r.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                let dy = r.drag_delta().y / area.height().max(1.0);
                let f = if meter_on_top { self.cfg.meter_fraction + dy } else { self.cfg.meter_fraction - dy };
                let h = area.height().max(1.0);
                let lo = (min_pane / h).min(1.0);
                let hi = (1.0 - min_pane / h).min(0.6).max(lo);
                self.cfg.meter_fraction = f.clamp(lo, hi);
            }
            divider_resp = Some(r);
        }
        let divider_active = divider_resp.as_ref().is_some_and(|r| r.hovered() || r.dragged());
        let blocked = bar_resp.dragged() || divider_resp.as_ref().is_some_and(|r| r.dragged());

        let env_rows = env_rows_for(self.cfg.meter_fraction);
        let spec_rows = total_rows - env_rows;
        let size_of = |rows: usize| Vec2::new(cols as f32 / ppp, rows as f32 / ppp);
        let (spec_rect, env_rect) = if meter_on_top {
            let env = Rect::from_min_size(area.min, size_of(env_rows));
            (Rect::from_min_size(env.left_bottom(), size_of(spec_rows)), env)
        } else {
            let spec = Rect::from_min_size(area.min, size_of(spec_rows));
            (spec, Rect::from_min_size(spec.left_bottom(), size_of(env_rows)))
        };

        // Frequency scrollbar in the right margin, next to the spectrogram.
        let sb_rect = Rect::from_min_max(Pos2::new(area.right() + 2.0, spec_rect.top()), Pos2::new(area.right() + 10.0, spec_rect.bottom()));
        let sb_resp = ui
            .interact(sb_rect, ui.scope_id().with("freq_scroll"), Sense::click_and_drag())
            .on_hover_text("Drag to move the frequency range");
        self.freq_scrollbar_interact(ui, sb_rect, &sb_resp);
        let blocked = blocked || sb_resp.dragged();
        let view = self.view();

        // Mouse: drag moves the picture, Shift+drag moves the second track.
        self.mouse_input(ui, &response, blocked, area, cols, ppp, &view);
        let view = self.view();

        // Ask for a new picture when something changed.
        self.submit_render(&ctx, cols, spec_rows, env_rows, &view);

        if self.last_complete {
            self.incomplete_since = None;
        } else {
            self.incomplete_since.get_or_insert_with(Instant::now);
        }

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
            painter.image(tex.id(), Rect::from_min_size(area.min, size), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }

        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let small = FontId::proportional(11.0);
        let mono = FontId::monospace(11.0);
        let grid = tint(30);
        let col_x = |c: f64| area.left() + ((c + 0.5) / ppp as f64) as f32;
        let time_x = |t: f64| col_x((t - view.pos) / view.step + (cols / 2) as f64);

        // Time grid and ruler.
        Self::paint_time_ruler(&painter, &view, cols, area, full, &time_x, ppp, grid, weak, text_color, &mono);

        // Frequency grid.
        Self::paint_freq_axis(&painter, &view, area, full, spec_rect, &tint, &small, weak);

        // Frequency scrollbar.
        self.paint_freq_scrollbar(&painter, &visuals, light, sb_rect, &sb_resp);

        // Level meter scale.
        if env_rows > 0 {
            Self::paint_level_meter_scale(&painter, &view, area, full, env_rect, meter_on_top, divider_active, &tint, &small, weak);
        }

        // Position line (playhead) and the search range.
        self.paint_position_lines(&painter, area, &col_x, cols, light);

        // Track labels and decoding progress.
        let label_bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
        let label_text = if light { Color32::from_gray(30) } else { Color32::from_gray(230) };
        self.paint_track_labels(ui, &ctx, &painter, area, spec_rect, light, &small, label_text);

        // Cursor readout.
        Self::paint_cursor_readout(&painter, &response, area, spec_rect, &view, cols, ppp, &mono, light, label_bg, label_text);

        // Zoom and brightness controls below the overview bar.
        self.controls_row(ui, &ctx, row_rect, row_h, bar_gap, controls_wrapped);

        if self.tracks.iter().all(Option::is_none) {
            self.welcome(&ctx, area.center());
        }
    }

    fn freq_scrollbar_interact(&mut self, ui: &mut egui::Ui, sb_rect: Rect, sb_resp: &egui::Response) {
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
            if sb_resp.hovered() {
                let dy = ui.input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    off -= dy;
                    moved = true;
                }
            }
            if moved {
                self.cfg.freq_scroll = freq_scroll_from_offset(off, travel, low_top);
            }
        }
    }

    fn mouse_input(&mut self, ui: &mut egui::Ui, response: &egui::Response, blocked: bool, area: Rect, cols: usize, ppp: f32, view: &View) {
        if response.dragged() && !blocked {
            let dx = response.drag_delta().x as f64 * ppp as f64 * view.step;
            if ui.input(|i| i.modifiers.shift) { self.offset -= dx } else { self.pos -= dx }
            self.clamp_pos();
        }
        if response.hovered() {
            let (scroll, zoom, shift, notches) = ui.input(|i| {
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
                (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, notches)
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

    fn submit_render(&mut self, ctx: &egui::Context, cols: usize, spec_rows: usize, env_rows: usize, view: &View) {
        let key = RenderKey {
            cols,
            spec_rows,
            env_rows,
            view: view.clone(),
            ids: [0, 1].map(|i| self.tracks[i].as_ref().map(|t| t.source.id())),
        };
        let versions = [0, 1].map(|i| self.tracks[i].as_ref().map_or(0, |t| t.source.version()));
        let data_changed = versions != self.last_versions && !self.last_complete;
        if self.last_key.as_ref() != Some(&key)
            || (data_changed && self.last_submit.elapsed() > Duration::from_millis(120))
        {
            self.generation += 1;
            self.renderer.submit(Request {
                generation: self.generation,
                cols,
                spec_rows,
                env_rows,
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

    fn paint_time_ruler(painter: &egui::Painter, view: &View, cols: usize, area: Rect, full: Rect, time_x: &dyn Fn(f64) -> f32, ppp: f32, grid: Color32, weak: Color32, text_color: Color32, mono: &FontId) {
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
            painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, grid));
            painter.line_segment([Pos2::new(x, area.top() - 5.0), Pos2::new(x, area.top())], Stroke::new(1.0, weak));
            painter.text(Pos2::new(x + 3.0, full.top() + 3.0), Align2::LEFT_TOP, format_time(t, interval < 1.0), mono.clone(), text_color);
        }
    }

    fn paint_freq_axis(painter: &egui::Painter, view: &View, area: Rect, full: Rect, spec_rect: Rect, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32) {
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
            painter.text(Pos2::new(area.left() - 6.0, y), Align2::RIGHT_CENTER, format_freq(f), small.clone(), weak);
        }
        if view.low_at_top {
            painter.text(Pos2::new(full.left() + 4.0, spec_rect.bottom() - 2.0), Align2::LEFT_BOTTOM, "Hz", small.clone(), weak);
        } else {
            painter.text(Pos2::new(full.left() + 4.0, spec_rect.top() + 2.0), Align2::LEFT_TOP, "Hz", small.clone(), weak);
        }
    }

    fn paint_freq_scrollbar(&self, painter: &egui::Painter, visuals: &egui::Visuals, light: bool, sb_rect: Rect, sb_resp: &egui::Response) {
        let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
        painter.rect_filled(sb_rect, 4.0, track);
        let thumb = freq_thumb(sb_rect, self.cfg.freq_zoom, self.cfg.freq_scroll, self.cfg.low_frequencies_at_top);
        let base = visuals.selection.bg_fill;
        let color = if sb_resp.hovered() || sb_resp.dragged() {
            Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
        } else {
            base
        };
        painter.rect_filled(thumb, 4.0, color);
    }

    fn paint_level_meter_scale(painter: &egui::Painter, view: &View, area: Rect, full: Rect, env_rect: Rect, meter_on_top: bool, divider_active: bool, tint: &dyn Fn(u8) -> Color32, small: &FontId, weak: Color32) {
            let (ay, by) = if meter_on_top { (env_rect.bottom(), env_rect.bottom()) } else { (env_rect.top(), env_rect.top()) };
            let stroke = if divider_active { Stroke::new(2.0, tint(140)) } else { Stroke::new(1.0, tint(70)) };
            painter.line_segment([Pos2::new(env_rect.left(), ay), Pos2::new(env_rect.right(), by)], stroke);
            for db in [-12.0f32, -24.0, -36.0, -48.0] {
                let frac = (db + render::ENV_RANGE_DB) / render::ENV_RANGE_DB * env_rect.height();
                let y = if view.meter_down { env_rect.top() + frac } else { env_rect.bottom() - frac };
                painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(18)));
                if env_rect.height() > 60.0 || db as i32 % 24 == 0 {
                    painter.text(Pos2::new(area.left() - 6.0, y), Align2::RIGHT_CENTER, format!("{db:.0}"), small.clone(), weak);
                }
            }
            if view.meter_down {
                painter.text(Pos2::new(full.left() + 4.0, env_rect.bottom() - 2.0), Align2::LEFT_BOTTOM, "dB", small.clone(), weak);
            } else {
                painter.text(Pos2::new(full.left() + 4.0, env_rect.top() + 2.0), Align2::LEFT_TOP, "dB", small.clone(), weak);
            }
    }

    fn paint_position_lines(&self, painter: &egui::Painter, area: Rect, col_x: &dyn Fn(f64) -> f32, cols: usize, light: bool) {
        let cx = col_x((cols / 2) as f64);
        if self.cfg.show_position_line {
            let c = if light { Color32::from_black_alpha(170) } else { Color32::from_white_alpha(190) };
            painter.line_segment([Pos2::new(cx, area.top()), Pos2::new(cx, area.bottom())], Stroke::new(1.0, c));
            painter.add(egui::Shape::convex_polygon(
                vec![Pos2::new(cx - 4.0, area.top() - 5.0), Pos2::new(cx + 4.0, area.top() - 5.0), Pos2::new(cx, area.top())],
                c,
                Stroke::NONE,
            ));
        }
        if self.cfg.show_search_range {
            let c = if light { Color32::from_black_alpha(60) } else { Color32::from_white_alpha(70) };
            for side in [-256.0, 256.0] {
                let x = col_x((cols / 2) as f64 + side);
                if x > area.left() && x < area.right() {
                    painter.add(egui::Shape::dashed_line(&[Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, c), 4.0, 4.0));
                }
            }
        }
    }

    fn paint_track_labels(&self, ui: &egui::Ui, ctx: &egui::Context, painter: &egui::Painter, area: Rect, spec_rect: Rect, light: bool, small: &FontId, label_text: Color32) {
        let mut y = area.top() + 8.0;
        for (i, track) in self.tracks.iter().enumerate() {
            let Some(track) = track else { continue };
            let [c1, _, c2] = self.sample_colors(self.cfg.color_scheme, light);
            let color = if i == 0 { c1 } else { c2 };
            let label = format!("{}   {}   {}", track.name, track.stream.describe(), track.source.kind());
            let galley = painter.layout_no_wrap(label, small.clone(), label_text);
            let mut h = galley.size().y + 8.0;
            let progress = track.progress.as_ref().filter(|p| !p.is_finished());
            if progress.is_some() {
                h += 14.0;
            }
            let width = (galley.size().x + 30.0).max(if progress.is_some() { 260.0 } else { 0.0 });
            let bg = Rect::from_min_size(Pos2::new(area.left() + 8.0, y), Vec2::new(width, h));
            paint_label_box(&painter, bg, light);
            painter.rect_filled(Rect::from_min_size(bg.min + Vec2::new(8.0, 7.0), Vec2::splat(9.0)), 2.0, color);
            painter.galley(bg.min + Vec2::new(23.0, 4.0), galley, label_text);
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
                painter.text(bg.right_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, format!("{}  {err}", icons::TRIANGLE_ALERT), small.clone(), icons::ORANGE);
            }
            if let Some(err) = track.on_demand.as_ref().and_then(|s| s.error()) {
                painter.text(bg.right_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, format!("{}  {err}", icons::TRIANGLE_ALERT), small.clone(), icons::ORANGE);
            }
            y += h + 6.0;
        }
        if self.cfg.decode_mode == DecodeMode::OnDemand {
            if let Some(since) = self.incomplete_since {
                let shown_after = Duration::from_millis(250);
                if since.elapsed() >= shown_after {
                    let galley = painter.layout_no_wrap(format!("{}  decoding (on demand)", icons::LOADER), small.clone(), label_text);
                    let size = galley.size() + Vec2::new(16.0, 8.0);
                    let bg = Rect::from_min_size(Pos2::new(spec_rect.left() + 8.0, spec_rect.bottom() - 8.0 - size.y), size);
                    paint_label_box(&painter, bg, light);
                    painter.galley(bg.min + Vec2::new(8.0, 4.0), galley, label_text);
                    ctx.request_repaint_after(Duration::from_millis(100));
                } else {
                    ctx.request_repaint_after(shown_after - since.elapsed());
                }
            }
        }
    }

    fn paint_cursor_readout(painter: &egui::Painter, response: &egui::Response, area: Rect, spec_rect: Rect, view: &View, cols: usize, ppp: f32, mono: &FontId, light: bool, label_bg: Color32, label_text: Color32) {
        if let Some(p) = response.hover_pos().filter(|p| area.contains(*p)) {
            let c = (p.x - area.left()) as f64 * ppp as f64;
            let t = view.pos + (c - (cols / 2) as f64) * view.step;
            let mut text = format_time(t, true);
            if p.y >= spec_rect.top() && p.y < spec_rect.bottom() {
                let f = view.freq_at(((p.y - spec_rect.top()) / spec_rect.height()) as f64);
                text += &format!("   {} Hz", f.round());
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

    fn controls_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, row_rect: Rect, row_h: f32, bar_gap: f32, controls_wrapped: bool) {
        let freq_view = self.view();
        let small = Vec2::new(row_h, row_h);
        let group_a = |this: &mut Self, ui: &mut egui::Ui| {
            let btn = |t: &str| egui::Button::new(t).min_size(small);
            if ui.add_enabled(this.cfg.zoom > -8, btn(icons::MINUS)).on_hover_text("Zoom out").clicked() {
                this.zoom(-1);
            }
            ui.label(rich(icons::RULER, icons::CYAN, "Zoom", ui))
                .on_hover_text(format!("{} (+ / - keys, Shift+wheel)", format_step(this.step())));
            if ui.add_enabled(this.cfg.zoom < 8, btn(icons::PLUS)).on_hover_text("Zoom in").clicked() {
                this.zoom(1);
            }
            ui.separator();
            if ui.add_enabled(this.cfg.brightness > 1.0, btn(icons::MINUS)).on_hover_text("Darker").clicked() {
                this.darker();
            }
            ui.label(rich(icons::CONTRAST, icons::YELLOW, "Brightness", ui))
                .on_hover_text(format!("x{:.0} (Ctrl++ / Ctrl+-)", this.cfg.brightness));
            if ui.add_enabled(this.cfg.brightness < 4000.0, btn(icons::PLUS)).on_hover_text("Brighter").clicked() {
                this.brighter();
            }
        };
        let group_b = |this: &mut Self, ui: &mut egui::Ui| {
            let btn = |t: &str| egui::Button::new(t).min_size(small);
            if ui.add_enabled(this.cfg.freq_zoom > 0, btn(icons::MINUS)).on_hover_text("Zoom the frequency axis out").clicked() {
                this.freq_zoom(-1);
            }
            let (fa, fb) = (freq_view.freq_at(0.0), freq_view.freq_at(1.0));
            ui.label(rich(icons::WAVES, icons::CYAN, "Frequency", ui)).on_hover_text(format!(
                "{} (drag the scrollbar on the right to move)",
                format_range(fa.min(fb), fa.max(fb))
            ));
            if ui.add_enabled(this.cfg.freq_zoom < 10, btn(icons::PLUS)).on_hover_text("Zoom the frequency axis in").clicked() {
                this.freq_zoom(1);
            }
            ui.add_space(-2.0);
            ui.separator();
            ui.add_space(-2.0);
            for (label, x) in [("4k", 4000u32), ("8k", 8000), ("16k", 16000), ("24k", 24000)] {
                let upfront = this.cfg.decode_mode == DecodeMode::Upfront;
                let needs = upfront && x > this.cfg.upfront_rate / 2;
                let active = this.cfg.max_frequency == x && this.cfg.freq_zoom == 0;
                let text: WidgetText = if needs { rich_after(label, icons::ZAP, icons::AMBER, ui) } else { label.into() };
                let resp = ui.add(egui::Button::new(text).selected(active).min_size(Vec2::new(0.0, row_h)));
                let resp = if needs {
                    let r = [16000u32, 32000, 48000].into_iter().find(|r| r / 2 >= x).unwrap_or(48000);
                    resp.on_hover_text(format!(
                        "Needs Upfront {} kHz: switches decoding and re-decodes the files (cached)",
                        r / 1000
                    ))
                } else {
                    resp.on_hover_text(format!("Show 0-{} kHz", x / 1000))
                };
                if resp.clicked() {
                    if needs {
                        let r = [16000u32, 32000, 48000].into_iter().find(|r| r / 2 >= x).unwrap_or(48000);
                        this.set_decode(DecodeMode::Upfront, r);
                        this.info(format!("Switched to Upfront {} kHz for the 0-{} kHz view", r / 1000, x / 1000));
                    }
                    this.cfg.max_frequency = x;
                    this.cfg.freq_zoom = 0;
                    this.cfg.freq_scroll = 0.0;
                }
            }
        };
        let row_clip = row_rect.intersect(ui.clip_rect());
        let row1_rect = Rect::from_min_size(row_rect.min, Vec2::new(row_rect.width(), row_h));
        let row2_rect = Rect::from_min_size(row_rect.min + Vec2::new(0.0, row_h + bar_gap), Vec2::new(row_rect.width(), row_h));
        let mut widths = [0.0_f32; 2];
        if controls_wrapped {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row1_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[0] = ui.horizontal(|ui| group_a(self, ui)).response.rect.width();
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(row2_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[1] = ui.horizontal(|ui| group_b(self, ui)).response.rect.width();
            });
        } else {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[0] = ui.horizontal(|ui| group_a(self, ui)).response.rect.width();
                ui.separator();
                widths[1] = ui.horizontal(|ui| group_b(self, ui)).response.rect.width();
            });
        }
        if (widths[0] - self.controls_widths[0]).abs() > 0.5 || (widths[1] - self.controls_widths[1]).abs() > 0.5 {
            self.controls_widths = widths;
            ctx.request_repaint();
        }
    }
}
