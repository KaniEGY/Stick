//! Raster ink and wet finger. Both create normal embedded paint, so masks,
//! undo, online edits, transforms, the eyedropper and export see the same pixels.
use crate::*;
use egui::{pos2, Pos2, Rect};
use tiny_skia::{Pixmap, Transform};

pub struct Gradient {
    pub active: bool,
    pub end: [u8; 4],
    pub balance: u8,
}
impl Default for Gradient {
    fn default() -> Self {
        Self {
            active: false,
            end: [82, 150, 255, 255],
            balance: 50,
        }
    }
}
impl Gradient {
    pub fn descriptor(&self) -> String {
        format!(
            "stick:blend:1:{:08x}:{}",
            u32::from_be_bytes(self.end),
            self.balance
        )
    }
    fn parse(s: &Stroke) -> Option<Self> {
        let (hex, share) = s
            .brush_texture_id
            .as_deref()?
            .strip_prefix("stick:blend:1:")?
            .split_once(':')?;
        Some(Self {
            active: true,
            end: u32::from_str_radix(hex, 16).ok()?.to_be_bytes(),
            balance: share.parse::<u8>().ok()?.clamp(5, 95),
        })
    }
    fn color(&self, start: [u8; 4], t: f32) -> [u8; 4] {
        let mid = self.balance.clamp(5, 95) as f32 / 100.;
        let t = t.clamp(0., 1.);
        let f = if t < mid {
            0.5 * t / mid
        } else {
            0.5 + 0.5 * (t - mid) / (1. - mid)
        };
        std::array::from_fn(|i| (start[i] as f32 * (1. - f) + self.end[i] as f32 * f).round() as u8)
    }
    pub fn paint_sample(&self, p: &egui::Painter, r: Rect, start: [u8; 4], opacity: f32) {
        let mut mesh = egui::Mesh::default();
        for i in 0..=64 {
            let t = i as f32 / 64.;
            let [a, b, c, d] = self.color(start, t);
            let color = egui::Color32::from_rgba_unmultiplied(a, b, c, (opacity * d as f32) as u8);
            let x = r.left() + 4. + (r.width() - 8.) * t;
            let y = r.center().y + (t * std::f32::consts::TAU).sin() * r.height() * 0.18;
            let radius = 0.8 + r.height() * 0.13 * (t * std::f32::consts::PI).sin();
            mesh.colored_vertex(pos2(x, y - radius), color);
            mesh.colored_vertex(pos2(x, y + radius), color);
            if i > 0 {
                let n = i * 2;
                mesh.add_triangle(n - 2, n - 1, n);
                mesh.add_triangle(n - 1, n, n + 1);
            }
        }
        p.add(egui::Shape::mesh(mesh));
    }
    pub fn sample(&self, ui: &mut egui::Ui, start: [u8; 4], opacity: f32) {
        let (r, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.), egui::Sense::hover());
        ui.painter()
            .rect_filled(r, 8., egui::Color32::from_gray(149));
        self.paint_sample(ui.painter(), r.shrink(3.), start, opacity);
    }
}

