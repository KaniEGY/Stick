//! Hokusai-backed native MyPaint brush rendering for Stick.
//!
//! Existing vendor importers remain available as raster fallbacks. Native .myb
//! presets are rendered through Hokusai in both canvas preview and export.

use crate::project::Stroke;
use eframe::egui;
use hokusai::tile::TILE_SIZE;
use hokusai::tile_mem::MemSurface;
use hokusai::{Brush, BrushSetting, BrushState};
use std::collections::VecDeque;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::Path;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

pub(crate) const MAX_MYB_BYTES: u64 = 4 * 1024 * 1024;
const MAX_STROKE_POINTS: usize = 20_000;
const MAX_STROKE_PATH_LENGTH: f32 = 10_000.0;
const MAX_RENDER_SIDE: u32 = 8_192;
const MAX_RENDER_PIXELS: u64 = 16_777_216;
const MAX_PREVIEW_CACHE_ENTRIES: usize = 12;
// RGBA texture payload budget, not the renderer's entire process memory.
const MAX_PREVIEW_CACHE_BYTES: u64 = 64 * 1024 * 1024;

struct RenderedStroke {
    pixmap: Pixmap,
    origin_x: f32,
    origin_y: f32,
}

#[derive(Clone)]
struct PreviewCache {
    signature: u64,
    texture: egui::TextureHandle,
    bounds: [f32; 4],
    bytes: u64,
}

/// Parse a native MyPaint preset while retaining Hokusai's unknown-setting
/// passthrough. Resource limits are applied before the brush reaches a renderer.
pub fn load_brush(path: &Path) -> Result<Brush, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("Cannot inspect MyPaint brush: {e}"))?;
    if metadata.len() > MAX_MYB_BYTES {
        return Err("MyPaint brush exceeds the 4 MiB preset limit.".into());
    }
    let mut reader = fs::File::open(path)
        .map_err(|e| format!("Cannot open MyPaint brush: {e}"))?
        .take(MAX_MYB_BYTES + 1);
    let mut json = String::new();
    reader.read_to_string(&mut json)
        .map_err(|e| format!("Cannot read MyPaint brush: {e}"))?;
    if json.len() as u64 > MAX_MYB_BYTES {
        return Err("MyPaint brush exceeds the 4 MiB preset limit.".into());
    }
    parse_brush(&json)
}

fn parse_brush(json: &str) -> Result<Brush, String> {
    let mut brush = hokusai::myb::from_str(json)
        .map_err(|e| format!("Hokusai could not parse this MyPaint preset: {e}"))?;
    sanitize_brush(&mut brush)?;
    Ok(brush)
}

fn sanitize_brush(brush: &mut Brush) -> Result<(), String> {
    for setting in BrushSetting::ALL.iter().copied() {
        let value = brush.get_mut(setting);
        if !value.base_value.is_finite() {
            return Err(format!("MyPaint preset contains a non-finite {} value.", setting.cname()));
        }
        if value.inputs.len() > 32 {
            return Err(format!("MyPaint preset has too many input mappings for {}.", setting.cname()));
        }
        for mapping in &mut value.inputs {
            if mapping.points.len() > 128 {
                return Err(format!("MyPaint preset has too many curve points for {}.", setting.cname()));
            }
            for (x, y) in &mut mapping.points {
                if !x.is_finite() || !y.is_finite() {
                    return Err(format!("MyPaint preset has a non-finite curve for {}.", setting.cname()));
                }
                *x = x.clamp(-100.0, 100.0);
                *y = y.clamp(-100.0, 100.0);
            }
        }
    }

    // Clamp the settings that control work per pointer event and brush extent.
    // This keeps malformed .myb values from creating unbounded dab loops or
    // enormous off-canvas stamps while preserving ordinary presets.
    clamp_setting(brush, BrushSetting::Radius, -3.0, 7.0);
    clamp_setting(brush, BrushSetting::DabsPerActualRadius, 0.0, 8.0);
    clamp_setting(brush, BrushSetting::DabsPerBasicRadius, 0.0, 8.0);
    clamp_setting(brush, BrushSetting::DabsPerSecond, 0.0, 600.0);
    clamp_setting(brush, BrushSetting::RadiusByRandom, 0.0, 2.0);
    clamp_setting(brush, BrushSetting::OffsetByRandom, 0.0, 4.0);
    clamp_setting(brush, BrushSetting::OffsetBySpeed, 0.0, 4.0);
    clamp_setting(brush, BrushSetting::SlowTracking, 0.0, 10.0);
    clamp_setting(brush, BrushSetting::SlowTrackingPerDab, 0.0, 10.0);
    clamp_setting(brush, BrushSetting::TrackingNoise, 0.0, 4.0);
    clamp_setting(brush, BrushSetting::Hardness, 0.0, 1.0);
    clamp_setting(brush, BrushSetting::Opaque, 0.0, 1.5);
    clamp_setting(brush, BrushSetting::OpaqueMultiply, 0.0, 1.5);
    clamp_setting(brush, BrushSetting::Smudge, 0.0, 1.0);
    clamp_setting(brush, BrushSetting::EllipticalDabRatio, 0.0, 1.0);
    Ok(())
}

