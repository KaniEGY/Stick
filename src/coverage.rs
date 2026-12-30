//! One pen contact = one coat. Accumulate maximum coverage, not source-over
//! dabs. Reuse the unchanged prefix while drawing and upload only dirty tiles.
//! No polygon intersection sweep for dense, pressure-sensitive ink.
use crate::project::{KritaBrushPreset as Brush, Stroke};
use egui::{pos2, vec2, Color32, Pos2, Rect, TextureHandle, TextureOptions};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use tiny_skia::{Pixmap, PixmapPaint, Transform};
const SIDE: i32 = 128;
const N: usize = SIDE as usize;
const MAX_TILES: usize = 1024;
const CACHE_TILES: usize = 1280;

pub fn needed(s: &Stroke) -> bool {
    !s.is_vector
        && !s.points.is_empty()
        && !crate::raster_patch::is_patch(s)
        && (s.opacity < 0.99999
            || s.color[3] != 255
            || (s.points.len() >= 384
                && matches!(
                    s.brush_preset,
                    Brush::GPenInk
                        | Brush::SmoothInk
                        | Brush::TaperedPen
                        | Brush::Fineliner
                        | Brush::ChiselMarker
                )))
}

struct Tile {
    pixels: Vec<u8>,
    texture: Option<TextureHandle>,
    // Union of changed pixels since the last *visible* paint. Bounds are exclusive.
    dirty: Option<[usize; 4]>,
}
impl Default for Tile {
    fn default() -> Self {
        Self {
            pixels: vec![0; N * N],
            texture: None,
            dirty: Some([0, 0, N, N]),
        }
    }
}
#[derive(Default)]
pub(crate) struct Coat {
    tiles: BTreeMap<(i32, i32), Tile>,
    scale: f32,
    exhausted: bool,
    work: usize,
    // Restore only the tiles touched by an unfinished texture block.
    scratch: BTreeMap<(i32, i32), Vec<u8>>,
    recording: bool,
}

