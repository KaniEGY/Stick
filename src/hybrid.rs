//! Low latency, display-only ink. Preserve the document and final stroke
//! sampler at full precision. Never put simplified points on the wire.
use crate::{
    paint_studio::Preview,
    project::{BrushTipShape, KritaBrushPreset as Brush, Stroke, StrokePoint},
    texture_brush::{gpu, TextureBrush},
};
use egui::{Color32, Pos2};
use lyon_tessellation::{
    math::point, path::Path, BuffersBuilder, LineCap, LineJoin, StrokeOptions, StrokeTessellator,
    StrokeVertex, VertexBuffers,
};

#[derive(Clone, Copy)]
pub(crate) struct Pencil {
    pub key: &'static str,
    pub en: &'static str,
    pub ar: &'static str,
    pub opacity: f32,
    pub size: f32,
    pub texture: TextureBrush,
}
// The ordinary graphite preset remains a readable fallback on v5 peers.
pub(crate) const PENCILS: [Pencil; 5] = [
    Pencil {
        key: "sketch:2h",
        en: "2H · Construction",
        ar: "تخطيط خفيف 2H",
        opacity: 0.62,
        size: 3.,
        texture: TextureBrush::Draft,
    },
    Pencil {
        key: "sketch:hb",
        en: "HB · Mechanical",
        ar: "سنون HB",
        opacity: 0.86,
        size: 2.,
        texture: TextureBrush::Mechanical,
    },
    Pencil {
        key: "sketch:6b",
        en: "6B · Velvet graphite",
        ar: "رصاص غامق 6B",
        opacity: 0.88,
        size: 8.,
        texture: TextureBrush::BlackLead,
    },
    Pencil {
        key: "sketch:hatch",
        en: "Crosshatch",
        ar: "تهشير",
        opacity: 0.79,
        size: 22.,
        texture: TextureBrush::Hatch,
    },
    Pencil {
        key: "sketch:side",
        en: "Side shading",
        ar: "تظليل جانبي",
        opacity: 0.54,
        size: 30.,
        texture: TextureBrush::SideLead,
    },
];
pub(crate) fn pencil(key: Option<&str>) -> Option<Pencil> {
    let key = key?;
    PENCILS.iter().copied().find(|v| v.key == key)
}

// Gain is a function of visible travel, not tablet polling frequency. Fast
// sweeps catch up immediately. Tiny movements still benefit from the stabilizer.
pub(crate) fn follow(raw: Pos2, filtered: Pos2, zoom: f32, weight: f32) -> Pos2 {
    let d = filtered - raw;
    let radius = (0.45 + weight * 2.2) / zoom.max(0.05);
    if d.length_sq() <= radius * radius {
        filtered
    } else {
        raw + d.normalized() * radius
    }
}

