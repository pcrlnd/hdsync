//! The Custom colors window: three colour wheels with brightness sliders.

use super::PitchApp;
use crate::config::{ColorScheme, Rgb};
use crate::i18n::tr;
use crate::icons;
use eframe::egui::ecolor::{hsv_from_rgb, rgb_from_hsv};
use eframe::egui::{self, Align, Color32, Layout, Mesh, Pos2, RichText, Sense, Shape, Stroke, Vec2};

/// Diameter of the colour wheels in points.
const WHEEL: f32 = 150.0;
/// Triangles in the wheel's fan (divisible by 6, so the primary and secondary colours sit on vertices).
const SEGMENTS: usize = 96;

/// 8-bit colour of a hue, saturation and value (all 0..1, gamma-encoded sRGB).
fn rgb_of(hsv: [f32; 3]) -> Rgb {
    let [r, g, b] = rgb_from_hsv((hsv[0], hsv[1], hsv[2]));
    Rgb([r, g, b].map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8))
}

fn hsv_of(rgb: Rgb) -> [f32; 3] {
    let (h, s, v) = hsv_from_rgb(rgb.0.map(|c| c as f32 / 255.0));
    [h, s, v]
}

fn color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.0[0], rgb.0[1], rgb.0[2])
}

/// The hue wheel at full brightness: white in the centre, pure hues on the rim.
fn wheel_mesh(center: Pos2, radius: f32) -> Mesh {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, Color32::WHITE);
    for i in 0..=SEGMENTS {
        let h = i as f32 / SEGMENTS as f32;
        let a = h * std::f32::consts::TAU;
        mesh.colored_vertex(center + radius * Vec2::new(a.cos(), a.sin()), color32(rgb_of([h, 1.0, 1.0])));
    }
    for i in 0..SEGMENTS as u32 {
        mesh.add_triangle(0, i + 1, i + 2);
    }
    mesh
}

/// One colour: wheel (hue, saturation), brightness slider and a sample. Returns true when `rgb` changed.
fn color_editor(ui: &mut egui::Ui, heading: &str, hsv: &mut [f32; 3], rgb: &mut Rgb) -> bool {
    // The stored hue and saturation survive value 0 and saturation 0; they are only
    // recomputed when the config colour no longer matches (first use, reset).
    if rgb_of(*hsv) != *rgb {
        *hsv = hsv_of(*rgb);
    }
    ui.label(RichText::new(heading).strong());
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(WHEEL), Sense::click_and_drag());
    let (center, radius) = (rect.center(), WHEEL / 2.0 - 1.0);
    if let Some(pos) = response.interact_pointer_pos() {
        let d = pos - center;
        if d.length() > 0.5 {
            hsv[0] = (d.y.atan2(d.x) / std::f32::consts::TAU).rem_euclid(1.0);
        }
        hsv[1] = (d.length() / radius).min(1.0);
    }
    let painter = ui.painter();
    painter.add(Shape::mesh(wheel_mesh(center, radius)));
    painter.circle_stroke(center, radius, Stroke::new(1.0, ui.visuals().widgets.noninteractive.fg_stroke.color));
    let a = hsv[0] * std::f32::consts::TAU;
    let marker = center + hsv[1] * radius * Vec2::new(a.cos(), a.sin());
    painter.circle_stroke(marker, 5.0, Stroke::new(3.5, Color32::BLACK));
    painter.circle_stroke(marker, 5.0, Stroke::new(1.5, Color32::WHITE));

    ui.add_space(4.0);
    let mut percent = hsv[2] * 100.0;
    ui.spacing_mut().slider_width = 84.0;
    if ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).fixed_decimals(0).suffix("%")).changed() {
        hsv[2] = percent / 100.0;
    }

    let new = rgb_of(*hsv);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        ui.painter().rect_filled(r, 3.0, color32(new));
        ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, ui.visuals().widgets.noninteractive.fg_stroke.color), egui::StrokeKind::Inside);
        ui.monospace(String::from(new));
    });
    let changed = new != *rgb;
    *rgb = new;
    changed
}

impl PitchApp {
    /// The Custom colors window. It only exists while the Custom scheme is selected.
    pub(super) fn custom_colors_window(&mut self, ctx: &egui::Context) {
        if self.cfg.color_scheme != ColorScheme::Custom {
            self.show_custom_colors = false;
        }
        if !self.show_custom_colors {
            return;
        }
        let mut open = true;
        super::windows::window_new(ctx, icons::prefixed(icons::PALETTE, tr("Custom colors")), true)
            .collapsible(false)
            .title_frame(super::windows::title_frame(ctx))
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    let cfg = &mut self.cfg;
                    let rgbs = [&mut cfg.custom_original, &mut cfg.custom_overlap, &mut cfg.custom_second];
                    let headings = [tr("Original"), tr("Overlap"), tr("Second track")];
                    for ((rgb, hsv), heading) in rgbs.into_iter().zip(self.custom_hsv.iter_mut()).zip(headings) {
                        ui.allocate_ui_with_layout(Vec2::new(WHEEL + 4.0, 0.0), Layout::top_down(Align::Center), |ui| {
                            ui.set_width(WHEEL + 4.0);
                            color_editor(ui, heading, hsv, rgb);
                        });
                    }
                });
            });
        if !open {
            self.show_custom_colors = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_round_trip_keeps_the_colour() {
        let mut colors = vec![[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [242, 204, 0], [255, 140, 0], [0, 115, 255], [128, 128, 128], [1, 2, 3], [254, 253, 252]];
        for i in 0..200u32 {
            colors.push([(i * 37 % 256) as u8, (i * 91 % 256) as u8, (i * 53 % 256) as u8]);
        }
        for c in colors {
            let rgb = Rgb(c);
            assert_eq!(rgb_of(hsv_of(rgb)), rgb, "{c:?}");
        }
    }
}