impl Coat {
    fn new(s: &Stroke, desired: f32) -> Self {
        let mut bounds = Rect::NOTHING;
        for p in &s.points {
            bounds.extend_with(pos2(p.x, p.y));
        }
        let span = bounds.expand(s.base_width * 3.).size().max(vec2(1., 1.));
        let mut scale = desired.clamp(0.125, 3.);
        while ((span.x * scale / SIDE as f32).ceil() + 2.)
            * ((span.y * scale / SIDE as f32).ceil() + 2.)
            > MAX_TILES as f32
            && scale > 0.0001
        {
            scale *= 0.5;
        }
        Self {
            scale,
            ..Default::default()
        }
    }
    fn complete(s: &Stroke, desired: f32) -> Self {
        let mut coat = Self::new(s, desired);
        // A wide tip may overdraw a small area many thousands of times.
        // Scale by expected work before touching it to keep the renderer responsive.
        let w = s.base_width.max(1.);
        let total: f32 = s
            .points
            .windows(2)
            .map(|p| (p[0].x - p[1].x).hypot(p[0].y - p[1].y))
            .sum();
        let textured = crate::texture_brush::TextureBrush::for_stroke(s).is_some()
            || crate::custom_brush::stroke_custom_id(s).is_some();
        let cost = if textured {
            total * w * 42. + w * w * 4.
        } else {
            total * w * 3. + s.points.len() as f32 * w * w
        };
        while cost * coat.scale * coat.scale > 36_000_000. && coat.scale > 0.001 {
            coat.scale *= 0.5;
        }
        for pass in 0..5 {
            coat.add(s, 0);
            if !coat.exhausted {
                break;
            }
            if pass == 4 || coat.scale < 0.001 {
                break;
            }
            coat = Self {
                scale: coat.scale * 0.5,
                ..Default::default()
            };
        }
        coat
    }
    fn cover(&mut self, rect: Rect, mut coverage: impl FnMut(Pos2) -> u8) {
        if self.exhausted || !rect.is_finite() {
            return;
        }
        let min = rect.min.floor().max(pos2(-1e6, -1e6));
        let max = rect.max.ceil().min(pos2(1e6, 1e6));
        let (x0, y0, x1, y1) = (min.x as i32, min.y as i32, max.x as i32, max.y as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.work = self
            .work
            .saturating_add(((x1 - x0) as usize).saturating_mul((y1 - y0) as usize));
        if self.work > 96_000_000 {
            self.exhausted = true;
            return;
        }
        for j in y0.div_euclid(SIDE)..=(y1 - 1).div_euclid(SIDE) {
            for i in x0.div_euclid(SIDE)..=(x1 - 1).div_euclid(SIDE) {
                if self.tiles.len() >= MAX_TILES && !self.tiles.contains_key(&(i, j)) {
                    self.exhausted = true;
                    return;
                }
                let t = self.tiles.entry((i, j)).or_default();
                if self.recording {
                    self.scratch
                        .entry((i, j))
                        .or_insert_with(|| t.pixels.clone());
                }
                let (left, top) = (i * SIDE, j * SIDE);
                let mut changed = false;
                for y in y0.max(top)..y1.min(top + SIDE) {
                    let start = ((y - top) * SIDE) as usize;
                    let row = &mut t.pixels[start..start + N];
                    for x in x0.max(left)..x1.min(left + SIDE) {
                        let v = &mut row[(x - left) as usize];
                        if *v == 255 {
                            continue;
                        }
                        let a = coverage(pos2(x as f32 + 0.5, y as f32 + 0.5));
                        if a > *v {
                            *v = a;
                            changed = true;
                        }
                    }
                }
                if changed {
                    let x0 = (x0.max(left) - left) as usize;
                    let y0 = (y0.max(top) - top) as usize;
                    let x1 = (x1.min(left + SIDE) - left) as usize;
                    let y1 = (y1.min(top + SIDE) - top) as usize;
                    let [l, t0, r, b] = t.dirty.unwrap_or([N, N, 0, 0]);
                    t.dirty = Some([l.min(x0), t0.min(y0), r.max(x1), b.max(y1)]);
                }
            }
        }
    }
    pub(crate) fn stamp(
        &mut self,
        center: [f32; 2],
        along: [f32; 2],
        across: [f32; 2],
        flow: f32,
        mask: &[u8],
        size: [usize; 2],
    ) {
        if self.exhausted {
            return;
        }
        let c = Pos2::from(center) * self.scale;
        let a = egui::Vec2::from(along) * self.scale;
        let b = egui::Vec2::from(across) * self.scale;
        let det = a.x * b.y - a.y * b.x;
        if det.abs() < 1e-6 {
            return;
        }
        let bounds = Rect::from_center_size(c, (a.abs() + b.abs()) * 2.);
        let [w, h] = size;
        self.cover(bounds, |p| {
            let d = p - c;
            let u = ((d.x * b.y - d.y * b.x) / det + 1.) * 0.5;
            let v = ((a.x * d.y - a.y * d.x) / det + 1.) * 0.5;
            if !(0.0..1.).contains(&u) || !(0.0..1.).contains(&v) {
                return 0;
            }
            let x = ((u * w as f32) as usize).min(w - 1);
            let y = ((v * h as f32) as usize).min(h - 1);
            (mask[y * w + x] as f32 * flow).round() as u8
        });
    }
    fn segment(&mut self, a: Pos2, b: Pos2, r0: f32, r1: f32) {
        let delta = b - a;
        let inv = delta.length_sq().max(0.00001).recip();
        let r = r0.max(r1) + 0.5;
        // Subdivide long diagonals so work is proportional to ink, not the
        // area of the bounding box. Never lose the last tablet sample.
        let steps = (delta.length() / (2. * r).max(12.)).ceil().clamp(1., 4096.) as usize;
        for i in 0..steps {
            let start = a + delta * (i as f32 / steps as f32);
            let end = a + delta * ((i + 1) as f32 / steps as f32);
            self.cover(Rect::from_two_pos(start, end).expand(r), |p| {
                let t = ((p - a).dot(delta) * inv).clamp(0., 1.);
                let radius = r0 + (r1 - r0) * t;
                ((radius + 0.5 - p.distance(a + delta * t)).clamp(0., 1.) * 255.).round() as u8
            });
            if self.exhausted {
                return;
            }
        }
    }
    fn add(&mut self, s: &Stroke, from: usize) {
        if from >= s.points.len() {
            return;
        }
        let preset = crate::texture_brush::TextureBrush::for_stroke(s);
        if crate::custom_brush::stroke_custom_id(s).is_some() || preset.is_some() {
            for (key, saved) in std::mem::take(&mut self.scratch) {
                if let Some(t) = self.tiles.get_mut(&key) {
                    t.pixels = saved;
                    t.dirty = Some([0, 0, N, N]);
                }
            }
            const BLOCK: usize = 96;
            let mut offset = from.saturating_sub(1) / BLOCK * BLOCK;
            loop {
                let end = (offset + BLOCK + 1).min(s.points.len());
                let chunk = Stroke {
                    points: s.points[offset..end].to_vec(),
                    color: s.color,
                    fill_color: None,
                    base_width: s.base_width,
                    is_vector: false,
                    brush_preset: s.brush_preset,
                    opacity: s.opacity,
                    brush_texture_id: s.brush_texture_id.clone(),
                    tip_shape: s.tip_shape,
                    ink_id: 0,
                };
                self.recording = end - offset <= BLOCK;
                if !crate::custom_brush::cover(self, &chunk) {
                    if let Some(brush) = preset {
                        brush.cover(self, &chunk);
                    } else {
                        self.recording = false;
                        break;
                    }
                }
                self.recording = false;
                if end == s.points.len() || self.exhausted {
                    return;
                }
                offset += BLOCK;
            }
        }
        let scale = self.scale;
        let width = scale * s.base_width * crate::brush_engine::raster_tip_cross_scale(s.tip_shape);
        let point = |i: usize| {
            let p = &s.points[i];
            let pressure = match s.brush_preset {
                Brush::ChiselMarker => 0.68,
                Brush::Fineliner => 1.,
                Brush::TaperedPen => {
                    let n = i.min(s.points.len() - i - 1);
                    p.pressure * (0.15 + 0.85 * (n as f32 / 8.).min(1.))
                }
                _ => p.pressure,
            };
            (
                pos2(p.x, p.y) * scale,
                (width * 0.5 * pressure.clamp(0.02, 2.)).max(0.25),
            )
        };
        if s.tip_shape != crate::project::BrushTipShape::Round {
            let tip = s.tip_shape;
            for i in [0, s.points.len() - 1] {
                let (at, radius) = point(i);
                let polygon = crate::brush_engine::dab_polygon(
                    tip,
                    crate::brush_engine::BrushDab {
                        x: at.x,
                        y: at.y,
                        radius: radius / crate::brush_engine::raster_tip_cross_scale(tip),
                    },
                );
                let path = polygon.into_iter().map(Pos2::from).collect::<Vec<_>>();
                self.cover(Rect::from_points(&path).expand(1.), |p| {
                    let d = path
                        .iter()
                        .zip(path.iter().cycle().skip(1))
                        .map(|(a, b)| {
                            let v = *b - *a;
                            (v.x * (p.y - a.y) - v.y * (p.x - a.x)) / v.length().max(0.001)
                        })
                        .fold(f32::INFINITY, f32::min);
                    ((d + 0.5).clamp(0., 1.) * 255.).round() as u8
                });
                if s.points.len() == 1 {
                    return;
                }
            }
        }
        let mut last = point(from.saturating_sub(1));
        for i in from..s.points.len() {
            let next = point(i);
            self.segment(last.0, next.0, last.1, next.1);
            if self.exhausted {
                break;
            }
            last = next;
        }
    }
    fn show(&mut self, p: &egui::Painter, map: &impl Fn(Pos2) -> Pos2, color: Color32) {
        for (&(x, y), tile) in &mut self.tiles {
            let at = pos2((x * SIDE) as f32, (y * SIDE) as f32) / self.scale;
            let side = SIDE as f32 / self.scale;
            let corners = Rect::from_min_size(at, vec2(side, side));
            let coords = [
                corners.left_top(),
                corners.right_top(),
                corners.right_bottom(),
                corners.left_bottom(),
            ]
            .map(map);
            if !Rect::from_points(&coords).intersects(p.clip_rect()) {
                continue;
            }
            if let Some([x0, y0, x1, y1]) = tile.dirty.take() {
                let size = [x1 - x0, y1 - y0];
                let mut pixels = Vec::with_capacity(size[0] * size[1]);
                for row in tile.pixels[y0 * N..y1 * N].as_chunks::<N>().0 {
                    pixels.extend(row[x0..x1].iter().map(|&a| Color32::from_white_alpha(a)));
                }
                let image = egui::ColorImage { size, pixels };
                if let Some(t) = tile.texture.as_mut() {
                    t.set_partial([x0, y0], image, TextureOptions::LINEAR);
                } else {
                    debug_assert_eq!(size, [N, N]);
                    tile.texture = Some(p.ctx().load_texture(
                        "Ink coverage", image, TextureOptions::LINEAR,
                    ));
                }
            }
            let mut mesh = egui::Mesh::with_texture(tile.texture.as_ref().unwrap().id());
            for (pos, uv) in
                coords
                    .into_iter()
                    .zip([pos2(0., 0.), pos2(1., 0.), pos2(1., 1.), pos2(0., 1.)])
            {
                mesh.vertices.push(egui::epaint::Vertex { pos, uv, color });
            }
            mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
            p.add(egui::Shape::mesh(mesh));
        }
    }
}
struct Entry {
    source: Stroke,
    coat: Coat,
    zoom: f32,
    live: bool,
    painted: u64,
}
#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    tiles: usize,
    points: usize,
}

