use crate::project::{AniProject, BrushTipShape};
use image::{ImageFormat, RgbaImage};
use rayon::prelude::*;
use std::fs;
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::process::Stdio;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum VideoExportFormat {
    Mp4,
    Mov,
    Avi,
    Mkv,
    Webm,
    GifInstant,
}

impl VideoExportFormat {
    pub fn ext(&self) -> &'static str {
        match self {
            VideoExportFormat::Mp4 => "mp4",
            VideoExportFormat::Mov => "mov",
            VideoExportFormat::Avi => "avi",
            VideoExportFormat::Mkv => "mkv",
            VideoExportFormat::Webm => "webm",
            VideoExportFormat::GifInstant => "gif",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            VideoExportFormat::Mp4 => "MP4 (H.264 - الأكثر انتشاراً)",
            VideoExportFormat::Mov => "MOV (QuickTime)",
            VideoExportFormat::Avi => "AVI (Windows Video)",
            VideoExportFormat::Mkv => "MKV (Matroska)",
            VideoExportFormat::Webm => "WebM (VP9 - شفافية/ويب)",
            VideoExportFormat::GifInstant => "GIF متحرك (فوري - بدون الحاجة لـ FFmpeg!)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ImageExportFormat {
    PngTransparent,
    PngSolid,
    Jpg,
    Webp,
    Bmp,
    Tiff,
}

impl ImageExportFormat {
    pub fn ext(&self) -> &'static str {
        match self {
            ImageExportFormat::PngTransparent | ImageExportFormat::PngSolid => "png",
            ImageExportFormat::Jpg => "jpg",
            ImageExportFormat::Webp => "webp",
            ImageExportFormat::Bmp => "bmp",
            ImageExportFormat::Tiff => "tiff",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ImageExportFormat::PngTransparent => "PNG (خلفية شفافة - Transparent)",
            ImageExportFormat::PngSolid => "PNG (بخلفية المسرح - High Quality)",
            ImageExportFormat::Jpg => "JPG / JPEG (صورة مضغوطة)",
            ImageExportFormat::Webp => "WebP (صيغة الويب الحديثة)",
            ImageExportFormat::Bmp => "BMP (Bitmap غير مضغوط)",
            ImageExportFormat::Tiff => "TIFF (جودة طباعة عالية)",
        }
    }

    pub fn is_transparent(&self) -> bool {
        matches!(self, ImageExportFormat::PngTransparent | ImageExportFormat::Webp)
    }
}

pub fn find_ffmpeg_executable() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let local_ffmpeg = exe.with_file_name("ffmpeg.exe");
        if local_ffmpeg.exists() {
            return Some(local_ffmpeg);
        }
    }
    if crate::hidden_command("ffmpeg").arg("-version").output().is_ok() {
        return Some(PathBuf::from("ffmpeg"));
    }
    let common_paths = [
        r"C:\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files (x86)\ffmpeg\bin\ffmpeg.exe",
    ];
    for p in common_paths {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    None
}

pub fn ensure_ffmpeg_installed(target_dir: &Path) -> Result<PathBuf, String> {
    ensure_encoder(target_dir,&ExportProgress::default())
}
fn ensure_encoder(target_dir:&Path, progress:&ExportProgress)->Result<PathBuf,String>{
    progress.checkpoint(0)?;
    if let Some(existing) = find_ffmpeg_executable() {
        return Ok(existing);
    }
    let target_exe = target_dir.join("ffmpeg.exe");
    if target_exe.exists() {
        return Ok(target_exe);
    }

    let url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
    let resp = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(6)).timeout_read(std::time::Duration::from_secs(5)).build().get(url)
        .set("User-Agent", "Stick-Studio")
        .call()
        .map_err(|e| format!("فشل الاتصال لتحميل FFmpeg: {}", e))?;

    let mut zip_bytes = Vec::new();
    let mut input=resp.into_reader();
    let mut chunk=[0;65536];
    loop {
        progress.checkpoint(0)?;
        let n=input.read(&mut chunk).map_err(|e|e.to_string())?;
        if n==0{break;}
        zip_bytes.extend_from_slice(&chunk[..n]);
        if zip_bytes.len()>300*1024*1024{return Err("Encoder download too large".into());}
    }

    let cursor = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("فشل فك ضغط FFmpeg: {}", e))?;

    fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        if let Ok(mut file) = archive.by_index(i) {
            if file.name().ends_with("bin/ffmpeg.exe") || file.name().ends_with("bin\\ffmpeg.exe") {
                staged_output(&target_exe,"exe",progress,|path|{
                    let mut out=fs::File::create(path).map_err(|e|e.to_string())?;
                    loop{
                        progress.checkpoint(0)?;
                        let n=file.read(&mut chunk).map_err(|e|e.to_string())?;
                        if n==0{break;}
                        out.write_all(&chunk[..n]).map_err(|e|e.to_string())?;
                    }
                    progress.checkpoint(0)
                })?;
                return Ok(target_exe);
            }
        }
    }

    Err("لم يتم العثور على ffmpeg.exe داخل الحزمة المحملة.".to_string())
}

pub fn render_frame_pixmap(project: &AniProject, frame_idx: usize, transparent_bg: bool, bg_rgba: [u8; 4]) -> Pixmap {
    render_filtered_frame(project, frame_idx, transparent_bg, bg_rgba, |_, _| true)
}

/// Render a reference directly from the borrowed project. Changing the source
/// for the bucket must not clone all animation frames or mutate visibility.
pub(crate) fn render_filtered_frame(
    project: &AniProject, frame_idx: usize, transparent_bg: bool, bg_rgba: [u8; 4],
    include: impl Fn(usize, &crate::project::Layer) -> bool,
) -> Pixmap {
    render_abortable(project,frame_idx,transparent_bg,bg_rgba,include,None)
}
fn render_abortable(project:&AniProject,frame_idx:usize,transparent_bg:bool,bg_rgba:[u8;4],
    include:impl Fn(usize,&crate::project::Layer)->bool,progress:Option<&ExportProgress>)->Pixmap{
    let w = project.width.max(1);
    let h = project.height.max(1);
    let mut pixmap = Pixmap::new(w, h).unwrap();

    if !transparent_bg {
        pixmap.fill(Color::from_rgba8(bg_rgba[0], bg_rgba[1], bg_rgba[2], 255));
    }

    // Composite every layer only once with its opacity. This ensures that
    // overlapping strokes in a layer are not individually dimmed again.
    for (index, layer) in project.layers.iter().enumerate().rev() {
        if progress.is_some_and(ExportProgress::cancelled){break;}
        if !layer.visible || layer.is_guide || frame_idx > layer.end_frame() || !include(index, layer) {
            continue;
        }
        let layer_alpha = if layer.opacity.is_finite() {
            layer.opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if layer_alpha <= 0.0 {
            continue;
        }

        let fd = project.layer_frame_view(layer, frame_idx);
        if layer.background.is_none() && fd.media_items.is_empty() && fd.strokes.is_empty()
            && fd.text_items.is_empty() && fd.symbol_instances.is_empty() {
            continue;
        }
        // Fully opaque layers can be drawn directly onto the destination.
        // Only partially transparent layers need a separate full-canvas buffer.
        let mut layer_buffer = (layer_alpha < 1.0)
            .then(|| Pixmap::new(w, h).expect("Canvas dimensions already checked"));
        let layer_pixmap = layer_buffer.as_mut().unwrap_or(&mut pixmap);

        render_layer_contents(project, layer, &fd, frame_idx, layer_pixmap,progress);

        if let Some(layer_pixmap) = layer_buffer {
            pixmap.draw_pixmap(
                0,
                0,
                layer_pixmap.as_ref(),
                &tiny_skia::PixmapPaint {
                    opacity: layer_alpha,
                    ..tiny_skia::PixmapPaint::default()
                },
                Transform::identity(),
                None,
            );
        }
    }
    pixmap
}

// Shared layer rasterization for export and the editor's group-opacity preview.
// Zoom and rotation belong in the transform. Never allocate a bitmap
// the size of an unbounded off-screen object just to draw its visible crop.
fn media_raster_size(width:f32,height:f32)->(u32,u32) {
    let (w,h)=(width.max(1.) as u32,height.max(1.) as u32);
    let scale=(f64::from(crate::canvas_sizes::MAX_DIMENSION) / f64::from(w.max(h))).min(1.)
        .min((crate::canvas_sizes::MAX_PIXELS as f64 / (f64::from(w)*f64::from(h))).sqrt());
    (((f64::from(w)*scale) as u32).max(1), ((f64::from(h)*scale) as u32).max(1))
}

fn render_layer_contents(
    project: &AniProject,
    layer: &crate::project::Layer,
    fd: &crate::project::FrameData,
    frame_idx: usize,
    layer_pixmap: &mut Pixmap,
    progress:Option<&ExportProgress>,
) {
    if let Some(c) = layer.background {
        if let Some(rect) = tiny_skia::Rect::from_xywh(0.0, 0.0,
            layer_pixmap.width() as f32, layer_pixmap.height() as f32) {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8(c[0], c[1], c[2], c[3]);
            layer_pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }
    for m in &fd.media_items {
        if progress.is_some_and(ExportProgress::cancelled){return;}
        if let Some(img) = crate::media_preview::read_media(Path::new(&m.path)) {
            let (rw,rh)=media_raster_size(m.width,m.height);
            let mut resized = if (rw,rh)==(img.width(),img.height()) {img.into_rgba8()}
                else {img.resize_exact(rw,rh,image::imageops::FilterType::Triangle).into_rgba8()};
            if layer.effect != crate::project::LayerEffectPreset::None {
                for pixel in resized.pixels_mut() {
                    pixel.0=layer.effect.apply_rgba(pixel.0);
                }
            }
            if let Some(mut sub_pix) = Pixmap::new(resized.width(), resized.height()) {
                copy_straight_rgba_to_pixmap(&resized, &mut sub_pix);
                let w = resized.width() as f32;
                let h = resized.height() as f32;
                let x_scale = if m.flip_h { -1.0 } else { 1.0 };
                let y_scale = if m.flip_v { -1.0 } else { 1.0 };
                let transform = Transform::from_translate(-w * 0.5, -h * 0.5)
                    .post_scale(x_scale * m.width.max(1.) / w, y_scale * m.height.max(1.) / h)
                    .post_rotate(m.rotation_deg)
                    .post_translate(m.x + m.width * 0.5, m.y + m.height * 0.5);
                layer_pixmap.draw_pixmap(
                    0,
                    0,
                    sub_pix.as_ref(),
                    &tiny_skia::PixmapPaint {
                        quality:tiny_skia::FilterQuality::Bilinear, ..Default::default()
                    },
                    transform,
                    None,
                );
            }
        } else if let Some(job)=progress {
            let name=Path::new(&m.path).file_name().and_then(|s|s.to_str()).unwrap_or("—");
            let _=job.media_error.set(format!(
                "Cannot read media at frame {frame_idx} ({name}). Original file unchanged.\nتعذر فتح صورة أو فريم فيديو عند الفريم {frame_idx}. الملف السابق محفوظ."));
            return;
        }
    }

    for s in &fd.strokes {
        if progress.is_some_and(ExportProgress::cancelled){return;}
            let animated=crate::wiggle::at(s,crate::wiggle::frame_time(frame_idx,project.fps));
            let s=animated.as_ref().unwrap_or(s);
        if layer.effect == crate::project::LayerEffectPreset::None {
            draw_skia_stroke(layer_pixmap, s, Transform::identity());
        } else {
            let mut effected = s.clone();
            effected.color = layer.effect.apply_rgba(effected.color);
            effected.fill_color = effected.fill_color.map(|c| layer.effect.apply_rgba(c));
            draw_skia_stroke(layer_pixmap, &effected, Transform::identity());
        }
    }

    // Text must be present in every export, not only in the editor preview.
    for item in &fd.text_items {
        if progress.is_some_and(ExportProgress::cancelled){return;}
        if layer.effect == crate::project::LayerEffectPreset::None {
            draw_export_text(layer_pixmap, item, progress);
        } else {
            let mut effected = item.clone();
            effected.color = layer.effect.apply_rgba(effected.color);
            draw_export_text(layer_pixmap, &effected, progress);
        }
    }

    for inst in &fd.symbol_instances {
        if progress.is_some_and(ExportProgress::cancelled){return;}
        if let Some(sym) = project.library_symbols.get(&inst.symbol_name) {
            let sym_strokes = project.evaluate_symbol_strokes(sym, frame_idx);
            let ts = Transform::from_translate(-inst.anchor_offset_x, -inst.anchor_offset_y)
                .post_scale(inst.scale, inst.scale)
                .post_rotate(inst.rotation_deg)
                .post_translate(inst.x + inst.anchor_offset_x, inst.y + inst.anchor_offset_y);
            for s in sym_strokes {
        if progress.is_some_and(ExportProgress::cancelled){return;}
            let animated=crate::wiggle::at(s,crate::wiggle::frame_time(frame_idx,project.fps));
            let s=animated.as_ref().unwrap_or(s);
                if layer.effect == crate::project::LayerEffectPreset::None {
                    draw_skia_stroke(layer_pixmap, s, ts);
                } else {
                    let mut effected = s.clone();
                    effected.color = layer.effect.apply_rgba(effected.color);
                    effected.fill_color = effected.fill_color.map(|c| layer.effect.apply_rgba(c));
                    draw_skia_stroke(layer_pixmap, &effected, ts);
                }
            }
        }
    }

}

#[cfg(test)]
pub(crate) fn render_layer_rgba(
    project: &AniProject,
    layer: &crate::project::Layer,
    fd: &crate::project::FrameData,
    frame_idx: usize,
) -> Option<RgbaImage> {
    render_layer_pixmap(project, layer, fd, frame_idx).map(|map| pixmap_to_rgba_image(&map))
}

pub(crate) fn render_layer_pixmap(
    project: &AniProject,
    layer: &crate::project::Layer,
    fd: &crate::project::FrameData,
    frame_idx: usize,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(project.width.max(1), project.height.max(1))?;
    render_layer_contents(project, layer, fd, frame_idx, &mut pixmap, None);
    Some(pixmap)
}

/// Load one local system font that can draw both Arabic presentation forms
/// and Latin letters. The font file is not bundled or redistributed.
fn export_text_font() -> Option<&'static fontdue::Font> {
    static FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();
    FONT.get_or_init(|| {
        for path in [
            r"C:\Windows\Fonts\tahoma.ttf",
            r"C:\Windows\Fonts\arial.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
                    return Some(font);
                }
            }
        }
        None
    }).as_ref()
}