fn trace(points: &[StrokePoint], budget: usize) -> impl Iterator<Item = &StrokePoint> {
    // Keep a full resolution tail so the tip never waits for a thinning interval.
    let tail = points.len().saturating_sub(64);
    let stride = tail.div_ceil(budget - 64).max(1);
    points[..tail].iter().step_by(stride).chain(&points[tail..])
}
fn pen_mesh(
    s: &Stroke,
    scale: f32,
    map: &impl Fn(Pos2) -> Pos2,
    budget: usize,
) -> Option<egui::Mesh> {
    let width = s.base_width * scale;
    if !width.is_finite() || !(0.8..=2048.).contains(&width) {
        return None;
    }
    let mut builder = Path::builder_with_attributes(1);
    let mut prev = None::<Pos2>;
    let mut n = 0;
    for p in trace(&s.points, budget) {
        let q = map(egui::pos2(p.x, p.y));
        if !q.is_finite() || !p.pressure.is_finite() {
            return None;
        }
        if prev.is_some_and(|v| v.distance_sq(q) < 0.0025) {
            continue;
        }
        let pressure = if s.brush_preset == Brush::Fineliner {
            1.
        } else {
            p.pressure.clamp(0.02, 2.)
        };
        let attrs = [pressure.max(0.65 / width)];
        if n == 0 {
            builder.begin(point(q.x, q.y), &attrs);
        } else {
            builder.line_to(point(q.x, q.y), &attrs);
        }
        prev = Some(q);
        n += 1;
    }
    if n < 2 {
        return None;
    }
    builder.end(false);
    let path = builder.build();
    let options = StrokeOptions::default()
        .with_line_cap(LineCap::Round)
        .with_line_join(LineJoin::Round)
        .with_line_width(width)
        .with_variable_line_width(0)
        .with_tolerance(0.35);
    let [r, g, b, a] = s.color;
    let ink = Color32::from_rgba_unmultiplied(r, g, b, (a as f32 * s.opacity.clamp(0., 1.)) as u8);
    let mut out: VertexBuffers<egui::epaint::Vertex, u32> = VertexBuffers::new();
    let mut build = BuffersBuilder::new(&mut out, |v: StrokeVertex| {
        let pos = v.position();
        egui::epaint::Vertex {
            pos: egui::pos2(pos.x, pos.y),
            color: ink,
            uv: egui::epaint::WHITE_UV,
        }
    });
    StrokeTessellator::new()
        .tessellate_path(&path, &options, &mut build)
        .ok()?;
    if out.indices.is_empty() || !out.vertices.iter().all(|v| v.pos.is_finite()) {
        return None;
    }
    Some(egui::Mesh {
        indices: out.indices,
        vertices: out.vertices,
        ..Default::default()
    })
}
// Dense pen outlines are resampled at roughly one document pixel. Avoid
// tessellating thousands of redundant vertices on straight runs. Each candidate
// chord checks ALL original points, including their order (a turn back must
// survive). Bound work to blocks of 16. Saved points and export stay intact.
fn preview_contour(path: &[(f32, f32)]) -> Vec<(f32, f32)> {
    const ERROR: f32 = 1.0 / 512.0;
    let mut points = Vec::with_capacity(path.len());
    let mut start = 0;
    while start < path.len() {
        points.push(path[start]);
        let origin = Pos2::from(path[start]);
        let mut span = (path.len() - start - 1).min(16);
        while span > 1 {
            let d = Pos2::from(path[start + span]) - origin;
            let length_sq = d.length_sq();
            let mut last = 0.0;
            let flat = length_sq > 0.0 && length_sq.is_finite()
                && path[start+1..start+span].iter().all(|&p| {
                    let v = Pos2::from(p) - origin;
                    let along = d.dot(v);
                    let cross = d.x * v.y - d.y * v.x;
                    let ordered = along >= last && along <= length_sq;
                    last = along;
                    ordered && cross * cross <= ERROR * ERROR * length_sq
                });
            if flat { break; }
            span /= 2;
        }
        start += span.max(1);
    }
    points
}