impl Cache {
    fn take(&mut self, index: usize) -> Entry {
        let entry = self.entries.remove(index).unwrap();
        self.tiles -= entry.coat.tiles.len();
        self.points -= entry.source.points.len();
        entry
    }

    fn remember(&mut self, entry: Entry, frame: u64, ctx: &egui::Context) {
        // The previous fixed 160-entry LRU re-rasterized the entire scene
        // every pass at 161 strokes. Charge actual pixel and point budgets.
        self.tiles += entry.coat.tiles.len();
        self.points += entry.source.points.len();
        self.entries.push_front(entry);
        while self.entries.len() > CACHE_TILES || self.tiles > CACHE_TILES || self.points > 2_000_000 {
            // In a sequential scan keep the hot set rather than evicting
            // every entry immediately before it is about to be reused.
            let last = self.entries.len() - 1;
            let keep_previous = self.entries[last].painted.saturating_add(1) == frame
                && !self.entries[0].live;
            let old = self.take(if keep_previous {0} else {last});
            if old.painted == frame {
                for tile in old.coat.tiles.values() {
                    if let Some(texture) = &tile.texture {
                        crate::menu_motion::pin(ctx, texture);
                    }
                }
            }
        }
    }
}
type Shared = Arc<Mutex<Cache>>;