fn draw_export_text_unrotated(pixmap: &mut Pixmap, item: &crate::project::TextItem, progress: Option<&ExportProgress>) {
    let Some(font) = export_text_font() else { return; };
    if item.content.trim().is_empty() || !item.font_size.is_finite() { return; }
    use fontdue::layout::{CoordinateSystem, Layout, LayoutSettings, TextStyle};
    let shaped = crate::fix_ar(&item.content);
    let mut layout = Layout::new(CoordinateSystem::PositiveYDown);
    layout.reset(&LayoutSettings {
        x: item.x, y: item.y,
        ..LayoutSettings::default()
    });
    layout.append(&[font], &TextStyle::new(&shaped, item.font_size.clamp(4.0, 512.0), 0));
    let (width, height) = (pixmap.width() as i32, pixmap.height() as i32);
    let bytes = pixmap.data_mut();
    for glyph in layout.glyphs() {
        if progress.is_some_and(ExportProgress::cancelled){return;}
        let (metrics, bitmap) = font.rasterize_config(glyph.key);
        for y in 0..metrics.height {
            let py = glyph.y.floor() as i32 + y as i32;
            if py < 0 || py >= height { continue; }
            for x in 0..metrics.width {
                let px = glyph.x.floor() as i32 + x as i32;
                if px < 0 || px >= width { continue; }
                let coverage = bitmap[y * metrics.width + x] as f32 / 255.0;
                let src_alpha = coverage * (item.color[3] as f32 / 255.0);
                if src_alpha <= 0.0 { continue; }
                let target = (py as usize * width as usize + px as usize) * 4;
                let retain = 1.0 - src_alpha;
                for channel in 0..3 {
                    bytes[target + channel] = (item.color[channel] as f32 * src_alpha
                        + bytes[target + channel] as f32 * retain).round().clamp(0.0, 255.0) as u8;
                }
                bytes[target + 3] = (255.0 * src_alpha
                    + bytes[target + 3] as f32 * retain).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn draw_export_text(pixmap: &mut Pixmap, item: &crate::project::TextItem, progress: Option<&ExportProgress>) {
    let angle = if item.rotation_deg.is_finite() { item.rotation_deg } else { 0.0 };
    if angle.abs() < 0.001 {
        draw_export_text_unrotated(pixmap, item, progress);
        return;
    }
    let Some(mut temp) = Pixmap::new(pixmap.width(), pixmap.height()) else { return };
    draw_export_text_unrotated(&mut temp, item, progress);
    if progress.is_some_and(ExportProgress::cancelled){return;}
    let transform = Transform::from_translate(-item.x, -item.y)
        .post_rotate(angle)
        .post_translate(item.x, item.y);
    pixmap.draw_pixmap(0, 0, temp.as_ref(), &tiny_skia::PixmapPaint::default(), transform, None);
}

fn fill_skia_polygon(
    pixmap: &mut Pixmap, mut points: impl Iterator<Item=(f32,f32)>, paint: &Paint, ts: Transform,
) {
    let Some((x,y)) = points.next() else { return };
    let mut path = PathBuilder::new();
    path.move_to(x,y);
    for (x,y) in points { path.line_to(x,y); }
    path.close();
    if let Some(path) = path.finish() {
        pixmap.fill_path(&path,paint,tiny_skia::FillRule::Winding,ts,None);
    }
}

fn fill_skia_stroke_region(
    pixmap:&mut Pixmap, s:&crate::project::Stroke, paint:&Paint, ts:Transform,
) {
    let rings=crate::fill_tools::split_fill_rings(&s.points);
    if rings.is_empty() {return;}
    let mut path=PathBuilder::new();
    for ring in rings {
        let mut iter=ring.iter();
        let Some(first)=iter.next() else {continue};
        path.move_to(first.x,first.y);
        for p in iter {path.line_to(p.x,p.y);}
        path.close();
    }
    if let Some(path)=path.finish() {
        pixmap.fill_path(&path,paint,tiny_skia::FillRule::EvenOdd,ts,None);
    }
}

pub(crate) fn draw_skia_stroke(pixmap: &mut Pixmap, s: &crate::project::Stroke, ts: Transform) {
    if crate::raster_patch::is_patch(s) {
        crate::raster_patch::render(pixmap,s,ts);
        return;
    }
    use crate::brush_engine::{visit_round_marks, RoundMark};
    if s.points.is_empty() { return; }
    let alpha = (s.color[3] as f32 * s.opacity.clamp(0.0,1.0)) as u8;
    let mut paint = Paint::default();
    paint.anti_alias = true;
    if let Some(fc) = s.fill_color.filter(|_| s.points.len() >= 3) {
        paint.set_color_rgba8(fc[0], fc[1], fc[2], (fc[3] as f32 * s.opacity.clamp(0.0,1.0)) as u8);
        fill_skia_stroke_region(pixmap,s,&paint,ts);
    }
    if alpha == 0 { return; }
    if crate::coverage::export(pixmap,s,ts,alpha){return;}
    if crate::custom_brush::export(pixmap,s,alpha,ts) {
        return;
    }
    if let Some(texture) = crate::texture_brush::TextureBrush::for_stroke(s) {
        texture.export(pixmap, s, alpha, ts);
        return;
    }
    // Non-round raster tips now flow through the shared continuous-stroke engine.
    // This keeps canvas preview and PNG/video export on the same geometry path.
    let mut centerline = None;
    visit_round_marks(s, |mark, flow| {
        paint.set_color_rgba8(s.color[0], s.color[1], s.color[2], (alpha as f32 * flow) as u8);
        match mark {
            RoundMark::Outline(contour) => fill_skia_polygon(pixmap, contour.into_iter(), &paint, ts),
            RoundMark::Dot(dab) => {
                let mut pb = PathBuilder::new();
                pb.push_circle(dab.x,dab.y,dab.radius);
                if let Some(path) = pb.finish() {
                    pixmap.fill_path(&path,&paint,tiny_skia::FillRule::Winding,ts,None);
                }
            }
            RoundMark::Line { width } => {
                let path = centerline.get_or_insert_with(|| {
                    let mut pb = PathBuilder::new();
                    if s.is_vector || s.brush_preset == crate::project::KritaBrushPreset::Fineliner {
                        let path = crate::vector_path::vector_centerline(s);
                        if let Some(&(x,y)) = path.first() {
                            pb.move_to(x,y);
                            for &(x,y) in path.iter().skip(1) { pb.line_to(x,y); }
                        }
                    } else if s.brush_preset == crate::project::KritaBrushPreset::GPenInk {
                        let path=crate::brush_engine::smooth_krita_2d_points(&s.points,width);
                        if let Some(first)=path.first() {
                            pb.move_to(first.x,first.y);
                            for p in path.iter().skip(1) {pb.line_to(p.x,p.y);}
                        }
                    } else if s.brush_preset == crate::project::KritaBrushPreset::SmoothInk {
                        let path = crate::brush_engine::smooth_ink_points(&s.points, width);
                        if let Some(first) = path.first() {
                            pb.move_to(first.x,first.y);
                            for p in path.iter().skip(1) { pb.line_to(p.x,p.y); }
                        }
                    } else {
                        let path = crate::brush_engine::smooth_freehand_points(&s.points, width);
                        if let Some(first) = path.first() {
                            pb.move_to(first.x,first.y);
                            for p in path.iter().skip(1) { pb.line_to(p.x,p.y); }
                        }
                    }
                    pb.finish()
                });
                if let Some(path) = path {
                    let brush = Stroke {
                        width,
                        line_cap: if s.is_vector && s.tip_shape == BrushTipShape::Square {
                            tiny_skia::LineCap::Square
                        } else if !s.is_vector && s.tip_shape != BrushTipShape::Round {
                            tiny_skia::LineCap::Butt
                        } else {
                            tiny_skia::LineCap::Round
                        },
                        line_join: tiny_skia::LineJoin::Round, ..Stroke::default()
                    };
                    pixmap.stroke_path(path,&paint,&brush,ts,None);

                    if !s.is_vector && s.tip_shape != BrushTipShape::Round && s.points.len() >= 2 {
                        let first=&s.points[0];
                        let second=&s.points[1];
                        let last=&s.points[s.points.len()-1];
                        let before_last=&s.points[s.points.len()-2];
                        for cap in [
                            crate::brush_engine::raster_tip_cap_polygon(
                                (first.x,first.y),(second.x,second.y),width,s.tip_shape),
                            crate::brush_engine::raster_tip_cap_polygon(
                                (last.x,last.y),(before_last.x,before_last.y),width,s.tip_shape),
                        ] {
                            if cap.len()>=3 {
                                fill_skia_polygon(pixmap,cap.into_iter(),&paint,ts);
                            }
                        }
                    }
                }
            }
        }
    });
}

// tiny-skia accepts premultiplied pixels; decoded PNG/media pixels are straight RGBA.
fn copy_straight_rgba_to_pixmap(image: &RgbaImage, pixmap: &mut Pixmap) {
    for (src, dst) in image.as_raw().as_chunks::<4>().0.iter().zip(pixmap.data_mut().as_chunks_mut::<4>().0) {
        let alpha = u16::from(src[3]);
        for c in 0..3 {
            dst[c] = ((u16::from(src[c]) * alpha + 127) / 255) as u8;
        }
        dst[3] = src[3];
    }
}

// Consume the renderer's allocation instead of keeping a second full 4K
// buffer alive for each transparent image in the encoder queue. Convert
// only after taking the bytes (Pixmap itself must remain premultiplied).
fn into_straight(pixmap: Pixmap, progress: &ExportProgress) -> Result<RgbaImage,String> {
    let (w,h)=(pixmap.width(),pixmap.height());
    let mut bytes=pixmap.take();
    for batch in bytes.chunks_mut(256*1024) {
        progress.ensure_active()?;
        for px in batch.as_chunks_mut::<4>().0 {
            if px[3]==255 || px[3]==0 {continue;}
            let alpha=f64::from(px[3])/255.;
            for c in &mut px[..3] {
                *c=(f64::from(*c)/alpha+0.5) as u8;
            }
        }
    }
    RgbaImage::from_raw(w,h,bytes).ok_or_else(||"Invalid frame buffer".into())
}

#[cfg(test)]
fn pixmap_to_rgba_image(pixmap: &Pixmap) -> RgbaImage {
    let w = pixmap.width();
    let h = pixmap.height();
    let mut raw_rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        raw_rgba.push(c.red());
        raw_rgba.push(c.green());
        raw_rgba.push(c.blue());
        raw_rgba.push(c.alpha());
    }
    RgbaImage::from_raw(w, h, raw_rgba).unwrap_or_else(|| RgbaImage::new(w, h))
}

fn motion_length(p:&AniProject,seconds:u32)->usize {
    (p.fps.clamp(12,30)*seconds.clamp(1,30)) as usize
}

pub fn motion_visible(p:&AniProject,frame:usize)->bool {
    p.layers.iter().filter(|l|l.visible && !l.is_guide && l.opacity>0.).any(|l|{
        l.exposure_at(frame).is_some_and(|(_,cel)|cel.strokes.iter().any(crate::wiggle::active) ||
            cel.symbol_instances.iter().filter_map(|i|p.library_symbols.get(&i.symbol_name))
                .any(|sym|sym.strokes.iter().any(crate::wiggle::active)))
    })
}

// Capture just the visible pose. The user's keys, audio, undo and layer ends stay untouched.
fn motion_clip(p:&AniProject,frame:usize,seconds:u32)->Result<AniProject,String> {
    if !motion_visible(p,frame){return Err("No moving brush on this frame / مفيش فرشة متحركة ظاهرة على الفريم ده".into());}
    let total=motion_length(p,seconds);
    let mut clip=AniProject{
        width:p.width,height:p.height,fps:p.fps.clamp(12,30),total_frames:total,
        background_color:p.background_color,background_transparent:p.background_transparent,
        library_symbols:p.library_symbols.clone(),layers:Vec::new(),..Default::default()
    };
    for layer in p.layers.iter().filter(|l|l.visible && !l.is_guide && l.exposure_at(frame).is_some()){
        let mut cel=p.evaluate_layer_at_frame(layer,frame);
        cel.motion_tween=false;
        cel.tween_mode=crate::project::TweenMode::None;
        let mut copy=layer.clone();
        copy.annotations.clear();
        copy.keyframes=[(1,cel)].into();
        copy.exposure_end=total;
        clip.layers.push(copy);
    }
    Ok(clip)
}

#[derive(Clone,Copy)]
pub enum Job {
    Video(VideoExportFormat),
    Motion(VideoExportFormat,usize,u32),
    Image(ImageExportFormat,usize),
    Sheet,
    Lottie,
}

impl Job {
    pub fn units(self,p:&AniProject)->usize {
        match self{
            Self::Video(_)=>p.total_frames.max(1),
            Self::Motion(_,_,seconds)=>motion_length(p,seconds),
            Self::Sheet=>p.total_frames.max(1)+1,
            Self::Image(..)=>2,
            Self::Lottie=>p.layers.len()+1,
        }
    }
    pub fn ext(self)->&'static str {
        match self{
            Self::Video(f)|Self::Motion(f,..)=>f.ext(),
            Self::Image(f,_)=>f.ext(),
            Self::Sheet=>"png",
            Self::Lottie=>"json",
        }
    }
    pub(crate) fn check_target(self, p: &AniProject, path: &Path, progress: &ExportProgress) -> Result<(), String> {
        progress.ensure_active()?;
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext != self.ext() && !matches!((self.ext(), ext.as_str()), ("jpg","jpeg") | ("tiff","tif")) {
            return Err(format!("Choose a .{0} filename. اختار اسم ملف بامتداد .{0}", self.ext()));
        }
        if path.exists() {
            let target = path.canonicalize().map_err(|e|e.to_string())?;
            let source_paths = p.layers.iter().flat_map(|l| l.keyframes.values())
                .flat_map(|f| &f.media_items).map(|m| &m.path)
                .chain(p.audio_tracks.iter().map(|a| &a.file_path));
            let mut checked = std::collections::HashSet::new();
            for source in source_paths.filter(|s| !s.is_empty()) {
                progress.ensure_active()?;
                let input = Path::new(source);
                if !checked.insert(input) { continue; }
                if input == path || input.canonicalize().is_ok_and(|real|real == target) {
                    return Err("Choose another name. This file is used in the project. اختار اسم تاني، الملف مستخدم في المشروع.".into());
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn run(self,p:&AniProject,path:&Path,progress:&ExportProgress)->Result<(),String>{
        self.check_target(p,path,progress)?;
        self.run_checked(p,path,progress)
    }

    pub(crate) fn run_checked(self,p:&AniProject,path:&Path,progress:&ExportProgress)->Result<(),String>{
        crate::persistence::validate_project_bounds(p)?;
        if let Self::Motion(f,frame,seconds)=self {
            progress.checkpoint(0)?;
            let clip=motion_clip(p,frame,seconds)?;
            return export_video_multi_format(&clip,path,f,p.background_color,progress);
        }
        if let Self::Video(f)=self{return export_video_multi_format(p,path,f,p.background_color,progress);}
        staged_output(path,self.ext(),progress,|temp|{
            progress.checkpoint(0)?;
            match self {
                Self::Image(f,frame)=>export_single_image_format(p,frame,temp,f,p.background_color,progress)?,
                Self::Sheet=>{export_sprite_sheet(p,temp,progress)?;}
                Self::Lottie=>export_lottie_json(p,temp,progress)?,
                Self::Video(_)|Self::Motion(..)=>unreachable!(),
            }
            progress.checkpoint(self.units(p))
        })
    }
}

// Stream compressed PNG chunks straight to the staged file. The encoder sees
// straight RGBA, so semitransparent edges keep their color on reimport.
struct CheckedWriter<'a>{file:BufWriter<fs::File>,progress:&'a ExportProgress}
impl Write for CheckedWriter<'_>{
    fn write(&mut self,data:&[u8])->std::io::Result<usize>{
        if self.progress.cancelled(){return Err(std::io::Error::other("Export cancelled"));}
        self.file.write(data)
    }
    fn flush(&mut self)->std::io::Result<()>{self.file.flush()}
}
fn write_png(path:&Path,w:u32,h:u32,data:&[u8],progress:&ExportProgress)->Result<(),String>{
    use image::{ImageEncoder,ExtendedColorType,codecs::png::{PngEncoder,CompressionType,FilterType}};
    let mut output=CheckedWriter{file:BufWriter::with_capacity(128*1024,fs::File::create(path).map_err(|e|e.to_string())?),progress};
    PngEncoder::new_with_quality(&mut output,CompressionType::Fast,FilterType::Sub)
        .write_image(data,w,h,ExtendedColorType::Rgba8).map_err(|e|e.to_string())?;
    output.flush().map_err(|e|e.to_string())
}

mod native_webp;

fn export_single_image_format(
    project: &AniProject,
    frame_idx: usize,
    out_path: &Path,
    format: ImageExportFormat,
    bg_rgba: [u8; 4],
    progress:&ExportProgress,
) -> Result<(), String> {
    crate::persistence::validate_project_bounds(project)?;
    let pixmap=progress.render(project,frame_idx,format.is_transparent(),bg_rgba);
    progress.checkpoint(1)?;
    if matches!(format, ImageExportFormat::PngTransparent | ImageExportFormat::PngSolid) {
        let (w,h)=(pixmap.width(),pixmap.height());
        let bytes=if format.is_transparent() {into_straight(pixmap,progress)?.into_raw()} else {pixmap.take()};
        return write_png(out_path,w,h,&bytes,progress);
    }
    let img_buf = into_straight(pixmap,progress)?;
    if format==ImageExportFormat::Webp{
        if let Some(bytes)=native_webp::encode(&img_buf,&progress.cancel){
            progress.checkpoint(1)?;
            let mut out=CheckedWriter{file:BufWriter::new(fs::File::create(out_path).map_err(|e|e.to_string())?),progress};
            for block in bytes.chunks(128*1024){out.write_all(block).map_err(|e|e.to_string())?;}
            return out.flush().map_err(|e|e.to_string());
        }
        progress.checkpoint(1)?;
    }
    let dyn_img = image::DynamicImage::ImageRgba8(img_buf);

    match format {
        ImageExportFormat::PngTransparent | ImageExportFormat::PngSolid => unreachable!(),
        ImageExportFormat::Jpg => {
            image::DynamicImage::ImageRgb8(dyn_img.to_rgb8())
                .save_with_format(out_path, ImageFormat::Jpeg)
                .map_err(|e| e.to_string())
        }
        ImageExportFormat::Webp => {
            dyn_img.save_with_format(out_path, ImageFormat::WebP).map_err(|e| e.to_string())
        }
        ImageExportFormat::Bmp => {
            image::DynamicImage::ImageRgb8(dyn_img.to_rgb8())
                .save_with_format(out_path, ImageFormat::Bmp)
                .map_err(|e| e.to_string())
        }
        ImageExportFormat::Tiff => {
            dyn_img.save_with_format(out_path, ImageFormat::Tiff).map_err(|e| e.to_string())
        }
    }
}

// Keep the historical one-row layout, but refuse huge output before allocation.
fn sprite_sheet_dimensions(fw: u32, fh: u32, frames: usize) -> Result<(u32,u32), String> {
    let width = u32::try_from(frames).ok().and_then(|n| fw.checked_mul(n))
        .filter(|&w| w > 0).ok_or("Sprite Sheet dimensions overflow.")?;
    let pixels = u64::from(width) * u64::from(fh);
    if fh == 0 || pixels > 64 * 1024 * 1024 {
        return Err("Sprite Sheet too large (256 MiB RGBA limit). Export a PNG sequence or use fewer frames.".into());
    }
    Ok((width, fh))
}

fn export_sprite_sheet(project: &AniProject, out_path: &Path, progress:&ExportProgress) -> Result<usize, String> {
    crate::persistence::validate_project_bounds(project)?;
    let total = project.total_frames.max(1);
    let fw = project.width;
    let (width, height) = sprite_sheet_dimensions(fw, project.height, total)?;
    let mut sheet = RgbaImage::new(width, height);
    // Render each exposure once. Animated brush, tween and symbol changes
    // already split the same schedule used by video and GIF into single frames.
    for (start, count) in export_frame_runs(project) {
        progress.checkpoint(start-1)?;
        let pix=progress.render(project,start,project.background_transparent,project.background_color);
        let frame = into_straight(pix,progress)?;
        for f in start..start+count {
            progress.checkpoint(f-1)?;
            image::imageops::replace(&mut sheet, &frame, (f as i64 - 1) * i64::from(fw), 0);
        }
    }
    progress.checkpoint(total)?;
    write_png(out_path,sheet.width(),sheet.height(),sheet.as_raw(),progress)?;
    Ok(total)
}

fn export_lottie_json(project: &AniProject, out_path: &Path, progress:&ExportProgress) -> Result<(), String> {
    let total = project.total_frames.max(1);
    let fps = project.fps.max(1);
    let mut layers_json = Vec::new();

    for (l_idx, layer) in project.layers.iter().enumerate() {
        progress.checkpoint(l_idx)?;
        if !layer.visible || layer.is_guide {
            continue;
        }
        let fd = project.evaluate_layer_at_frame(layer, 1);
        let mut shapes = Vec::new();
        for s in &fd.strokes {
            if crate::raster_patch::is_patch(s) || crate::wiggle::active(s) {
                return Err("This basic Lottie exporter does not support raster artwork. Use PNG or video export.".into());
            }
            if s.points.len() < 2 {
                continue;
            }
            let vertices: Vec<[f32; 2]> = s.points.iter().map(|p| [p.x, p.y]).collect();
            let in_tangents: Vec<[f32; 2]> = vec![[0.0, 0.0]; vertices.len()];
            let out_tangents: Vec<[f32; 2]> = vec![[0.0, 0.0]; vertices.len()];
            shapes.push(serde_json::json!({
                "ty": "gr",
                "it": [
                    {
                        "ty": "sh",
                        "ks": {
                            "a": 0,
                            "k": {
                                "i": in_tangents,
                                "o": out_tangents,
                                "v": vertices,
                                "c": false
                            }
                        }
                    },
                    {
                        "ty": "st",
                        "c": { "a": 0, "k": [s.color[0] as f32 / 255.0, s.color[1] as f32 / 255.0, s.color[2] as f32 / 255.0, 1.0] },
                        "o": { "a": 0, "k": 100 },
                        "w": { "a": 0, "k": s.base_width },
                        "lc": 2,
                        "lj": 2
                    }
                ]
            }));
        }

        layers_json.push(serde_json::json!({
            "ddd": 0,
            "ind": l_idx + 1,
            "ty": 4,
            "nm": layer.name,
            "sr": 1,
            "ks": {
                "o": { "a": 0, "k": 100 },
                "r": { "a": 0, "k": 0 },
                "p": { "a": 0, "k": [0, 0, 0] },
                "a": { "a": 0, "k": [0, 0, 0] },
                "s": { "a": 0, "k": [100, 100, 100] }
            },
            "shapes": shapes,
            "ip": 0,
            "op": total,
            "st": 0
        }));
    }

    progress.checkpoint(project.layers.len())?;
    let lottie = serde_json::json!({
        "v": "5.7.4",
        "fr": fps,
        "ip": 0,
        "op": total,
        "w": project.width,
        "h": project.height,
        "nm": "Stick_Animation",
        "ddd": 0,
        "assets": [],
        "layers": layers_json
    });

    let serialized = serde_json::to_string_pretty(&lottie).map_err(|e| e.to_string())?;
    fs::write(out_path, serialized).map_err(|e| e.to_string())
}

// The timeline yields one render per held interval and one per moving frame.
use crate::timeline_render::runs as export_frame_runs;

// Keep parallel rendering bounded by memory rather than retaining an entire
// animation in RAM. Budget includes the frame plus temporary compositing space.
fn export_batch_size(project: &AniProject) -> usize {
    // Media decoding can dominate a small canvas, especially with 4K video.
    let media=project.layers.iter().any(|l|l.visible && l.keyframes.values().any(|f|!f.media_items.is_empty()));
    let bytes = u64::from(project.width.max(1)) * u64::from(project.height.max(1)) * 8;
    let budget = 64 * 1024 * 1024u64;
    ((budget / bytes.max(1)).max(1) as usize)
        .min(rayon::current_num_threads().max(1))
        .min(if media {2} else {8})
}

#[derive(Default)]
pub struct ExportProgress {
    media_error: std::sync::OnceLock<String>,
    pub frames: std::sync::atomic::AtomicUsize,
    pub cancel: std::sync::atomic::AtomicBool,
}
impl ExportProgress {
    fn cancelled(&self)->bool{self.cancel.load(std::sync::atomic::Ordering::Acquire)}
    pub(crate) fn render(&self,p:&AniProject,f:usize,transparent:bool,bg:[u8;4])->Pixmap{
        render_abortable(p,f,transparent,bg,|_,_|true,Some(self))
    }
    fn checkpoint(&self, frames: usize) -> Result<(), String> {
        use std::sync::atomic::Ordering::Relaxed;
        self.frames.store(frames, Relaxed);
        self.ensure_active()
    }
    fn ensure_active(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("Export cancelled. Original file unchanged.\nتم إلغاء التصدير. الملف القديم زي ما هو.".into())
        } else if let Some(message)=self.media_error.get() {
            Err(message.clone())
        } else {
            Ok(())
        }
    }
}

// Keep the last good export in place through cancellation, encoder errors
// and disk-full failures. The same-directory rename is the only commit.
struct PendingOutput(PathBuf);
impl Drop for PendingOutput {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

fn staged_output(target: &Path, ext: &str, progress: &ExportProgress,
    write: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let mut nonce = [0_u8; 12];
    getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
    let path = target.with_file_name(format!(".stick-{:016x}-{:08x}.{ext}",
        u64::from_le_bytes(nonce[..8].try_into().unwrap()),
        u32::from_le_bytes(nonce[8..].try_into().unwrap())));
    fs::File::create_new(&path).map_err(|e| e.to_string())?;
    let stage = PendingOutput(path);
    write(&stage.0)?;
    let file = fs::OpenOptions::new().write(true).open(&stage.0).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e|e.to_string())?.len()==0 {
        return Err("The encoder produced an empty file.".into());
    }
    file.sync_all().map_err(|e|e.to_string())?;
    drop(file);
    // Flushing a large video may take seconds after the last encoded frame.
    progress.ensure_active()?;
    fs::rename(&stage.0, target).map_err(|e|format!("Could not replace the previous export: {e}"))
}

// GIF stores whole centiseconds. Round frame boundaries, including above 100 fps.
fn gif_delay_ms(frame: usize, fps: u32) -> u32 {
    let fps = u64::from(fps.max(1));
    let boundary = |n: u64| (n * 100 + fps / 2) / fps;
    let start = (frame - 1) as u64;
    ((boundary(start + 1) - boundary(start)) * 10) as u32
}

fn encode_gif(project: &AniProject, out_path: &Path, bg_rgba: [u8; 4],
              progress: &ExportProgress,cut:&crate::director::Cut) -> Result<(), String> {
    let mut file = BufWriter::new(fs::File::create(out_path).map_err(|e| e.to_string())?);
    let w=u16::try_from(project.width).map_err(|_|"GIF width exceeds 65535")?;
    let h=u16::try_from(project.height).map_err(|_|"GIF height exceeds 65535")?;
    let mut encoder=gif::Encoder::new(&mut file,w,h,&[]).map_err(|e|e.to_string())?;
    encoder.set_repeat(gif::Repeat::Infinite).map_err(|e|e.to_string())?;
    let runs=cut.runs(project);
    let source=cut.renderer(project,false,bg_rgba,progress);
    // Quantize and compress independent frames on the same bounded worker pool.
    // The writer only has to emit them in order, including long held poses.
    for batch in runs.chunks(export_batch_size(project)) {
        progress.checkpoint(batch[0].0-1)?;
        let ready: Result<Vec<_>,String>=batch.par_iter().map(|&(start,_)| {
            let mut pix=source.frame(start)?;
            if progress.cancelled(){return Err("Export cancelled / تم إلغاء التصدير".into())}
            let mut frame=gif::Frame::from_rgba_speed(w,h,pix.data_mut(),10);
            progress.ensure_active()?;
            frame.make_lzw_pre_encoded();
            Ok(frame)
        }).collect();
        for (mut frame,&(start,repeats)) in ready?.into_iter().zip(batch) {
            let mut delay:u64=(start..start+repeats).map(|f|u64::from(gif_delay_ms(f,project.fps))/10).sum();
            if runs.len()==1 {delay=delay.max(1);}
            while delay>0 {
                progress.checkpoint(start-1)?;
                frame.delay=delay.min(u16::MAX as u64) as u16;
                delay-=u64::from(frame.delay);
                encoder.write_lzw_pre_encoded_frame(&frame).map_err(|e|e.to_string())?;
            }
            progress.checkpoint(start+repeats-1)?;
        }
    }
    encoder.into_inner().map_err(|e|e.to_string())?;
    file.flush().map_err(|e|e.to_string())
}

pub fn export_video_multi_format(
    project: &AniProject, target: &Path, format: VideoExportFormat, bg_rgba: [u8; 4],
    progress: &ExportProgress,
) -> Result<(), String> {
    export_cut(project,target,format,bg_rgba,progress,&crate::director::Cut::Plain)
}

pub(crate) fn export_cut(
    project:&AniProject,target:&Path,format:VideoExportFormat,bg_rgba:[u8;4],
    progress:&ExportProgress,cut:&crate::director::Cut
)->Result<(),String>{
    cut.validate(project,target,format,progress)?;
    crate::persistence::validate_project_bounds(project)?;
    if project.total_frames>crate::timeline_ops::MAX_TIMELINE_FRAMES {
        return Err("Timeline exceeds the export frame limit.".into());
    }
    if !target.extension().and_then(|e|e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(format.ext())) {
        return Err(format!("Choose a .{} filename.",format.ext()));
    }
    staged_output(target,format.ext(),progress,|path|{
        progress.checkpoint(0)?;
        if format==VideoExportFormat::GifInstant {
            encode_gif(project,path,bg_rgba,progress,cut)?;
        } else {
            let hardware=cut.length(project.total_frames)>=24 && matches!(format,VideoExportFormat::Mp4|VideoExportFormat::Mkv|VideoExportFormat::Mov)
                && project.width>=160 && project.height>=128 && cfg!(windows);
            if !hardware || encode_video(project,path,format,bg_rgba,progress,true,cut).is_err(){
                progress.checkpoint(0)?;
                encode_video(project,path,format,bg_rgba,progress,false,cut)?;
            }
        }
        progress.checkpoint(cut.length(project.total_frames))
    })
}

// Ensure a panic in a renderer or early pipe error cannot leave an encoder alive.
struct Encoder(std::process::Child);
impl Drop for Encoder {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(),Ok(Some(_))) {
            let _=self.0.kill();
            let _=self.0.wait();
        }
    }
}

fn encode_video(project:&AniProject, output_path:&Path, format:VideoExportFormat,
    bg_rgba:[u8;4], progress:&ExportProgress,hardware:bool,cut:&crate::director::Cut) -> Result<(),String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let ffmpeg_bin=ensure_encoder(&exe_dir,progress)?;
    let fps = project.fps.max(1).to_string();
    let size = format!("{}x{}", project.width.max(1), project.height.max(1));
    let transparent = format == VideoExportFormat::Webm && project.background_transparent;

    // Stream raw frames directly to the encoder: no intermediate PNG
    // compression/decompression, no temporary frame directory.
    let mut cmd = crate::hidden_command(&ffmpeg_bin);
    cmd.args(["-y", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "rawvideo",
        "-pixel_format", "rgba", "-video_size", &size, "-framerate", &fps,
        "-i", "pipe:0"]);
    crate::export_audio::configure(&mut cmd,&project.audio_tracks,cut.offset(),cut.length(project.total_frames),
        project.fps,format.ext())?;
    progress.checkpoint(0)?;
    // Make the RGB -> YUV matrix and output metadata agree. Keep 4:2:0
    // compatibility for common video players; PNG remains the exact RGB output.
    let even_bt709 = "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv";
    let bt709 = "scale=out_color_matrix=bt709:out_range=tv";
    match format {
        VideoExportFormat::Mp4 | VideoExportFormat::Mov | VideoExportFormat::Mkv => {
            cmd.args(["-vf",even_bt709]);
            if hardware{
                cmd.args(["-c:v","h264_nvenc","-preset","p3","-rc","vbr","-cq","18","-b:v","0"]);
            }else{
                cmd.args(["-c:v","libx264","-preset","ultrafast","-crf","18"]);
            }
            cmd.args(["-pix_fmt", "yuv420p", "-colorspace", "bt709",
                "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"]);
            if matches!(format,VideoExportFormat::Mp4|VideoExportFormat::Mov){cmd.args(["-movflags","+faststart"]);}
            if format == VideoExportFormat::Mov { cmd.args(["-f", "mov"]); }
        }
        VideoExportFormat::Avi => {
            // AVI players often ignore color metadata and assume BT.601.
            // Use that matrix for this legacy container to avoid a color shift.
            cmd.args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt601:out_range=tv",
                "-c:v", "mpeg4", "-q:v", "3", "-pix_fmt", "yuv420p",
                "-colorspace", "smpte170m", "-color_primaries", "smpte170m",
                "-color_trc", "smpte170m", "-color_range", "tv"]);
        }
        VideoExportFormat::Webm => {
            cmd.args(["-vf", bt709, "-c:v", "libvpx-vp9", "-deadline", "realtime",
                "-pix_fmt", "yuva420p", "-colorspace", "bt709", "-color_primaries", "bt709",
                "-color_trc", "bt709", "-color_range", "tv"]);
        }
        VideoExportFormat::GifInstant => unreachable!(),
    }
    cmd.arg(output_path).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = Encoder(cmd.spawn().map_err(|e| format!("FFmpeg launch error: {e}"))?);
    let mut stdin = child.0.stdin.take().ok_or("FFmpeg stdin unavailable")?;
    let mut stderr = child.0.stderr.take().ok_or("FFmpeg stderr unavailable")?;
    // Drain stderr concurrently so an encoder error can never block the pipe.
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(8192).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut stderr,&mut std::io::sink());
        bytes
    });

    // The bounded queue overlaps rasterization and encoding. The supervisor
    // can kill FFmpeg even when a pipe write or the final mux is blocked.
    let (write_result,status)=std::thread::scope(|scope|->Result<_,String>{
        let (tx,rx)=std::sync::mpsc::sync_channel::<(Pixmap,usize,usize)>(1);
        let writer=scope.spawn(move||->Result<(),String>{
            for (pixmap,start,repeats) in rx {
                let bytes=if transparent {into_straight(pixmap,progress)?.into_raw()} else {pixmap.take()};
                for index in start..start+repeats {
                    progress.checkpoint(index-1)?;
                    stdin.write_all(&bytes).map_err(|e|format!("FFmpeg frame write error: {e}"))?;
                }
            }
            Ok(())
        });
        let renderer=scope.spawn(move||{
            let runs=cut.runs(project);
            let source=cut.renderer(project,transparent,bg_rgba,progress);
            for batch in runs.chunks(export_batch_size(project)){
                if progress.cancelled(){break;}
                let rendered:Vec<_>=batch.par_iter().map(|&(frame,repeats)|{
                    (source.frame(frame),frame,repeats)
                }).collect();
                for (result,frame,n) in rendered{
                    let pixmap=result?;
                    if progress.cancelled()||tx.send((pixmap,frame,n)).is_err(){return Ok::<(),String>(());}
                }
            }
            Ok(())
        });
        let status=loop{
            if progress.cancelled(){let _=child.0.kill();}
            if let Some(s)=child.0.try_wait().map_err(|e|e.to_string())?{break s;}
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        renderer.join().map_err(|_|"Renderer failed")??;
        Ok((writer.join().map_err(|_|"Encoder pipe failed")?,status))
    })?;
    let stderr = stderr_reader.join().unwrap_or_default();
    progress.checkpoint(cut.length(project.total_frames))?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        if !detail.trim().is_empty() {
            return Err(format!("فشل التصدير: {}", detail.trim()));
        }
        return write_result.and(Err(format!("FFmpeg exited with {status}")));
    }
    write_result
}