// Tessellate pressure outlines once in document coordinates. The non-zero
// winding rule matches the CPU exporter, also at hairpins and intersections.
pub(crate) struct Surface(VertexBuffers<Pos2, u32>);
impl Surface {
    pub(crate) fn new(path: &[(f32, f32)]) -> Option<Self> {
        if !(512..=20_000).contains(&path.len()) {
            return None;
        }
        let mut bounds = egui::Rect::NOTHING;
        let mut length = 0.;
        let mut prev = Pos2::from(*path.last()?);
        for &xy in path {
            let p = Pos2::from(xy);
            if !p.is_finite() {
                return None;
            }
            bounds.extend_with(p);
            length += p.distance(prev);
            prev = p;
        }
        // Skip adversarial crossing patterns before the sweep-line pass.
        if length > bounds.size().length() * 128. || !length.is_finite() {
            return None;
        }
        std::panic::catch_unwind(|| {
            use lyon_tessellation::{FillOptions, FillTessellator, FillVertex};
            let path = preview_contour(path);
            let mut builder = Path::builder();
            builder.begin(point(path[0].0, path[0].1));
            for &(x, y) in &path[1..] {
                builder.line_to(point(x, y));
            }
            builder.close();
            let mut out = VertexBuffers::new();
            let mut target = BuffersBuilder::new(&mut out, |v: FillVertex| {
                Pos2::new(v.position().x, v.position().y)
            });
            FillTessellator::new()
                .tessellate_path(&builder.build(), &FillOptions::non_zero(), &mut target)
                .ok()?;
            if out.indices.is_empty() || out.vertices.iter().any(|p| !p.is_finite()) {
                return None;
            }
            Some(Self(out))
        })
        .ok()
        .flatten()
    }
    pub(crate) fn bytes(&self) -> usize {
        self.0.vertices.capacity() * std::mem::size_of::<Pos2>()
            + self.0.indices.capacity() * std::mem::size_of::<u32>()
    }
    pub(crate) fn tinted(&self, screen: impl Fn(f32, f32) -> Pos2, color: Color32) -> egui::Mesh {
        egui::Mesh {
            indices: self.0.indices.clone(),
            vertices: self
                .0
                .vertices
                .iter()
                .map(|v| egui::epaint::Vertex {
                    pos: screen(v.x, v.y),
                    uv: egui::epaint::WHITE_UV,
                    color,
                })
                .collect(),
            ..Default::default()
        }
    }
}
pub(crate) fn draw(
    painter: &egui::Painter,
    s: &Stroke,
    scale: f32,
    map: &impl Fn(Pos2) -> Pos2,
    mode: Preview,
) -> bool {
    if mode == Preview::Quality || s.is_vector || s.points.len() < 8 || s.fill_color.is_some() {
        return false;
    }
    let budget = if mode == Preview::Fast { 640 } else { 1600 };
    if let Some(texture) = TextureBrush::for_stroke(s) {
        if s.points.len() <= 192
            || s.brush_texture_id
                .as_deref()
                .is_some_and(|v| !v.starts_with("sketch:"))
        {
            return false;
        }
        let mut color = s.color;
        color[3] = (color[3] as f32 * s.opacity.clamp(0., 1.)) as u8;
        // A fixed-size prefix is uploaded once. Only the final block changes
        // as the stroke grows. Adjacent blocks share their join point.
        if gpu::available() {
            let mut start = 0;
            while start + 1 < s.points.len() {
                let end = (start + 192).min(s.points.len() - 1);
                let chunk = Stroke {
                    points: s.points[start..=end].to_vec(),
                    brush_texture_id: s.brush_texture_id.clone(),
                    base_width: s.base_width,
                    brush_preset: s.brush_preset,
                    tip_shape: s.tip_shape,
                    is_vector: false,
                    ink_id: 0,
                    opacity: s.opacity,
                    fill_color: None,
                    color: s.color,
                };
                let screen = |x, y| map(egui::pos2(x, y));
                if !gpu::preview(texture, painter, &chunk, color, screen, end - start == 192) {
                    texture.preview(painter, &chunk, color, screen);
                }
                start = end;
            }
            return true;
        }
        if s.points.len() < budget / 2 {
            return false;
        }
        // On software rendering keep the mask and pressure at the nib.
        let mut proxy = s.clone();
        proxy.points = trace(&s.points, budget / 2).cloned().collect();
        texture.preview(painter, &proxy, color, |x, y| map(egui::pos2(x, y)));
        return true;
    }
    if s.brush_texture_id.is_some()
        || s.tip_shape != BrushTipShape::Round
        || !matches!(
            s.brush_preset,
            Brush::GPenInk | Brush::Fineliner | Brush::SmoothInk
        )
    {
        return false;
    }
    // Skip heavy outline triangulation when the pressure is changing. For
    // short constant lines egui's anti-aliased path is already inexpensive.
    if s.points.len() < 140
        && s.points
            .iter()
            .all(|p| (p.pressure - s.points[0].pressure).abs() < 0.02)
    {
        return false;
    }
    if let Some(mesh) = pen_mesh(s, scale, map, budget) {
        painter.add(egui::Shape::mesh(mesh));
        true
    } else {
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn ink(n: usize) -> Stroke {
        let mut s: Stroke = serde_json::from_str("{}").unwrap();
        s.points = (0..n)
            .map(|i| StrokePoint {
                x: i as f32 * 0.35,
                y: (i as f32 * 0.03).sin() * 32.,
                pressure: 0.52 + 0.45 * (i as f32 * 0.005).cos(),
            })
            .collect();
        s
    }
    #[test]
    fn live_pressure_preview_and_full_quality_draw_the_same_source() {
        let mut stroke = ink(8500);
        stroke.brush_preset = Brush::GPenInk;
        stroke.tip_shape = BrushTipShape::Round;
        stroke.is_vector = false;
        stroke.base_width = 9.;
        stroke.color = [24, 18, 50, 255];
        let ctx = egui::Context::default();
        let original = stroke.clone();
        for (mode, label) in [
            (Preview::Quality, "full"),
            (Preview::Auto, "auto"),
            (Preview::Fast, "fast"),
        ] {
            let start = std::time::Instant::now();
            for _ in 0..5 {
                let out = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(3200., 180.),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        let p = ctx.debug_painter();
                        let map = |q| q + egui::vec2(40., 65.);
                        let handled = draw(&p, &stroke, 1., &map, mode);
                        assert_eq!(handled, mode != Preview::Quality);
                        if !handled {
                            crate::draw_stroke_pro(&p, &stroke, None, 1., 1., 0., 0., &map);
                        }
                    },
                );
                let shapes = ctx.tessellate(out.shapes, out.pixels_per_point);
                assert!(!shapes.is_empty());
                assert!(shapes.iter().all(
                    |v| matches!(&v.primitive,egui::epaint::Primitive::Mesh(m) if m.is_valid())
                ));
            }
            eprintln!(
                "8500 pressure samples / {label}: {:?} per preview",
                start.elapsed() / 5
            );
            assert_eq!(stroke, original);
        }
    }
    #[test]
    fn compact_preview_keeps_corners_reversals_and_pressure_bumps() {
        let mut path: Vec<_> = (0..=500).map(|x| (x as f32, 0.)).collect();
        path[140].1 = 0.02;
        path.extend([(474., 0.), (900., 0.), (900., 500.)]);
        let tiny = preview_contour(&path);
        assert!(tiny.len() < 60);
        for p in [(0., 0.), (140., 0.02), (500., 0.), (474., 0.), (900., 0.), (900., 500.)] {
            assert!(tiny.contains(&p));
        }
    }

    #[test]
    fn long_pressure_surface_is_reusable_at_different_scales() {
        let mut points = vec![];
        for x in 0..500 {
            points.push((x as f32, 0.));
        }
        for x in (0..500).rev() {
            points.push((x as f32, 3.));
        }
        let v = Surface::new(&points).unwrap();
        for scale in [0.5, 1., 10.] {
            let mesh = v.tinted(|x, y| egui::pos2(x * scale, y * scale), Color32::RED);
            let area: f32 = mesh
                .indices
                .chunks_exact(3)
                .map(|t| {
                    let get = |i: u32| mesh.vertices[i as usize].pos;
                    let a = get(t[1]) - get(t[0]);
                    let b = get(t[2]) - get(t[0]);
                    (a.x * b.y - a.y * b.x).abs() * 0.5
                })
                .sum();
            assert!((area - 499. * 3. * scale * scale).abs() < 0.1);
        }
        points[1].1 = f32::NAN;
        assert!(Surface::new(&points).is_none());
    }
    #[test]
    fn sample_limit_retains_final_contact_and_does_not_mutate_ink() {
        let s = ink(20000);
        let before = s.clone();
        let points: Vec<_> = trace(&s.points, 640).collect();
        assert!(points.len() <= 640);
        assert_eq!(points[0], &s.points[0]);
        assert_eq!(points.last().copied(), s.points.last());
        let v = pen_mesh(&s, 1., &|p| p, 640).unwrap();
        assert!(v.is_valid() && v.vertices.len() < 20000);
        assert_eq!(before, s);
        let mut dot = ink(4);
        dot.points.fill(s.points[0].clone());
        assert!(pen_mesh(&dot, 1., &|p| p, 640).is_none());
    }
    #[test]
    fn nib_lag_is_bounded_in_screen_pixels() {
        for scale in [0.05, 0.5, 1., 4., 16.] {
            let raw = egui::pos2(50., 10.);
            assert!(follow(raw, Pos2::ZERO, scale, 0.18).distance(raw) * scale < 0.86);
        }
    }
    #[test]
    fn new_sketch_profiles_roundtrip_and_render_distinctly() {
        let mut set = std::collections::HashSet::new();
        for pencil in PENCILS {
            let mut s = ink(160);
            s.brush_texture_id = Some(pencil.key.into());
            s.brush_preset = Brush::GraphitePencil;
            let s: Stroke = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            let brush = TextureBrush::for_stroke(&s).unwrap();
            assert_eq!(brush, pencil.texture);
            let mut pix = tiny_skia::Pixmap::new(100, 100).unwrap();
            brush.export(
                &mut pix,
                &s,
                255,
                tiny_skia::Transform::from_translate(12., 50.),
            );
            assert!(pix.data().iter().any(|v| *v > 0));
            assert!(set.insert(pix.data().to_vec()));
        }
    }
}