fn appendable(old: &Stroke, new: &Stroke) -> bool {
    old.points.len() < new.points.len()
        && new.points.starts_with(&old.points)
        && old.base_width == new.base_width
        && old.tip_shape == new.tip_shape
        && old.brush_preset == new.brush_preset
        && old.brush_texture_id == new.brush_texture_id
        && new.brush_preset != Brush::TaperedPen
        && new.tip_shape == crate::project::BrushTipShape::Round
}

pub fn preview(
    p: &egui::Painter,
    s: &Stroke,
    scale: f32,
    map: &impl Fn(Pos2) -> Pos2,
    rgba: [u8; 4],
    live: bool,
) -> bool {
    if !needed(s) {
        return false;
    }
    let cache = p.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<Shared>("stick-one-coat".into())
            .clone()
    });
    let Ok(mut cache) = cache.lock() else {
        return false;
    };
    let zoom = if scale > 1.5 {
        2.
    } else if scale < 0.6 {
        0.5
    } else {
        1.
    };
    let frame = p.ctx().cumulative_pass_nr();
    let entries = &cache.entries;
    let hit = entries
        .iter()
        .rposition(|e| e.zoom == zoom && crate::brushes::same_geometry(&e.source, s));
    let mut entry = if let Some(i) = hit {
        cache.take(i)
    // Committed strokes paint first. On a populated page the active coat
    // is behind those entries by the time we reach the nib this pass.
    } else if let Some(i) = live.then(|| entries.iter().position(|e| {
        e.live && e.painted != frame && e.zoom == zoom && appendable(&e.source, s)
    })).flatten() {
        let mut e = cache.take(i);
        let len = e.source.points.len();
        e.coat.work = 0;
        e.coat.add(s, len);
        e.source.points.extend_from_slice(&s.points[len..]);
        e
    } else {
        let coat = Coat::complete(s, zoom);
        Entry {
            source: s.clone(),
            coat,
            zoom,
            live,
            painted: frame,
        }
    };
    if entry.coat.exhausted {
        entry.coat = Coat::complete(s, zoom);
    }
    if entry.coat.exhausted {
        return false;
    }
    let [r, g, b, a] = rgba;
    entry
        .coat
        .show(p, map, Color32::from_rgba_unmultiplied(r, g, b, a));
    entry.live = live;
    entry.painted = frame;
    cache.remember(entry, frame, p.ctx());
    true
}