// Every import owns a separate persistent directory: old projects refer to these files.
fn new_video_import_dir(root: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    for n in 0..100 {
        let dir = root.join(format!("video_{}_{}_{}", std::process::id(), stamp, n));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("Could not create a unique video import directory.".into())
}

pub fn extract_video_frames(video_path: &Path, fps: u32, max_frames: usize) -> Result<Vec<PathBuf>, String> {
    if max_frames == 0 { return Err("The timeline has no room for this video.".into()); }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let ffmpeg_bin = ensure_ffmpeg_installed(&exe_dir)?;

    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir).join("Stick").join("ImportedVideo");
    let out_dir = new_video_import_dir(&root)?;
    let result = (|| {
        let pattern = out_dir.join("vid_%08d.png");
        let status = crate::hidden_command(&ffmpeg_bin)
            .args(["-y", "-i"]).arg(video_path)
            .args(["-vf", &format!("fps={}", fps.max(1)), "-frames:v",
                &max_frames.saturating_add(1).to_string()])
            .arg(&pattern)
            .status().map_err(|e| format!("Failed to execute FFmpeg: {e}"))?;
        if !status.success() { return Err("Failed to extract video frames.".into()); }
        let mut files: Vec<PathBuf> = fs::read_dir(&out_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
            .collect();
        if files.is_empty() || files.len() > max_frames {
            return Err("Video is empty or exceeds the remaining timeline capacity.".into());
        }
        files.sort();
        Ok(files)
    })();
    if result.is_err() { let _ = fs::remove_dir_all(&out_dir); }
    result
}

#[cfg(test)]
mod layer_opacity_tests {
    use super::*;

    #[test]
    fn straight_export_reuses_storage_preserves_alpha_and_honors_cancel() {
        let mut pixmap=Pixmap::new(256, 256).unwrap();
        for (n,px) in pixmap.data_mut().chunks_exact_mut(4).enumerate() {
            let a=(n/256) as u8;
            let b=(n as u8).min(a);
            px.copy_from_slice(&[b,a-b,a,a]);
        }
        let expected=pixmap_to_rgba_image(&pixmap);
        let ptr=pixmap.data().as_ptr();
        let progress=ExportProgress::default();
        let frame=into_straight(pixmap,&progress).unwrap();
        assert_eq!(frame.as_raw().as_ptr(),ptr);
        assert_eq!(frame,expected);
        progress.cancel.store(true,std::sync::atomic::Ordering::Release);
        assert!(into_straight(Pixmap::new(1024,1024).unwrap(),&progress).is_err());
    }

    #[test]
    fn gif_timing_preserves_a_second_at_fractional_tick_rates() {
        for fps in [12, 24, 30, 60, 100, 120] {
            let delays = (1..=fps as usize).map(|frame| gif_delay_ms(frame, fps));
            assert_eq!(delays.sum::<u32>(), 1000);
        }
    }


    #[test]
    fn failed_or_cancelled_video_keeps_prior_file_and_held_gif_preserves_duration() {
        use image::AnimationDecoder;
        let dir=std::env::temp_dir().join(format!("Stick-staging-{}",std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file=dir.join("مشهد.gif");
        fs::write(&file,b"previous").unwrap();
        let progress=ExportProgress::default();
        assert!(staged_output(&file,"gif",&progress,|temp|{
            fs::write(temp,b"partial").unwrap();
            Err("intentional failure".into())
        }).is_err());
        let mut project=project_with_solid_dab(1.);
        project.total_frames=24;
        project.layers[0].exposure_end = 24;
        project.fps=24;
        assert!(staged_output(&file,"gif",&progress,|temp|{
            fs::write(temp,b"finished encoding").unwrap();
            progress.cancel.store(true,std::sync::atomic::Ordering::Release);
            Ok(())
        }).is_err());
        let save=||export_video_multi_format(&project,&file,VideoExportFormat::GifInstant,[255;4],&progress);
        assert!(save().is_err());
        assert_eq!(fs::read(&file).unwrap(),b"previous");
        assert_eq!(fs::read_dir(&dir).unwrap().count(),1);
        progress.cancel.store(false,std::sync::atomic::Ordering::Relaxed);
        save().unwrap();
        let gif=image::codecs::gif::GifDecoder::new(Cursor::new(fs::read(&file).unwrap())).unwrap();
        let frames=gif.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(),1);
        assert_eq!(frames[0].delay().numer_denom_ms(),(1000,1));
        assert_eq!(progress.frames.load(std::sync::atomic::Ordering::Relaxed),24);
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn oversized_media_is_bounded_without_distorting_the_crop() {
        assert_eq!(media_raster_size(1920.,1080.),(1920,1080));
        assert_eq!(media_raster_size(100000.,100000.),(4096,4096));
        assert_eq!(media_raster_size(65536.,512.),(8192,64));
    }

    #[test]
    fn broken_visible_media_never_replaces_the_previous_export() {
        let mut p=project_with_solid_dab(1.);
        let dir=std::env::temp_dir().join(format!("stick-missing-media-{}",std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bad=dir.join("bad.png");
        let target=dir.join("out.png");
        fs::write(&target,b"previous").unwrap();
        p.layers[0].keyframes.get_mut(&1).unwrap().media_items.push(
            serde_json::from_value(serde_json::json!({"path":bad})).unwrap());
        let job=Job::Image(ImageExportFormat::PngTransparent,1);
        for corrupt in [false,true] {
            if corrupt {fs::write(&bad,b"not a png").unwrap();}
            let err=job.run(&p,&target,&ExportProgress::default()).unwrap_err();
            assert!(err.contains("bad.png"),"{err}");
            assert_eq!(fs::read(&target).unwrap(),b"previous");
        }
        let gif=dir.join("out.gif");
        fs::write(&gif,b"previous").unwrap();
        assert!(Job::Video(VideoExportFormat::GifInstant).run(&p,&gif,&ExportProgress::default()).is_err());
        assert_eq!(fs::read(&gif).unwrap(),b"previous");
        p.layers[0].visible=false;
        job.run(&p,&target,&ExportProgress::default()).unwrap();
        assert!(image::open(&target).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_still_job_is_staged_reports_completion_and_protects_old_output(){
        use std::sync::atomic::Ordering::Relaxed;
        let p=project_with_solid_dab(1.);
        let dir=std::env::temp_dir().join(format!("stick-still-{}",std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for job in [Job::Sheet,Job::Lottie,Job::Image(ImageExportFormat::PngTransparent,1),
            Job::Image(ImageExportFormat::Jpg,1),Job::Image(ImageExportFormat::Bmp,1),
            Job::Image(ImageExportFormat::Tiff,1),Job::Image(ImageExportFormat::Webp,1)] {
            let target=dir.join(format!("out.{}",job.ext()));
            let progress=ExportProgress::default();
            job.run(&p,&target,&progress).unwrap();
            assert_eq!(progress.frames.load(Relaxed),job.units(&p));
            let saved=fs::read(&target).unwrap();
            assert!(!saved.is_empty());
            progress.cancel.store(true,Relaxed);
            assert!(job.run(&p,&target,&progress).is_err());
            assert_eq!(saved,fs::read(&target).unwrap());
            fs::remove_file(target).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn exports_never_replace_a_project_or_imported_artwork() {
        let mut p=project_with_solid_dab(1.);
        let dir=std::env::temp_dir().join(format!("stick-sources-{}",std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let original=dir.join("prior.stick");
        let image=dir.join("image.PNG");
        fs::write(&original,b"project").unwrap();
        fs::write(&image,b"reference").unwrap();
        let job=Job::Image(ImageExportFormat::PngTransparent,1);
        for j in [job,Job::Sheet,Job::Lottie,Job::Video(VideoExportFormat::Mp4)] {
            assert!(j.run(&p,&original,&ExportProgress::default()).is_err());
            assert_eq!(fs::read(&original).unwrap(),b"project");
        }
        assert!(job.check_target(&p,&image,&ExportProgress::default()).is_ok());
        let mut item:crate::project::MediaItem=serde_json::from_str("{}").unwrap();
        item.path=image.to_string_lossy().into_owned();
        p.layers[0].keyframes.entry(1).or_default().media_items.push(item);
        assert!(job.run(&p,&dir.join(".").join("image.PNG"),&ExportProgress::default()).is_err());
        assert_eq!(fs::read(image).unwrap(),b"reference");
        assert!(Job::Image(ImageExportFormat::Jpg,1).check_target(&p,&dir.join("out.JPEG"),&ExportProgress::default()).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sprite_sheet_limits_are_checked_before_allocating() {
        assert_eq!(sprite_sheet_dimensions(64,32,10).unwrap(), (640,32));
        assert!(sprite_sheet_dimensions(u32::MAX,32,2).is_err());
        assert!(sprite_sheet_dimensions(3840,2160,100).is_err());
    }

    #[test]
    fn consecutive_video_imports_keep_previous_frames() {
        let root = std::env::temp_dir().join(format!("stick_video_import_test_{}_{}",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let a = new_video_import_dir(&root).unwrap();
        let frame = a.join("vid_00000001.png");
        fs::write(&frame, b"first import").unwrap();
        let b = new_video_import_dir(&root).unwrap();
        assert_ne!(a,b);
        assert_eq!(fs::read(frame).unwrap(), b"first import");
        fs::remove_dir_all(root).unwrap();
    }
    use crate::project::{KritaBrushPreset, Stroke as ProjectStroke, StrokePoint};

    fn project_with_solid_dab(opacity: f32) -> AniProject {
        let mut project = AniProject::default();
        project.width = 48;
        project.height = 48;
        project.layers[0].opacity = opacity;
        project.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .strokes
            .push(ProjectStroke { ink_id: 0,
                points: vec![StrokePoint { x: 24.0, y: 24.0, pressure: 1.0 }],
                color: [240, 30, 20, 255],
                fill_color: None,
                base_width: 16.0,
                is_vector: false,
                brush_preset: KritaBrushPreset::GPenInk,
                opacity: 1.0,
                brush_texture_id: None,
            tip_shape: BrushTipShape::Round,
            });
        project
    }

    #[test]
    fn wiggle_speed_is_per_stroke_and_held_raster_frames_move() {
        let mut project=project_with_solid_dab(1.);
        project.total_frames=12;
        project.layers[0].exposure_end = 12;
        let mut settings=crate::wiggle::Motion{rate:1.,percent:10,..Default::default()};
        let strokes=&mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes;
        strokes[0].points=vec![StrokePoint{x:3.,y:24.,pressure:1.},StrokePoint{x:45.,y:24.,pressure:1.}];
        strokes[0].brush_texture_id=Some(settings.descriptor());
        let old=strokes[0].clone();
        let first=crate::wiggle::at(&old,0.25).unwrap();
        settings.rate=3.;
        settings.percent=1;
        let mut new=old.clone();
        new.brush_texture_id=Some(settings.descriptor());
        assert_ne!(first,crate::wiggle::at(&new,0.25).unwrap());
        assert_eq!(first,crate::wiggle::at(&strokes[0],0.25).unwrap());
        assert!(first.points.len()>10);
        assert!(first.points.iter().all(|p|(p.y-24.).abs()<=4.201));
        strokes.push(new);
        let loaded:AniProject=serde_json::from_slice(&serde_json::to_vec(&project).unwrap()).unwrap();
        assert_eq!(loaded,project);
        assert_eq!(export_frame_runs(&loaded).len(),12);
        let pixels=|frame|render_frame_pixmap(&loaded,frame,true,[0;4]).data().to_vec();
        assert_ne!(pixels(1),pixels(7));
        assert_eq!(pixels(1),pixels(1));
        assert_eq!(loaded.layers[0].keyframes[&1].strokes[0],old);
    }

    #[test]
    fn motion_still_becomes_five_seconds_of_real_gif_frames() {
        use image::AnimationDecoder;
        let mut p=project_with_solid_dab(1.);
        p.fps=12;
        let s=&mut p.layers[0].keyframes.get_mut(&1).unwrap().strokes[0];
        s.points=vec![StrokePoint{x:3.,y:24.,pressure:1.},StrokePoint{x:45.,y:24.,pressure:1.}];
        s.brush_texture_id=Some(crate::wiggle::Motion{percent:10,..Default::default()}.descriptor());
        let old=p.clone();
        let path=std::env::temp_dir().join(format!("stick-motion-{}.gif",std::process::id()));
        let job=Job::Motion(VideoExportFormat::GifInstant,1,5);
        job.run(&p,&path,&ExportProgress::default()).unwrap();
        let data=std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let frames=image::codecs::gif::GifDecoder::new(std::io::Cursor::new(data)).unwrap()
            .into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(),60);
        assert_eq!(frames.iter().map(|f|{let (n,d)=f.delay().numer_denom_ms();n/d}).sum::<u32>(),5000);
        assert!(frames.iter().any(|f|f.buffer()!=frames[0].buffer()));
        assert_eq!(p,old);
        assert!(motion_clip(&p,2,5).is_err());
        if find_ffmpeg_executable().is_some(){
            let mp4=std::env::temp_dir().join(format!("stick-motion-{}.mp4",std::process::id()));
            Job::Motion(VideoExportFormat::Mp4,1,5).run(&p,&mp4,&ExportProgress::default()).unwrap();
            let decoded=crate::hidden_command(find_ffmpeg_executable().unwrap())
                .args(["-loglevel","error","-i"]).arg(&mp4)
                .args(["-an","-pix_fmt","rgb24","-f","rawvideo","pipe:1"]).output().unwrap();
            std::fs::remove_file(mp4).unwrap();
            assert!(decoded.status.success());
            let frame_size=(p.width*p.height*3) as usize;
            assert_eq!(decoded.stdout.len(),frame_size*60);
            assert!(decoded.stdout.chunks_exact(frame_size).any(|frame|frame!=&decoded.stdout[..frame_size]));
            assert_eq!(p,old);
        }
    }

    fn center_alpha(project: &AniProject) -> u8 {
        render_frame_pixmap(project, 1, true, [0, 0, 0, 0])
            .pixel(24, 24)
            .expect("center pixel")
            .alpha()
    }

    #[test]
    fn every_menu_brush_exports_visible_ink_after_project_roundtrip() {
        use crate::persistence::{atomic_save, migration, sniff};
        for (preset, _, _) in KritaBrushPreset::MENU {
            let mut project = project_with_solid_dab(1.0);
            let stroke = &mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0];
            stroke.brush_preset = preset;
            stroke.opacity = preset.default_opacity();
            stroke.points = [(8.,32.,0.35),(24.,12.,0.7),(40.,32.,1.)].into_iter()
                .map(|(x,y,pressure)| StrokePoint { x,y,pressure }).collect();
            let render = |p: &AniProject| render_frame_pixmap(p, 1, true, [0;4]);
            let pixels = render(&project);
            assert!(pixels.data().chunks_exact(4).any(|rgba| rgba[3] > 0), "{preset:?} was empty");
            let bytes = atomic_save::serialize_and_compress_project(&project).unwrap();
            let (loaded, _) = migration::decode_and_migrate(sniff::sniff_project_bytes(&bytes).unwrap()).unwrap();
            assert_eq!(pixels.data(), render(&loaded).data(), "{preset:?} changed on reopen");
        }
    }

    #[test]
    fn marker_preserves_clear_pixels_between_parallel_and_return_passes() {
        let mut project = project_with_solid_dab(1.0);
        project.width = 104;
        project.height = 68;
        let strokes = &mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes;
        let mut marker = strokes.pop().unwrap();
        marker.brush_preset = KritaBrushPreset::ChiselMarker;
        marker.base_width = 12.0;
        marker.opacity = 0.4;
        for path in [
            &[(12.,12.), (92.,12.)][..],
            &[(92.,25.), (12.,25.)],
            &[(12.,42.), (92.,42.), (92.,57.), (12.,57.)],
        ] {
            marker.points = path.iter().map(|&(x,y)| StrokePoint { x, y, pressure: 1.0 }).collect();
            strokes.push(marker.clone());
        }
        let image = render_frame_pixmap(&project, 1, true, [0;4]);
        for x in 18..80 {
            for y in [12,25,42,57] {
                assert!((98..=106).contains(&image.pixel(x,y).unwrap().alpha()));
            }
            for y in [18,33,49] {
                assert_eq!(image.pixel(x,y).unwrap().alpha(), 0, "gap at {x},{y}");
            }
        }
    }

    #[test]
    fn textured_brushes_keep_fast_strokes_and_survive_project_roundtrip() {
        use crate::persistence::{atomic_save, migration, sniff};
        let mut previous_pixels = Vec::new();
        for preset in [KritaBrushPreset::DryBrush, KritaBrushPreset::Chalk,
            KritaBrushPreset::Charcoal, KritaBrushPreset::SoftPastel] {
            let mut project = project_with_solid_dab(1.0);
            project.width = 220;
            let stroke = &mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0];
            stroke.brush_preset = preset;
            stroke.points[0].x = 8.0;
            stroke.points[0].pressure = 0.35;
            stroke.points.push(StrokePoint { x: 210.0, y: 24.0, pressure: 1.0 });
            let image = render_frame_pixmap(&project, 1, true, [0;4]);
            for x in 8..210 {
                assert!((12..36).any(|y| image.pixel(x,y).unwrap().alpha() > 0),
                    "{preset:?} left column {x} empty");
            }
            let ink_at = |x| (10..38).map(|y| u32::from(image.pixel(x,y).unwrap().alpha())).sum::<u32>();
            assert!(ink_at(185) > ink_at(24));
            let bytes = atomic_save::serialize_and_compress_project(&project).unwrap();
            let (loaded, _) = migration::decode_and_migrate(sniff::sniff_project_bytes(&bytes).unwrap()).unwrap();
            let reloaded = render_frame_pixmap(&loaded, 1, true, [0;4]);
            assert_eq!(image.data(), reloaded.data());
            assert_ne!(image.data(), previous_pixels.as_slice());
            previous_pixels = image.data().to_owned();
        }
    }

    #[test]
    fn textured_brushes_preserve_selected_non_black_color_in_export() {
        for preset in [
            KritaBrushPreset::Watercolor,
            KritaBrushPreset::SoftAirbrush,
            KritaBrushPreset::SketchPencil,
            KritaBrushPreset::SoftSketchPencil,
            KritaBrushPreset::GraphitePencil,
        ] {
            let mut project = project_with_solid_dab(1.0);
            project.width = 128;
            project.height = 72;
            let stroke = &mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0];
            stroke.color = [28, 154, 232, 255];
            stroke.opacity = 1.0;
            stroke.base_width = 18.0;
            stroke.brush_preset = preset;
            stroke.points[0].x = 10.0;
            stroke.points[0].y = 36.0;
            stroke.points.push(StrokePoint { x: 118.0, y: 36.0, pressure: 1.0 });

            let rendered = render_frame_pixmap(&project, 1, true, [0; 4]);
            let rgba = pixmap_to_rgba_image(&rendered);
            let colored_pixels: Vec<_> = rgba.pixels()
                .filter(|p| p.0[3] > 20)
                .collect();
            assert!(!colored_pixels.is_empty(), "{preset:?} produced no colored pixels");
            assert!(
                colored_pixels.iter().any(|p|
                    (i16::from(p.0[0]) - 28).abs() <= 2
                    && (i16::from(p.0[1]) - 154).abs() <= 2
                    && (i16::from(p.0[2]) - 232).abs() <= 2),
                "{preset:?} lost the selected RGB color"
            );
        }
    }

    #[test]
    fn watercolor_and_airbrush_export_the_translucent_outer_wash() {
        for preset in [KritaBrushPreset::Watercolor, KritaBrushPreset::SoftAirbrush] {
            let mut project = project_with_solid_dab(1.0);
            let stroke = &mut project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0];
            stroke.brush_preset = preset;
            stroke.points[0].x = 6.0;
            stroke.points.push(StrokePoint { x: 42.0, y: 24.0, pressure: 1.0 });
            let rendered = render_frame_pixmap(&project, 1, true, [0;4]);
            let halo = rendered.pixel(24,33).unwrap().alpha();
            assert!(halo > 0 && halo < rendered.pixel(24,24).unwrap().alpha());
        }
    }

    #[test]
    fn layer_background_composites_and_respects_visibility() {
        let mut p = AniProject::default();
        p.width = 8;
        p.height = 8;
        p.layers[0].background = Some([220, 40, 30, 255]);
        let rgba = pixmap_to_rgba_image(&render_frame_pixmap(&p, 1, true, [0;4]));
        assert_eq!(rgba.get_pixel(0,0).0, [220,40,30,255]);
        p.layers[0].opacity = 0.5;
        let rgba = pixmap_to_rgba_image(&render_frame_pixmap(&p, 1, true, [0;4]));
        assert!((127..=128).contains(&rgba.get_pixel(0,0).0[3]));
        p.layers[0].visible = false;
        let rgba = pixmap_to_rgba_image(&render_frame_pixmap(&p, 1, true, [0;4]));
        assert_eq!(rgba.get_pixel(0,0).0[3], 0);
    }

    #[test]
    fn project_background_color_and_transparency_render_correctly() {
        let mut project = AniProject::default();
        project.width = 12;
        project.height = 12;
        project.background_color = [24, 112, 208, 255];
        let solid = pixmap_to_rgba_image(&render_frame_pixmap(
            &project, 1, false, project.background_color,
        ));
        assert_eq!(solid.get_pixel(6, 6).0, [24, 112, 208, 255]);

        project.background_transparent = true;
        let transparent = pixmap_to_rgba_image(&render_frame_pixmap(
            &project, 1, true, project.background_color,
        ));
        assert_eq!(transparent.get_pixel(6, 6).0[3], 0);
    }

    #[test]
    fn straight_media_rgba_round_trips_without_darkening() {
        let image = RgbaImage::from_raw(2, 1, vec![240, 80, 40, 128, 10, 200, 150, 255]).unwrap();
        let mut pixmap = Pixmap::new(2, 1).unwrap();
        copy_straight_rgba_to_pixmap(&image, &mut pixmap);
        assert_eq!(&pixmap.data()[..4], &[120, 40, 20, 128]);
        let decoded = pixmap_to_rgba_image(&pixmap);
        for (a,b) in decoded.as_raw().iter().zip(image.as_raw()) {
            assert!((i16::from(*a) - i16::from(*b)).abs() <= 1);
        }
    }

    #[test]
    fn held_frames_reuse_render_without_changing_duration() {
        let mut project = project_with_solid_dab(1.0);
        project.total_frames = 12;
        project.layers[0].exposure_end = 12;
        project.layers[0].keyframes.insert(5, crate::project::FrameData::default());
        assert_eq!(export_frame_runs(&project), vec![(1, 4), (5, 8)]);
        project.layers[0].keyframes.get_mut(&1).unwrap().motion_tween = true;
        assert_eq!(export_frame_runs(&project), vec![(1,1),(2,1),(3,1),(4,1),(5,8)]);
        for (start,count) in export_frame_runs(&project) {
            let rendered=render_frame_pixmap(&project,start,true,[0;4]);
            for n in start..start+count {
                assert_eq!(rendered.data(),render_frame_pixmap(&project,n,true,[0;4]).data());
            }
        }
    }

    #[test]
    fn opaque_and_transparent_png_keep_solid_brush_rgb() {
        let project = project_with_solid_dab(1.0);
        for transparent in [false, true] {
            let pixmap = render_frame_pixmap(&project, 1, transparent, [255; 4]);
            let png = pixmap.encode_png().unwrap();
            let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
            assert_eq!(decoded.get_pixel(24,24).0, [240,30,20,255]);
        }
    }

    #[test]
    fn layer_opacity_changes_export_alpha() {
        assert_eq!(center_alpha(&project_with_solid_dab(0.0)), 0);
        assert_eq!(center_alpha(&project_with_solid_dab(1.0)), 255);
        let half = center_alpha(&project_with_solid_dab(0.5));
        assert!((125..=130).contains(&half), "expected about 128, got {half}");
    }

    #[test]
    fn latin_and_arabic_text_export_uses_the_local_font_when_present() {
        if export_text_font().is_none() { return; }
        let mut project = AniProject::default();
        project.width = 200;
        project.height = 120;
        project.layers[0].keyframes.get_mut(&1).unwrap().text_items.push(
            crate::project::TextItem {
                content: "Hello أهلاً".to_owned(),
                x: 12.0, y: 16.0,
                font_size: 32.0, color: [0, 0, 0, 255], rotation_deg: 0.0,
            }
        );
        let rendered = render_frame_pixmap(&project, 1, true, [0,0,0,0]);
        assert!(rendered.data().chunks_exact(4).any(|p| p[3] != 0));
    }

    #[test]
    fn rotated_text_is_present_in_export() {
        if export_text_font().is_none() { return; }
        let mut project = AniProject::default();
        project.width = 180;
        project.height = 180;
        project.layers[0].keyframes.get_mut(&1).unwrap().text_items.push(
            crate::project::TextItem {
                content: "Rotate".into(), x: 70.0, y: 50.0,
                font_size: 28.0, color: [0,0,0,255], rotation_deg: 90.0,
            }
        );
        let rendered = render_frame_pixmap(&project, 1, true, [0,0,0,0]);
        assert!(rendered.data().chunks_exact(4).any(|p| p[3] != 0));
    }

    #[test]
    fn overlapping_strokes_do_not_square_layer_opacity() {
        let mut project = project_with_solid_dab(0.5);
        let duplicate = project.layers[0].keyframes[&1].strokes[0].clone();
        project.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(duplicate);
        let alpha = center_alpha(&project);
        assert!((125..=130).contains(&alpha), "unexpected accumulated layer alpha: {alpha}");
    }

    #[test]
    fn hidden_and_guide_layers_do_not_export() {
        let mut project = project_with_solid_dab(1.0);
        project.layers[0].visible = false;
        assert_eq!(center_alpha(&project), 0);
        project.layers[0].visible = true;
        project.layers[0].is_guide = true;
        assert_eq!(center_alpha(&project), 0);
    }
}

#[cfg(test)]
mod encoder_tests {
    use super::*;
    #[test]
    fn png_preserves_straight_alpha_and_color(){
        let file=std::env::temp_dir().join(format!("stick-{}-rgba.png",std::process::id()));
        let data=[255,50,12,128,9,10,11,255];
        write_png(&file,2,1,&data,&ExportProgress::default()).unwrap();
        assert_eq!(image::open(&file).unwrap().into_rgba8().as_raw(),&data);
        fs::remove_file(file).unwrap();
    }
    #[test]
    fn lossless_native_webp_preserves_every_rgba_byte(){
        let input=image::RgbaImage::from_fn(101,79,|x,y|image::Rgba([x as u8,y as u8,233,(x*y) as u8]));
        let cancel=std::sync::atomic::AtomicBool::new(false);
        let bytes=native_webp::encode(&input,&cancel).unwrap();
        let decoded=image::load_from_memory_with_format(&bytes,ImageFormat::WebP).unwrap().into_rgba8();
        assert_eq!(decoded,input);
        assert!(native_webp::encode(&image::RgbaImage::new(16384,1),&cancel).is_none());
        cancel.store(true,std::sync::atomic::Ordering::Release);
        assert!(native_webp::encode(&input,&cancel).is_none());
    }
    #[test]
    fn installed_ffmpeg_exports_and_cancels_in_flight(){
        if find_ffmpeg_executable().is_none(){return;}
        let file=std::env::temp_dir().join(format!("stick-{}-stream.mp4",std::process::id()));
        let mut doc=AniProject{width:320,height:180,total_frames:12,..Default::default()};
        Job::Video(VideoExportFormat::Mp4).run(&doc,&file,&ExportProgress::default()).unwrap();
        let old=fs::read(&file).unwrap();assert_eq!(&old[4..8],b"ftyp");
        let atom=|name:&[u8]|old.windows(4).position(|id|id==name).unwrap();
        assert!(atom(b"moov")<atom(b"mdat"));
        doc.total_frames=19000;
        let progress=ExportProgress::default();
        std::thread::scope(|scope|{
            let work=scope.spawn(||Job::Video(VideoExportFormat::Mp4).run(&doc,&file,&progress));
            let start=std::time::Instant::now();
            while progress.frames.load(std::sync::atomic::Ordering::Relaxed)<3 && !work.is_finished() && start.elapsed().as_secs()<15 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let cancelled=std::time::Instant::now();
            progress.cancel.store(true,std::sync::atomic::Ordering::Release);
            assert!(work.join().unwrap().is_err());
            eprintln!("Stopping active video export took {:?}",cancelled.elapsed());
            assert!(cancelled.elapsed().as_secs()<5);
        });
        assert_eq!(fs::read(&file).unwrap(),old);
        fs::remove_file(file).unwrap();
    }
}
