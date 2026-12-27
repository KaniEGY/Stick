//! Motion is frozen into the raster brush descriptor at pen-down. Only
//! disposable render points move. The authored path remains editable.
use crate::project::{Stroke, StrokePoint};
use std::f32::consts::TAU;
const PREFIX: &str = "stick:wiggle:1:";

pub struct Motion {
    pub active: bool,
    pub rate: f32,
    pub percent: u8,
    pub paused: bool,
    pub preview_ms:u64,
}
impl Default for Motion {
    fn default() -> Self {
        Self {
            active: false,
            rate: 1.5,
            percent: 3,
            paused: false,
            preview_ms:40,
        }
    }
}
impl Motion {
    pub fn descriptor(&self) -> String {
        format!(
            "{PREFIX}{}:{}",
            (self.rate.clamp(0.1, 5.) * 10.).round() as u8,
            self.percent.clamp(1, 10)
        )
    }
    pub fn canvas(
        &self,
        stroke: &Stroke,
        time: f64,
        playing: bool,
        ctx: &egui::Context,
    ) -> Option<Stroke> {
        if playing {
            return at(stroke, time);
        }
        if self.paused {
            return None;
        }
        let result = live(stroke, time)?;
        ctx.request_repaint_after(std::time::Duration::from_millis(self.preview_ms));
        Some(result)
    }
    pub fn swatch(&self, ui: &mut egui::Ui, title: &str, selected: bool) -> egui::Response {
        let (r, res) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 55.), egui::Sense::click());
        if ui.is_rect_visible(r) {
            let paint = ui.painter();
            let color = if self.active {
                egui::Color32::from_rgb(25, 98, 151)
            } else if res.hovered() {
                egui::Color32::from_rgb(54, 65, 87)
            } else {
                egui::Color32::from_rgb(33, 43, 58)
            };
            paint.rect_filled(r, 7., color);
            paint.text(
                r.left_top() + egui::vec2(10., 5.),
                egui::Align2::LEFT_TOP,
                title,
                egui::FontId::proportional(13.),
                egui::Color32::WHITE,
            );
            let phase = if self.active && selected {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(40));
                (ui.input(|i| i.time) * self.rate as f64).rem_euclid(1.) as f32 * TAU
            } else {
                0.
            };
            let pts = (0..=60)
                .map(|i| {
                    let t = i as f32 / 60.;
                    let y = (t * TAU * 2.0 - phase).sin() * (2. + self.percent as f32);
                    r.left_top() + egui::vec2(12. + (r.width() - 24.) * t, 36. + y)
                })
                .collect();
            paint.add(egui::Shape::line(
                pts,
                egui::Stroke::new(3.0_f32, crate::studio_ui::MINT),
            ));
        }
        res
    }
}
fn settings(s: &Stroke) -> Option<(f32, f32)> {
    if s.is_vector {
        return None;
    }
    let (speed, amount) = s
        .brush_texture_id
        .as_deref()?
        .strip_prefix(PREFIX)?
        .split_once(':')?;
    let speed = speed.parse::<u8>().ok()?;
    let amount = amount.parse::<u8>().ok()?;
    ((1..=50).contains(&speed) && (1..=10).contains(&amount))
        .then_some((speed as f32 / 10., amount as f32 / 100.))
}
pub fn active(s: &Stroke) -> bool {
    settings(s).is_some()
}
pub fn at(s: &Stroke, time: f64) -> Option<Stroke> {
    deform(s, time, usize::MAX, 4096)
}