fn setting_can_activate(brush: &Brush, setting: BrushSetting) -> bool {
    let value = brush.get(setting);
    value.base_value > 0.01
        || value.inputs.iter().any(|mapping| mapping.points.iter().any(|(_, y)| *y > 0.01))
}

fn requires_destination_surface(brush: &Brush) -> bool {
    [
        BrushSetting::Smudge,
        BrushSetting::SmudgeTransparency,
        BrushSetting::Paint,
        BrushSetting::Eraser,
        BrushSetting::LockAlpha,
        BrushSetting::Colorize,
    ].into_iter().any(|setting| setting_can_activate(brush, setting))
}

fn clamp_setting(brush: &mut Brush, setting: BrushSetting, min: f32, max: f32) {
    let value = brush.get_mut(setting);
    value.base_value = value.base_value.clamp(min, max);
    for mapping in &mut value.inputs {
        for (_, y) in &mut mapping.points {
            *y = y.clamp(min, max);
        }
    }
}

fn render_stroke(preset: &Brush, stroke: &Stroke, rgb: [u8; 3]) -> Result<RenderedStroke, String> {
    if stroke.points.is_empty() {
        return Err("The brush stroke has no points.".into());
    }
    if stroke.points.len() > MAX_STROKE_POINTS {
        return Err("The brush stroke exceeds the 20,000 point render limit.".into());
    }
    if !stroke.base_width.is_finite() || !(0.25..=2_000.0).contains(&stroke.base_width) {
        return Err("The brush size is outside the supported render range.".into());
    }
    if stroke.points.iter().any(|p| {
        !p.x.is_finite() || !p.y.is_finite() || !p.pressure.is_finite()
            || p.x.abs() > 1_000_000.0 || p.y.abs() > 1_000_000.0
    }) {
        return Err("The brush stroke contains invalid coordinates or pressure.".into());
    }

    let path_length: f32 = stroke.points.windows(2)
        .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
        .sum();
    if !path_length.is_finite() || path_length > MAX_STROKE_PATH_LENGTH {
        return Err("The MyPaint stroke exceeds the 10,000-pixel path budget.".into());
    }

    let mut brush = preset.clone();
    sanitize_brush(&mut brush)?;
    if requires_destination_surface(&brush) {
        return Err("This MyPaint preset needs destination-aware blending; using the raster fallback.".into());
    }
    let hsv = hokusai::color::rgb_to_hsv(
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
    );
    brush.get_mut(BrushSetting::ColorH).base_value = hsv.h;
    brush.get_mut(BrushSetting::ColorS).base_value = hsv.s;
    brush.get_mut(BrushSetting::ColorV).base_value = hsv.v;
    // Keep pressure curves but align the preset's base radius with Stick's width.
    brush.get_mut(BrushSetting::Radius).base_value = (stroke.base_width * 0.5).ln();

    let (origin_x, origin_y, width, height) = render_bounds(&brush, stroke)?;
    let mut surface = MemSurface::new();
    let mut state = BrushState::default();
    let first = &stroke.points[0];
    let first_x = first.x - origin_x;
    let first_y = first.y - origin_y;
    brush.stroke_to(
        &mut state, &mut surface, first_x, first_y,
        first.pressure.clamp(0.0, 1.0), 0.0, 0.0, 0.016,
    );

    if stroke.points.len() == 1 {
        let nudge = (stroke.base_width * 0.08).clamp(0.25, 1.0);
        brush.stroke_to(
            &mut state, &mut surface, first_x + nudge, first_y,
            first.pressure.clamp(0.0, 1.0), 0.0, 0.0, 0.016,
        );
    } else {
        let mut previous = first;
        for point in stroke.points.iter().skip(1) {
            let distance = (point.x - previous.x).hypot(point.y - previous.y);
            // StrokePoint persists position and pressure, not hardware timestamps.
            // Estimate elapsed time from the sampled path length for speed dynamics.
            let dtime = (distance / 360.0).clamp(0.001, 0.05) as f64;
            brush.stroke_to(
                &mut state, &mut surface,
                point.x - origin_x, point.y - origin_y,
                point.pressure.clamp(0.0, 1.0), 0.0, 0.0, dtime,
            );
            previous = point;
        }
    }
    brush.finish_stroke(&mut state, &mut surface);
    let pixmap = flatten_surface(&surface, width, height)?;
    Ok(RenderedStroke { pixmap, origin_x, origin_y })
}