pub fn export(target: &mut Pixmap, s: &Stroke, ts: Transform, alpha: u8) -> bool {
    if !needed(s) {
        return false;
    }
    let coat = Coat::complete(s, ts.sx.hypot(ts.ky).max(ts.sy.hypot(ts.kx)));
    if coat.exhausted {
        return false;
    }
    let Some(mut image) = Pixmap::new(N as u32, N as u32) else {
        return false;
    };
    for ((x, y), tile) in coat.tiles {
        for (out, a) in image
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(tile.pixels)
        {
            let opacity = (u16::from(a) * u16::from(alpha) + 127) / 255;
            for k in 0..3 {
                out[k] = ((u16::from(s.color[k]) * opacity + 127) / 255) as u8;
            }
            out[3] = opacity as u8;
        }
        let pos = Transform::from_translate((x * SIDE) as f32, (y * SIDE) as f32)
            .post_scale(1. / coat.scale, 1. / coat.scale)
            .post_concat(ts);
        target.draw_pixmap(0, 0, image.as_ref(), &PixmapPaint::default(), pos, None);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::StrokePoint;
    fn pen() -> Stroke {
        let mut s = crate::build_geometric_stroke(
            crate::GeometricShapeKind::StraightLine,
            pos2(10., 12.),
            pos2(96., 12.),
            [20, 30, 50, 255],
            8.,
        );
        s.is_vector = false;
        s.opacity = 0.35;
        s.brush_preset = Brush::GPenInk;
        s
    }
    #[test]
    fn dense_ink_keeps_every_drawn_tile_alive_until_submission() {
        let ctx = egui::Context::default();
        crate::menu_motion::install(&ctx);
        let out = ctx.run(Default::default(), |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            for i in 0..180 {
                let mut s = pen();
                s.points[0].x += i as f32 * 0.125;
                assert!(preview(&p, &s, 1., &|at| at, [20, 30, 50, 88], false));
            }
        });
        assert!(out.shapes.len() >= 180);
        let drawn: std::collections::HashSet<_> = out.shapes.iter()
            .map(|item| item.shape.texture_id()).collect();
        assert!(drawn.len() >= 180);
        assert!(out.textures_delta.free.iter().all(|id| !drawn.contains(id)));
        let after = ctx.run(Default::default(), |_| {});
        assert!(after.textures_delta.free.iter().all(|id| !drawn.contains(id)));
        let again = ctx.run(Default::default(), |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            for i in 0..180 {
                let mut s = pen();
                s.points[0].x += i as f32 * 0.125;
                assert!(preview(&p, &s, 1., &|at| at, [20, 30, 50, 88], false));
            }
        });
        assert!(again.textures_delta.set.is_empty());
        // Force real eviction in a single pass as well.
        let crowded = ctx.run(Default::default(), |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            for i in 0..=CACHE_TILES {
                let mut s = pen();
                s.points[0].x += i as f32 * 0.01;
                assert!(preview(&p, &s, 1., &|at| at, [20, 30, 50, 88], false));
            }
        });
        let ids: std::collections::HashSet<_> = crowded.shapes.iter()
            .map(|item| item.shape.texture_id()).collect();
        assert!(crowded.textures_delta.free.iter().all(|id| !ids.contains(id)));
        let after = ctx.run(Default::default(), |_| {});
        assert!(after.textures_delta.free.iter().any(|id| ids.contains(id)));
    }

    #[test]
    fn dense_page_reuses_live_ink_even_behind_many_finished_strokes() {
        let ctx=egui::Context::default();
        crate::menu_motion::install(&ctx);
        let mut live=pen();
        live.points=(0..4000).map(|i| {
            let angle=i as f32 * 0.014;
            StrokePoint{x:460.+420.*angle.cos(),y:460.+420.*angle.sin(),pressure:0.8}
        }).collect();
        let paint = |s:&Stroke| ctx.run(Default::default(), |ctx|{
            let p=ctx.layer_painter(egui::LayerId::background());
            for i in 0..24 {
                let mut old=pen();
                old.points[0].x+=i as f32;
                preview(&p,&old,1.,&|at|at,[20,30,50,88],false);
            }
            assert!(preview(&p,s,1.,&|at|at,[20,30,50,88],true));
        });
        let _=paint(&live);
        let last=live.points.last().unwrap();
        live.points.push(StrokePoint{x:last.x+2.,y:last.y+3.,pressure:1.0});
        let out=paint(&live);
        let pixels:usize=out.textures_delta.set.iter().map(|(_,v)|v.image.width()*v.image.height()).sum();
        println!("One extra nib update uploaded {pixels} pixels");
        assert!(pixels<1024,"reuploaded {pixels} pixels for a small nib movement");
    }

    #[test]
    fn only_a_new_stroke_darkens_a_crossing() {
        for brush in [
            Brush::GPenInk,
            Brush::ChiselMarker,
            Brush::SoftAirbrush,
            Brush::Watercolor,
            Brush::GraphitePencil,
        ] {
            let mut s = pen();
            s.brush_preset = brush;
            for i in 0..40 {
                s.points.push(StrokePoint {
                    x: if i % 2 == 0 { 10. } else { 96. },
                    y: 12.,
                    pressure: 1.,
                });
            }
            let mut p = Pixmap::new(112, 32).unwrap();
            crate::exporter::draw_skia_stroke(&mut p, &s, Transform::identity());
            let first = p.pixels().iter().map(|x| x.alpha()).max().unwrap();
            assert!(first > 0 && first <= 89, "{brush:?} {first}");
            crate::exporter::draw_skia_stroke(&mut p, &s, Transform::identity());
            assert!(p.pixels().iter().any(|x| x.alpha() > first));
        }
    }
    #[test]
    fn growing_texture_matches_completed_coat() {
        let mut s = pen();
        s.brush_preset = Brush::GraphitePencil;
        let mut coat = Coat::new(&s, 1.);
        s.points.clear();
        for end in [1, 71, 97, 123, 199, 202, 384, 425] {
            let from = s.points.len();
            s.points.extend((from..end).map(|i| StrokePoint {
                x: i as f32,
                y: 45. + (i as f32 / 40.).sin() * 25.,
                pressure: 0.65,
            }));
            coat.add(&s, from);
        }
        let whole = Coat::complete(&s, 1.);
        for (id, t) in whole.tiles {
            assert_eq!(t.pixels, coat.tiles[&id].pixels);
        }
    }
    #[test]
    fn spinning_tablet_retains_pressure_and_reuses_tiles() {
        let mut s = pen();
        s.opacity = 1.;
        s.points = (0..50_000)
            .map(|i| {
                let a = i as f32 * 0.007;
                StrokePoint {
                    x: 600. + 500. * a.cos(),
                    y: 600. + 500. * a.sin(),
                    pressure: 0.55 + 0.42 * (a * 2.).sin(),
                }
            })
            .collect();
        assert!(needed(&s));
        let mut coat = Coat::new(&s, 1.);
        coat.add(&s, 0);
        assert!(!coat.exhausted);
        assert!(coat.tiles.len() < 100);
        let mut next = s.clone();
        next.points.push(StrokePoint {
            x: 550.,
            y: 200.,
            pressure: 0.67,
        });
        assert!(appendable(&s, &next));
        coat.work = 0;
        coat.add(&next, s.points.len());
        assert!(coat.work < 120_000);
        let mut whole = Coat::new(&next, 1.);
        whole.add(&next, 0);
        for (k, tile) in whole.tiles {
            assert_eq!(tile.pixels, coat.tiles[&k].pixels);
        }
    }
}