// Project each covered pixel onto the nearest piece of the path. Distance
// along the path, not point count or bounding-box X, drives the transition.
// Coalesce very close samples for wide tips. Keep original pressure coverage.
pub fn finish(ink: &Stroke, w: u32, h: u32) -> Option<Stroke> {
    let gradient = Gradient::parse(ink)?;
    let mut mask = ink.clone();
    mask.color = [255; 4];
    mask.brush_texture_id = None;
    mask.opacity = 1.;
    let Some((mut pixels, (x, y))) = raster_patch::rasterize(&mask, w, h) else {
        // The embedded paint format limits the crop to 16 megapixels. Only
        // downsample oversized marks and restore their original world bounds.
        if w.max(h) <= 4096 || ink.points.is_empty() {
            return None;
        }
        let mut smaller = ink.clone();
        for p in &mut smaller.points {
            p.x *= 0.5;
            p.y *= 0.5;
        }
        smaller.base_width *= 0.5;
        let mut patch = finish(&smaller, w.div_ceil(2), h.div_ceil(2))?;
        for p in &mut patch.points {
            p.x *= 2.;
            p.y *= 2.;
        }
        return Some(patch);
    };
    let origin = egui::vec2(x as f32, y as f32);
    let width = pixels.width() as usize;
    let height = pixels.height() as usize;
    let mut nearest = vec![f32::INFINITY; width * height];
    let mut path = Vec::new();
    let radius = ink.base_width.clamp(1., 120.) * 1.4 + 3.;
    for (i, point) in ink.points.iter().enumerate() {
        let at = pos2(point.x, point.y) - origin;
        if i + 1 == ink.points.len()
            || path
                .last()
                .is_none_or(|p: &Pos2| p.distance(at) >= radius * 0.12)
        {
            path.push(at);
        }
    }
    if path.len() == 1 {
        path.push(path[0]);
    }
    let length = path
        .windows(2)
        .map(|ab| ab[1].distance(ab[0]))
        .sum::<f32>()
        .max(0.001);
    let mut walked = 0.;
    let data = pixels.data_mut();
    for pair in path.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let delta = b - a;
        let len = delta.length();
        let n = (len / radius).ceil().clamp(1., 8192.) as usize;
        for section in 0..n {
            let from = a + delta * (section as f32 / n as f32);
            let to = a + delta * ((section + 1) as f32 / n as f32);
            let bounds = Rect::from_two_pos(from, to).expand(radius);
            for j in bounds.top() as usize..(bounds.bottom().ceil() as usize).min(height) {
                for i in bounds.left() as usize..(bounds.right().ceil() as usize).min(width) {
                    let k = j * width + i;
                    let px = &mut data[k * 4..k * 4 + 4];
                    if px[3] == 0 {
                        continue;
                    }
                    let v = pos2(i as f32 + 0.5, j as f32 + 0.5) - a;
                    let f = (v.dot(delta) / delta.length_sq().max(0.00001)).clamp(0., 1.);
                    let d = (v - delta * f).length_sq();
                    if d >= nearest[k] {
                        continue;
                    }
                    nearest[k] = d;
                    let u = ((walked + len * f) / length * 65535.).round() as u16;
                    px[..2].copy_from_slice(&u.to_be_bytes());
                }
            }
        }
        walked += len;
    }
    for (distance, px) in nearest.iter().zip(data.as_chunks_mut::<4>().0.iter_mut()) {
        if px[3] == 0 {
            continue;
        }
        let t = if distance.is_finite() {
            u16::from_be_bytes([px[0], px[1]]) as f32 / 65535.
        } else {
            0.
        };
        let color = gradient.color(ink.color, t);
        let alpha =
            (px[3] as f32 * color[3] as f32 / 255. * ink.opacity.clamp(0., 1.)).round() as u8;
        for i in 0..3 {
            px[i] = ((color[i] as u16 * alpha as u16 + 127) / 255) as u8;
        }
        px[3] = alpha;
    }
    raster_patch::from_pixmap(&pixels, (x, y))
}