fn render_bounds(brush: &Brush, stroke: &Stroke) -> Result<(f32, f32, u32, u32), String> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in &stroke.points {
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    let scatter = (brush.get(BrushSetting::OffsetByRandom).base_value.abs()
        + brush.get(BrushSetting::OffsetBySpeed).base_value.abs()).clamp(0.0, 4.0);
    let margin = (stroke.base_width * (3.0 + scatter) + 16.0).clamp(16.0, 2_048.0);
    let left = (min_x - margin).floor();
    let top = (min_y - margin).floor();
    let right = (max_x + margin).ceil();
    let bottom = (max_y + margin).ceil();
    let width_f = right - left + 1.0;
    let height_f = bottom - top + 1.0;
    if !width_f.is_finite() || !height_f.is_finite()
        || width_f < 1.0 || height_f < 1.0
        || width_f > MAX_RENDER_SIDE as f32 || height_f > MAX_RENDER_SIDE as f32
    {
        return Err("The MyPaint stroke exceeds the safe canvas render bounds.".into());
    }
    let width = width_f as u32;
    let height = height_f as u32;
    if u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS {
        return Err("The MyPaint stroke exceeds the 16-megapixel render budget.".into());
    }
    Ok((left, top, width, height))
}

fn flatten_surface(surface: &MemSurface, width: u32, height: u32) -> Result<Pixmap, String> {
    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| "Could not allocate the MyPaint stroke surface.".to_string())?;
    let tiles_x = (width as usize + TILE_SIZE - 1) / TILE_SIZE;
    let tiles_y = (height as usize + TILE_SIZE - 1) / TILE_SIZE;
    let output = pixmap.data_mut();
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let Some(tile) = surface.tile(tx as i32, ty as i32) else { continue };
            for ly in 0..TILE_SIZE {
                let wy = ty * TILE_SIZE + ly;
                if wy >= height as usize { continue; }
                for lx in 0..TILE_SIZE {
                    let wx = tx * TILE_SIZE + lx;
                    if wx >= width as usize { continue; }
                    let sample = tile[ly][lx];
                    let alpha = hokusai::fix15::to_f32(sample[3]).clamp(0.0, 1.0);
                    if alpha <= 0.0 { continue; }
                    let r = hokusai::color::linear_to_srgb(
                        (hokusai::fix15::to_f32(sample[0]) / alpha).clamp(0.0, 1.0),
                    ).clamp(0.0, 1.0);
                    let g = hokusai::color::linear_to_srgb(
                        (hokusai::fix15::to_f32(sample[1]) / alpha).clamp(0.0, 1.0),
                    ).clamp(0.0, 1.0);
                    let b = hokusai::color::linear_to_srgb(
                        (hokusai::fix15::to_f32(sample[2]) / alpha).clamp(0.0, 1.0),
                    ).clamp(0.0, 1.0);
                    let a8 = (alpha * 255.0).round() as u8;
                    let premul = |channel: f32| {
                        let c8 = (channel * 255.0).round() as u16;
                        ((c8 * a8 as u16 + 127) / 255) as u8
                    };
                    let offset = (wy * width as usize + wx) * 4;
                    output[offset] = premul(r);
                    output[offset + 1] = premul(g);
                    output[offset + 2] = premul(b);
                    output[offset + 3] = a8;
                }
            }
        }
    }
    Ok(pixmap)
}