/// Only the interactive mesh is decimated. Playback and export use the complete path.
pub fn live(s: &Stroke, time: f64) -> Option<Stroke> {
    deform(s, time, 640, 384)
}
fn deform(s: &Stroke, time: f64, limit: usize, mut extra: usize) -> Option<Stroke> {
    let (rate, fraction) = settings(s)?;
    let n = s.points.len().min(limit);
    let samples = || (0..n).map(|i| &s.points[i * (s.points.len() - 1) / (n - 1).max(1)]);
    let first = s.points.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for p in samples() {
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
    }
    let extent = (x1 - x0).max(y1 - y0).max(s.base_width).max(1.);
    let amplitude = extent * fraction;
    let wavelength = (extent * 0.5).max(s.base_width * 4.).max(14.);
    let phase = (time * rate as f64).rem_euclid(1.) as f32 * TAU;
    let mut out = Stroke {
        points: Vec::with_capacity(n + extra.min(128)),
        brush_texture_id: None,
        color: s.color,
        fill_color: s.fill_color,
        base_width: s.base_width,
        is_vector: s.is_vector,
        brush_preset: s.brush_preset,
        tip_shape: s.tip_shape,
        opacity: s.opacity,
        ink_id: s.ink_id,
    };
    let mut walked = 0.;
    let mut prev = first;
    // Subdivide sparse mouse segments so even a fast two-point line can bend.
    // A stable normal prevents abrupt flips at cusps and pressure changes.
    let last = s.points.last()?;
    let (dx, dy) = if (last.x - first.x).hypot(last.y - first.y) > extent * 0.2 {
        (last.x - first.x, last.y - first.y)
    } else {
        (x1 - x0, y1 - y0)
    };
    let length = dx.hypot(dy);
    let (nx, ny) = if length > 0.001 {
        (-dy / length, dx / length)
    } else {
        (0., 1.)
    };
    for p in samples() {
        let (vx, vy) = (p.x - prev.x, p.y - prev.y);
        let step = vx.hypot(vy);
        let count = (step * 24. / wavelength).ceil().clamp(1., 96.) as usize;
        let n = count.min(extra + 1);
        extra -= n - 1;
        for k in 1..=n {
            let t = k as f32 / n as f32;
            let wave = (walked + t * step) / wavelength * TAU - phase;
            let normal = amplitude * wave.sin();
            let along = amplitude * 0.23 * wave.cos();
            out.points.push(StrokePoint {
                x: prev.x + vx * t + nx * normal - ny * along,
                y: prev.y + vy * t + ny * normal + nx * along,
                pressure: prev.pressure + (p.pressure - prev.pressure) * t,
            });
        }
        walked += step;
        prev = p;
    }
    Some(out)
}
pub fn frame_time(frame: usize, fps: u32) -> f64 {
    frame.saturating_sub(1) as f64 / fps.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn very_long_active_stroke_has_a_bounded_mesh_and_full_export() {
        let mut stroke: Stroke = serde_json::from_str("{}").unwrap();
        stroke.brush_texture_id = Some(Motion::default().descriptor());
        stroke.points = (0..20000)
            .map(|x| StrokePoint {
                x: x as f32,
                y: 0.,
                pressure: 1.,
            })
            .collect();
        let preview = live(&stroke, 0.25).unwrap();
        assert!(preview.points.len() <= 1024);
        let full = at(&stroke, 0.25).unwrap();
        assert!(full.points.len() >= 20000);
        assert_eq!(stroke.points.len(), 20000);
        assert_eq!(preview.points.first(), full.points.first());
        assert_eq!(preview.points.last(), full.points.last());
    }
}

#[test]
fn canvas_uses_wall_time_when_idle_but_not_for_frozen_preview_or_playback() {
    let ctx = egui::Context::default();
    let mut m = Motion::default();
    let mut s: Stroke = serde_json::from_str("{}").unwrap();
    s.brush_texture_id = Some(m.descriptor());
    s.points = vec![
        StrokePoint {
            x: 5.,
            y: 2.,
            pressure: 1.,
        },
        StrokePoint {
            x: 200.,
            y: 2.,
            pressure: 1.,
        },
    ];
    assert!(!m.active);
    let a = m.canvas(&s, 0., false, &ctx).unwrap();
    let b = m.canvas(&s, 0.15, false, &ctx).unwrap();
    assert_ne!(a.points, b.points);
    m.paused = true;
    assert!(m.canvas(&s, 0.15, false, &ctx).is_none());
    assert_eq!(m.canvas(&s, 0.15, true, &ctx), at(&s, 0.15));
    s.brush_texture_id = None;
    m.paused = false;
    m.active = true;
    assert!(m.canvas(&s, 0.1, false, &ctx).is_none());
}