#[derive(Default)]
pub struct Smudge {
    pub enabled: bool,
    gesture: Option<Drag>,
}
struct Drag {
    key: (usize, usize, u32, u32),
    last: Pos2,
    pigment: Option<[f32; 3]>,
    radius: f32,
    strength: f32,
    tiles: std::collections::BTreeMap<(u32, u32), Tile>,
}
struct Tile {
    source: Pixmap,
    paint: Pixmap,
    texture: Option<egui::TextureHandle>,
    dirty: bool,
}
const TILE: u32 = 192;
impl Tile {
    fn new(origin: (u32, u32), strokes: &[Stroke]) -> Self {
        let mut source = Pixmap::new(TILE, TILE).unwrap();
        let ts = Transform::from_translate(-(origin.0 as f32), -(origin.1 as f32));
        let rect = Rect::from_min_size(
            pos2(origin.0 as f32, origin.1 as f32),
            egui::Vec2::splat(TILE as f32),
        );
        for s in strokes.iter().filter(|s| !s.is_vector && s.opacity > 0.) {
            let mut bounds = Rect::NOTHING;
            for p in &s.points {
                bounds.extend_with(pos2(p.x, p.y));
            }
            if rect.intersects(bounds.expand(4. * s.base_width + 3.)) {
                exporter::draw_skia_stroke(&mut source, s, ts);
            }
        }
        Self {
            source,
            paint: Pixmap::new(TILE, TILE).unwrap(),
            texture: None,
            dirty: false,
        }
    }
}
impl Drag {
    fn dab(
        &mut self,
        at: Pos2,
        strokes: &[Stroke],
        mask: Option<&pixel_selection::PixelSelection>,
    ) {
        let (_, _, w, h) = self.key;
        let r = self.radius;
        let x0 = ((at.x - r) as u32).min(w);
        let y0 = ((at.y - r) as u32).min(h);
        let x1 = ((at.x + r).ceil() as u32).min(w);
        let y1 = ((at.y + r).ceil() as u32).min(h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let mut sum = [0f32; 3];
        let mut weight = 0.;
        for ty in y0 / TILE..=(y1 - 1) / TILE {
            for tx in x0 / TILE..=(x1 - 1) / TILE {
                let (ox, oy) = (tx * TILE, ty * TILE);
                if self.tiles.len() >= 192 && !self.tiles.contains_key(&(ox, oy)) {
                    continue;
                }
                let tile = self
                    .tiles
                    .entry((ox, oy))
                    .or_insert_with(|| Tile::new((ox, oy), strokes));
                let source = tile.source.data();
                let paint = tile.paint.data_mut();
                for y in y0.max(oy)..y1.min(oy + TILE) {
                    for x in x0.max(ox)..x1.min(ox + TILE) {
                        let falloff =
                            1. - (pos2(x as f32 + 0.5, y as f32 + 0.5) - at).length_sq() / (r * r);
                        if falloff <= 0. || mask.is_some_and(|m| !m.contains(x, y)) {
                            continue;
                        }
                        let i = (((y - oy) * TILE + (x - ox)) * 4) as usize;
                        let src = &source[i..i + 4];
                        if src[3] == 0 {
                            continue;
                        }
                        let dst = &mut paint[i..i + 4];
                        let coverage = src[3] as f32 / 255.;
                        let a = dst[3] as f32 / 255.;
                        let k = falloff * falloff * coverage;
                        let mut rgb = [0.; 3];
                        for c in 0..3 {
                            rgb[c] = dst[c] as f32 + (1. - a) * src[c] as f32 / coverage;
                            sum[c] += k * rgb[c];
                        }
                        weight += k;
                        if let Some(pigment) = self.pigment {
                            if (0..3).all(|c| (rgb[c] - pigment[c]).abs() < 1.) {
                                continue;
                            }
                            let f = k * self.strength * 0.7;
                            let alpha = (255. * (f + (1. - f) * a)).round() as u8;
                            for c in 0..3 {
                                dst[c] = (dst[c] as f32 * (1. - f) + pigment[c] * f)
                                    .round()
                                    .min(alpha as f32)
                                    as u8;
                            }
                            dst[3] = alpha;
                            tile.dirty = true;
                        }
                    }
                }
            }
        }
        if weight > 0. {
            let avg = sum.map(|v| v / weight);
            self.pigment = Some(self.pigment.map_or(avg, |old| {
                std::array::from_fn(|i| old[i] * 0.78 + avg[i] * 0.22)
            }));
        }
    }
}
impl Smudge {
    pub fn cancel(&mut self) {
        self.gesture = None;
    }
    pub fn preview(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        map: impl Fn(Pos2) -> Pos2,
    ) {
        let Some(drag) = self.gesture.as_mut() else {
            return;
        };
        for (&(x, y), tile) in &mut drag.tiles {
            if tile.dirty {
                let img = egui::ColorImage::from_rgba_premultiplied(
                    [TILE as usize; 2],
                    tile.paint.data(),
                );
                if let Some(handle) = &mut tile.texture {
                    handle.set(img, egui::TextureOptions::LINEAR);
                } else {
                    tile.texture =
                        Some(ctx.load_texture("finger", img, egui::TextureOptions::LINEAR));
                }
                tile.dirty = false;
            }
            if let Some(handle) = &tile.texture {
                let mut mesh = egui::Mesh::with_texture(handle.id());
                for (u, v) in [(0., 0.), (1., 0.), (1., 1.), (0., 1.)] {
                    mesh.vertices.push(egui::epaint::Vertex {
                        pos: map(pos2(x as f32 + u * TILE as f32, y as f32 + v * TILE as f32)),
                        uv: pos2(u, v),
                        color: egui::Color32::WHITE,
                    });
                }
                mesh.indices.extend([0, 1, 2, 0, 2, 3]);
                painter.add(egui::Shape::mesh(mesh));
            }
        }
    }
}
impl StickApp {
    pub fn smudge_drag(&mut self, at: Pos2, start: bool) {
        if self.is_active_layer_locked() || self.editing_symbol_name.is_some() {
            return;
        }
        let key = self.selection_context();
        let Some(layer) = self.project.layers.get(key.0).filter(|l| l.visible) else {
            return;
        };
        if start {
            self.extras.smudge.gesture = Some(Drag {
                key,
                last: at,
                pigment: None,
                radius: self.sculpt_radius.clamp(8., 180.),
                strength: self.sculpt_strength.clamp(0.05, 1.),
                tiles: Default::default(),
            });
        }
        let Some(drag) = self.extras.smudge.gesture.as_mut().filter(|d| d.key == key) else {
            return;
        };
        let delta = at - drag.last;
        if !start && delta.length() < 1. {
            return;
        }
        let fd = self.project.layer_frame_view(layer, key.1);
        let count = (delta.length() / (drag.radius * 0.25))
            .ceil()
            .clamp(1., 128.) as usize;
        for i in 1..=count {
            drag.dab(
                drag.last + delta * (i as f32 / count as f32),
                &fd.strokes,
                self.pixel_selection.as_ref(),
            );
        }
        drag.last = at;
    }
    pub fn finish_smudge(&mut self, time: f64) {
        let Some(drag) = self.extras.smudge.gesture.take() else {
            return;
        };
        if self.selection_context() != drag.key
            || self.is_active_layer_locked()
            || self.active_tool_ui != ActiveToolUI::Sculpt
        {
            return;
        }
        let mut strokes: Vec<_> = drag
            .tiles
            .into_iter()
            .filter_map(|(origin, tile)| raster_patch::from_pixmap(&tile.paint, origin))
            .collect();
        if strokes.is_empty() {
            return;
        }
        self.save_undo_state();
        self.ensure_editable_keyframe();
        let target = &mut self.project.layers[drag.key.0]
            .keyframes
            .entry(drag.key.1)
            .or_default()
            .strokes;
        if self.online_session.is_some() {
            online_ink::identify(target, &mut strokes);
        }
        target.extend(strokes);
        self.has_unsaved_changes = true;
        self.record_frame_drawn_activity(time);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn ink(points: &[(f32, f32)], color: [u8; 4]) -> Stroke {
        let mut s: Stroke = serde_json::from_str("{}").unwrap();
        s.color = color;
        s.is_vector = false;
        s.opacity = 1.;
        s.base_width = 10.;
        s.brush_preset = KritaBrushPreset::GPenInk;
        s.points = points
            .iter()
            .map(|&(x, y)| StrokePoint { x, y, pressure: 1. })
            .collect();
        s
    }
    #[test]
    fn arc_gradient_survives_curves_opacity_eyedropper_and_export() {
        let g = Gradient {
            active: true,
            end: [0, 0, 255, 255],
            balance: 75,
        };
        let mut s = ink(
            &[(12., 12.), (13., 12.), (14., 12.), (60., 12.), (60., 60.)],
            [255, 0, 0, 255],
        );
        s.opacity = 0.5;
        s.brush_texture_id = Some(g.descriptor());
        let patch = finish(&s, 80, 80).unwrap();
        let color = |x, y| {
            selection_tools::pick_color(std::slice::from_ref(&patch), pos2(x, y), 0.).unwrap()
        };
        let first = color(13., 12.);
        let last = color(60., 59.);
        let half = color(52., 12.);
        assert!(first[0] > 242 && first[2] < 12, "{first:?}");
        assert!(last[2] > 240 && last[0] < 15, "{last:?}");
        assert!(half[0] > half[2] && half[2] > 55, "{half:?}");
        let mut exported = Pixmap::new(80, 80).unwrap();
        exporter::draw_skia_stroke(&mut exported, &patch, Transform::identity());
        assert!((126..=129).contains(&exported.pixel(13, 12).unwrap().alpha()));
        assert!(exported.pixel(60, 59).unwrap().blue() > 115);
        assert!(exported.pixel(25, 45).unwrap().alpha() == 0);
    }
    #[test]
    fn finger_mixes_across_tiles_in_one_undo_and_leaves_unpainted_pixels_alone() {
        let mut app = StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.active_tool_ui = ActiveToolUI::Sculpt;
        app.extras.smudge.enabled = true;
        app.sculpt_radius = 10.;
        app.sculpt_strength = 0.9;
        let mut pix = Pixmap::new(100, 36).unwrap();
        for (i, px) in pix.data_mut().chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(if i % 100 < 50 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
        let original = raster_patch::from_pixmap(&pix, (142, 20)).unwrap();
        let l = app.active_layer_idx;
        app.project.layers[l]
            .keyframes
            .entry(1)
            .or_default()
            .strokes = vec![original.clone()];
        app.smudge_drag(pos2(165., 34.), true);
        app.smudge_drag(pos2(215., 34.), false);
        app.finish_smudge(0.);
        let marks = &app.project.layers[l].keyframes[&1].strokes;
        assert!(marks.len() > 1);
        assert_eq!(marks[0], original);
        let mut render = Pixmap::new(256, 80).unwrap();
        for s in marks {
            exporter::draw_skia_stroke(&mut render, s, Transform::identity());
        }
        let mixed = render.pixel(194, 34).unwrap();
        assert!(mixed.red() > 12 && mixed.blue() > 12, "{mixed:?}");
        assert_eq!(render.pixel(194, 10).unwrap().alpha(), 0);
        app.undo();
        assert_eq!(app.project.layers[l].keyframes[&1].strokes, vec![original]);
    }
}