pub fn export(
    target: &mut Pixmap,
    stroke: &Stroke,
    alpha: u8,
    transform: Transform,
    brush: &Brush,
) -> bool {
    let Ok(rendered) = render_stroke(brush, stroke, [stroke.color[0], stroke.color[1], stroke.color[2]]) else {
        return false;
    };
    let position = Transform::from_translate(rendered.origin_x, rendered.origin_y).post_concat(transform);
    let paint = PixmapPaint {
        opacity: alpha as f32 / 255.0,
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    target.draw_pixmap(0, 0, rendered.pixmap.as_ref(), &paint, position, None);
    true
}

pub fn preview(
    painter: &egui::Painter,
    stroke: &Stroke,
    rgba: [u8; 4],
    to_screen: impl Fn(f32, f32) -> egui::Pos2,
    brush: &Brush,
    cache_id: &str,
) -> bool {
    let ctx = painter.ctx();
    let signature = stroke_signature(stroke, rgba);
    let key = egui::Id::new(("stick_hokusai_brush_preview", cache_id.to_owned()));
    let cached = ctx.data(|d| d.get_temp::<PreviewCache>(key));
    let cache = if let Some(cache) = cached.filter(|cache| cache.signature == signature) {
        cache
    } else {
        let Ok(rendered) = render_stroke(brush, stroke, [rgba[0], rgba[1], rgba[2]]) else {
            return false;
        };
        let image = pixmap_to_color_image(&rendered.pixmap);
        let texture = ctx.load_texture(
            format!("Hokusai brush stroke {cache_id}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        let cache = PreviewCache {
            signature,
            texture,
            bytes: u64::from(rendered.pixmap.width()) * u64::from(rendered.pixmap.height()) * 4,
            bounds: [
                rendered.origin_x,
                rendered.origin_y,
                rendered.origin_x + rendered.pixmap.width() as f32,
                rendered.origin_y + rendered.pixmap.height() as f32,
            ],
        };
        ctx.data_mut(|d| d.insert_temp(key, cache.clone()));
        cache
    };
    touch_preview_cache(ctx, cache_id, cache.bytes);

    let [x0, y0, x1, y1] = cache.bounds;
    let positions = [
        to_screen(x0, y0),
        to_screen(x1, y0),
        to_screen(x1, y1),
        to_screen(x0, y1),
    ];
    let mut mesh = egui::Mesh::with_texture(cache.texture.id());
    let color = egui::Color32::from_white_alpha(rgba[3]);
    for (pos, uv) in positions.into_iter().zip([
        egui::pos2(0.0, 0.0),
        egui::pos2(1.0, 0.0),
        egui::pos2(1.0, 1.0),
        egui::pos2(0.0, 1.0),
    ]) {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
    true
}

fn pixmap_to_color_image(pixmap: &Pixmap) -> egui::ColorImage {
    let pixels = pixmap.data().chunks_exact(4).map(|px| {
        let a = px[3];
        if a == 0 {
            egui::Color32::TRANSPARENT
        } else {
            let unpremultiply = |channel: u8| {
                ((channel as u16 * 255 + a as u16 / 2) / a as u16).min(255) as u8
            };
            egui::Color32::from_rgba_unmultiplied(
                unpremultiply(px[0]), unpremultiply(px[1]), unpremultiply(px[2]), a,
            )
        }
    }).collect();
    egui::ColorImage { size: [pixmap.width() as usize, pixmap.height() as usize], pixels }
}

fn stroke_signature(stroke: &Stroke, rgba: [u8; 4]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    rgba.hash(&mut hasher);
    stroke.base_width.to_bits().hash(&mut hasher);
    stroke.opacity.to_bits().hash(&mut hasher);
    stroke.points.len().hash(&mut hasher);
    for point in &stroke.points {
        point.x.to_bits().hash(&mut hasher);
        point.y.to_bits().hash(&mut hasher);
        point.pressure.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn update_cache_order(
    order: &mut VecDeque<(String, u64)>,
    cache_id: &str,
    bytes: u64,
) -> Vec<String> {
    order.retain(|(id, _)| id != cache_id);
    order.push_back((cache_id.to_owned(), bytes));
    let mut total = order.iter().fold(0u64, |n, (_, size)| n.saturating_add(*size));
    let mut evicted = Vec::new();
    while order.len() > 1
        && (order.len() > MAX_PREVIEW_CACHE_ENTRIES || total > MAX_PREVIEW_CACHE_BYTES)
    {
        if let Some((old, size)) = order.pop_front() {
            total = total.saturating_sub(size);
            evicted.push(old);
        }
    }
    evicted
}

fn touch_preview_cache(ctx: &egui::Context, cache_id: &str, bytes: u64) {
    let order_id = egui::Id::new("stick_hokusai_preview_lru_v2");
    ctx.data_mut(|data| {
        let mut order = data.get_temp::<VecDeque<(String, u64)>>(order_id).unwrap_or_default();
        for old in update_cache_order(&mut order, cache_id, bytes) {
            data.remove::<PreviewCache>(egui::Id::new(("stick_hokusai_brush_preview", old)));
        }
        data.insert_temp(order_id, order);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{BrushTipShape, KritaBrushPreset, StrokePoint};

    fn test_brush() -> Brush {
        let mut brush = Brush::new();
        brush.get_mut(BrushSetting::Radius).base_value = 2.0_f32.ln();
        brush.get_mut(BrushSetting::Hardness).base_value = 0.8;
        brush.get_mut(BrushSetting::DabsPerActualRadius).base_value = 4.0;
        brush.get_mut(BrushSetting::Opaque).base_value = 1.0;
        brush
    }

    fn test_stroke() -> Stroke {
        Stroke {
            points: vec![
                StrokePoint { pen:None,x: 20.0, y: 24.0, pressure: 0.35 },
                StrokePoint { pen:None,x: 42.0, y: 28.0, pressure: 1.0 },
                StrokePoint { pen:None,x: 72.0, y: 24.0, pressure: 0.65 },
            ],
            color: [30, 120, 230, 255],
            fill_color: None,
            base_width: 12.0,
            is_vector: false,
            brush_preset: KritaBrushPreset::GPenInk,
            opacity: 1.0,
            brush_texture_id: None,
            tip_shape: BrushTipShape::Round,
        }
    }

    #[test]
    fn renders_mypaint_brush_to_transparent_pixels() {
        let rendered = render_stroke(&test_brush(), &test_stroke(), [30, 120, 230]).unwrap();
        assert!(rendered.pixmap.data().chunks_exact(4).any(|px| px[3] > 0));
    }

    #[test]
    fn destination_dependent_presets_fall_back_until_layer_sampling_is_available() {
        let mut smudge = test_brush();
        smudge.get_mut(BrushSetting::Smudge).base_value = 0.5;
        assert!(render_stroke(&smudge, &test_stroke(), [0, 0, 0]).is_err());
        let mut eraser = test_brush();
        eraser.get_mut(BrushSetting::Eraser).base_value = 1.0;
        assert!(render_stroke(&eraser, &test_stroke(), [0, 0, 0]).is_err());
    }

    #[test]
    fn rejects_non_finite_mypaint_settings() {
        let mut brush = test_brush();
        brush.get_mut(BrushSetting::Radius).base_value = f32::NAN;
        assert!(sanitize_brush(&mut brush).is_err());
    }

    #[test]
    fn rejects_oversized_mypaint_render_bounds() {
        let mut stroke = test_stroke();
        stroke.points[1].x = 100_000.0;
        assert!(render_stroke(&test_brush(), &stroke, [0, 0, 0]).is_err());
    }

    #[test]
    fn preview_cache_evicts_by_bytes_and_refreshes_existing_entries() {
        let mut order = VecDeque::new();
        let mib = 1024 * 1024;
        assert!(update_cache_order(&mut order, "a", 32 * mib).is_empty());
        assert!(update_cache_order(&mut order, "b", 32 * mib).is_empty());
        assert_eq!(update_cache_order(&mut order, "a", 48 * mib), vec!["b".to_owned()]);
        assert_eq!(order.len(), 1);
        assert_eq!(order[0].1, 48 * mib);
        assert_eq!(update_cache_order(&mut order, "c", 64 * mib), vec!["a".to_owned()]);
    }

    #[test]
    fn preview_cache_still_limits_small_entries() {
        let mut order = VecDeque::new();
        for i in 0..MAX_PREVIEW_CACHE_ENTRIES {
            assert!(update_cache_order(&mut order, &i.to_string(), 4096).is_empty());
        }
        assert_eq!(update_cache_order(&mut order, "new", 4096), vec!["0".to_owned()]);
        assert_eq!(order.len(), MAX_PREVIEW_CACHE_ENTRIES);
    }

    #[test]
    fn parses_native_myb_json() {
        let json = r#"{"version":3,"settings":{"radius_logarithmic":{"base_value":1.5},"opaque":{"base_value":1.0}}}"#;
        assert!(parse_brush(json).is_ok());
    }
}
