use crate::project::{AniProject, BrushTipShape};
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Frame, ImageFormat, RgbaImage};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::thread;
use std::process::{Child, Command, ExitStatus, Stdio};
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

const MAX_FFMPEG_ARCHIVE_BYTES: usize = 180 * 1024 * 1024;
const MAX_FFMPEG_STDERR_CAPTURE_BYTES: usize = 256 * 1024;
const FFMPEG_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const FFMPEG_FRAME_EXTRACT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const FFMPEG_EXPORT_FINALIZE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_FFMPEG_EXE_BYTES: u64 = 350 * 1024 * 1024;
const MAX_FFMPEG_ZIP_ENTRIES: usize = 20_000;

fn hide_ffmpeg_console(command:&mut Command){
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = command;
}

// Retain only a bounded diagnostic prefix while continuing to drain the pipe.
// Stopping at the cap could block FFmpeg once the OS pipe fills.
fn read_capped_and_drain<R:Read>(mut reader:R,limit:usize)->Vec<u8>{
    let mut retained=Vec::with_capacity(limit.min(64*1024));
    let mut buffer=[0u8;8192];
    loop{
        match reader.read(&mut buffer){
            Ok(0)|Err(_)=>break,
            Ok(read)=>{
                let remaining=limit.saturating_sub(retained.len());
                if remaining>0{retained.extend_from_slice(&buffer[..read.min(remaining)]);}
            }
        }
    }
    retained
}

fn wait_child_with_timeout(child:&mut Child,timeout:Duration,label:&str)->Result<ExitStatus,String>{
    let deadline=Instant::now()+timeout;
    loop{
        match child.try_wait(){
            Ok(Some(status))=>return Ok(status),
            Ok(None) if Instant::now()<deadline=>thread::sleep(Duration::from_millis(50)),
            Ok(None)=>{
                let _=child.kill();
                let _=child.wait();
                return Err(format!("{label} exceeded its time limit."));
            }
            Err(error)=>{
                let _=child.kill();
                let _=child.wait();
                return Err(format!("{label} could not be monitored: {error}"));
            }
        }
    }
}

fn ffmpeg_on_path_responds()->bool{
    let mut command=Command::new("ffmpeg");
    command.arg("-version").stdout(Stdio::null()).stderr(Stdio::null());
    hide_ffmpeg_console(&mut command);
    let Ok(mut child)=command.spawn() else{return false;};
    let deadline=Instant::now()+FFMPEG_VERSION_PROBE_TIMEOUT;
    loop{
        match child.try_wait(){
            Ok(Some(status))=>return status.success(),
            Ok(None) if Instant::now()<deadline=>thread::sleep(Duration::from_millis(40)),
            _=>{
                let _=child.kill();
                let _=child.wait();
                return false;
            }
        }
    }
}

fn parse_sha256_checksum(text: &str) -> Option<[u8; 32]> {
    let token = text.split_whitespace().next()?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (i, pair) in token.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(pair).ok()?;
        digest[i] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(digest)
}

fn is_valid_pe_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let offset = u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
    bytes.get(offset..offset.saturating_add(4)) == Some(&b"PE\0\0"[..])
}

fn is_valid_pe_file(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else { return false };
    let mut header = [0u8; 4096];
    let Ok(read) = file.read(&mut header) else { return false };
    is_valid_pe_bytes(&header[..read])
}

pub fn find_ffmpeg_executable() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let local_ffmpeg = exe.with_file_name("ffmpeg.exe");
        if is_valid_pe_file(&local_ffmpeg) {
            return Some(local_ffmpeg);
        }
    }
    if ffmpeg_on_path_responds() {
        return Some(PathBuf::from("ffmpeg"));
    }
    let common_paths = [
        r"C:\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files (x86)\ffmpeg\bin\ffmpeg.exe",
    ];
    for p in common_paths {
        let path = PathBuf::from(p);
        if is_valid_pe_file(&path) {
            return Some(path);
        }
    }
    None
}

pub fn ensure_ffmpeg_installed(target_dir: &Path) -> Result<PathBuf, String> {
    if let Some(existing) = find_ffmpeg_executable() {
        return Ok(existing);
    }
    let target_exe = target_dir.join("ffmpeg.exe");
    if target_exe.exists() {
        return if is_valid_pe_file(&target_exe) {
            Ok(target_exe)
        } else {
            Err("The existing ffmpeg.exe failed Windows PE validation. Move it aside and retry.".into())
        };
    }

    const ARCHIVE_URL: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
    const CHECKSUM_URL: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256";

    let checksum_response = ureq::get(CHECKSUM_URL)
        .set("User-Agent", "Stick-Studio")
        .timeout(Duration::from_secs(30))
        .call()
        .map_err(|e| format!("تعذر جلب بصمة FFmpeg الرسمية: {e}"))?;
    let mut checksum_text = String::new();
    checksum_response.into_reader().take(1024)
        .read_to_string(&mut checksum_text)
        .map_err(|e| format!("تعذر قراءة بصمة FFmpeg: {e}"))?;
    let expected_digest = parse_sha256_checksum(&checksum_text)
        .ok_or("The FFmpeg provider returned an invalid SHA-256 checksum.")?;

    let response = ureq::get(ARCHIVE_URL)
        .set("User-Agent", "Stick-Studio")
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|e| format!("فشل الاتصال لتحميل FFmpeg: {e}"))?;
    let mut zip_bytes = Vec::new();
    response.into_reader()
        .take(MAX_FFMPEG_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut zip_bytes)
        .map_err(|e| format!("خطأ أثناء تحميل FFmpeg: {e}"))?;
    if zip_bytes.len() > MAX_FFMPEG_ARCHIVE_BYTES {
        return Err("FFmpeg archive exceeds the 180 MiB download limit.".into());
    }

    let actual_digest = Sha256::digest(&zip_bytes);
    if actual_digest[..] != expected_digest[..] {
        return Err("FFmpeg archive SHA-256 verification failed; the download was rejected.".into());
    }

    let cursor = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| format!("فشل فتح أرشيف FFmpeg: {e}"))?;
    if archive.len() > MAX_FFMPEG_ZIP_ENTRIES {
        return Err("FFmpeg archive contains too many entries.".into());
    }

    for index in 0..archive.len() {
        let Ok(file) = archive.by_index(index) else { continue };
        let normalized_name = file.name().replace('\\', "/");
        let components: Vec<&str> = normalized_name.split('/').collect();
        if components.len() < 2
            || components[components.len() - 2] != "bin"
            || components.last().copied() != Some("ffmpeg.exe")
        {
            continue;
        }
        let expected_size = file.size();
        if expected_size == 0 || expected_size > MAX_FFMPEG_EXE_BYTES {
            return Err("The FFmpeg executable entry exceeds the safe extraction limit.".into());
        }
        let mut exe_bytes = Vec::with_capacity(expected_size.min(32 * 1024 * 1024) as usize);
        file.take(MAX_FFMPEG_EXE_BYTES + 1)
            .read_to_end(&mut exe_bytes)
            .map_err(|e| format!("تعذر فك ملف FFmpeg التنفيذي: {e}"))?;
        if exe_bytes.len() as u64 != expected_size || exe_bytes.len() as u64 > MAX_FFMPEG_EXE_BYTES {
            return Err("The extracted FFmpeg executable has an unexpected size.".into());
        }
        if !is_valid_pe_bytes(&exe_bytes) {
            return Err("The extracted FFmpeg file is not a valid Windows PE executable.".into());
        }

        fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos();
        let temp_path = target_dir.join(format!(".ffmpeg-{}-{nonce}.tmp", std::process::id()));
        let write_result = (|| -> Result<(), String> {
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|e| format!("تعذر إنشاء ملف FFmpeg المؤقت: {e}"))?;
            output.write_all(&exe_bytes).map_err(|e| e.to_string())?;
            output.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }

        if target_exe.exists() {
            let _ = fs::remove_file(&temp_path);
            if is_valid_pe_file(&target_exe) {
                return Ok(target_exe);
            }
            return Err("A conflicting ffmpeg.exe appeared and failed PE validation.".into());
        }
        if let Err(error) = fs::rename(&temp_path, &target_exe) {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("تعذر تثبيت FFmpeg بعد التحقق: {error}"));
        }
        return Ok(target_exe);
    }

    Err("لم يتم العثور على ffmpeg.exe داخل حزمة FFmpeg الموثقة.".into())
}
pub fn render_frame_pixmap(project: &AniProject, frame_idx: usize, transparent_bg: bool, bg_rgba: [u8; 4]) -> Pixmap {
    // A late invalid compressed tile or allocation failure must never
    // leave a partially composed layer in the returned frame.
    render_frame_pixmap_impl(project,frame_idx,transparent_bg,bg_rgba,true)
        .or_else(||render_frame_pixmap_impl(project,frame_idx,transparent_bg,bg_rgba,false))
        .expect("Canvas dimensions already checked")
}
fn render_frame_pixmap_impl(project:&AniProject,frame_idx:usize,transparent_bg:bool,bg_rgba:[u8;4],banded:bool)->Option<Pixmap>{
    render_filtered_frame(project,frame_idx,transparent_bg,bg_rgba,banded,&|_|true)
}

/// Read-only subset, with the same composition as export and no project clone.
pub(crate) fn render_reference_frame(project:&AniProject,frame_idx:usize,
    include:&impl Fn(usize)->bool)->Option<Pixmap>{
    render_filtered_frame(project,frame_idx,project.background_transparent,project.background_color,true,include)
        .or_else(||render_filtered_frame(project,frame_idx,project.background_transparent,project.background_color,false,include))
}
fn render_filtered_frame(project:&AniProject,frame_idx:usize,transparent_bg:bool,bg_rgba:[u8;4],
    banded:bool,include:&impl Fn(usize)->bool)->Option<Pixmap>{
    let w = project.width.max(1);
    let h = project.height.max(1);
    let mut pixmap = Pixmap::new(w, h)?;

    if !transparent_bg {
        pixmap.fill(Color::from_rgba8(bg_rgba[0], bg_rgba[1], bg_rgba[2], 255));
    }

    // Composite every layer only once with its opacity. This ensures that
    // overlapping strokes in a layer are not individually dimmed again.
    for (index,layer) in project.layers.iter().enumerate().rev() {
        if !include(index) || !layer.visible || layer.is_guide {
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
        // Large eligible raster groups use a bounded full-width band
        // instead of a second canvas-sized Pixmap. Other artwork retains
        // the original renderer and group-opacity behavior.
        if banded&&layer_alpha<1.&&u64::from(w)*u64::from(h)>4*1024*1024&&
            layer.background.is_none()&&layer.effect==crate::project::LayerEffectPreset::None&&
            fd.media_items.is_empty()&&fd.text_items.is_empty()&&fd.symbol_instances.is_empty()&&
            !fd.motion_tween&&fd.tween_mode==crate::project::TweenMode::None{
            if let Some(group)=crate::raster_patch::BandedRasterGroup::prepare(&fd.strokes,w,h){
                group.composite(&mut pixmap,layer_alpha).ok()?;
                continue;
            }
        }
        // Fully opaque layers draw directly; other translucent groups
        // use the original full-size intermediate.
        let mut layer_buffer = if layer_alpha<1.{Some(Pixmap::new(w,h)?)}else{None};
        let layer_pixmap = layer_buffer.as_mut().unwrap_or(&mut pixmap);

        render_layer_contents(project, layer, &fd, frame_idx, layer_pixmap);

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
    Some(pixmap)
}

// Shared layer rasterization for export and the editor's group-opacity preview.
fn render_layer_contents(
    project: &AniProject,
    layer: &crate::project::Layer,
    fd: &crate::project::FrameData,
    frame_idx: usize,
    layer_pixmap: &mut Pixmap,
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
        if let Ok(img) = image::open(&m.path) {
            if let Some(sub_pix) = prepare_export_media_pixmap(img,m,layer.effect) {
                let transform=export_media_transform(m,sub_pix.width(),sub_pix.height());
                layer_pixmap.draw_pixmap(
                    0,
                    0,
                    sub_pix.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    transform,
                    None,
                );
            }
        }
    }

    for s in &fd.strokes {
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
        if layer.effect == crate::project::LayerEffectPreset::None {
            draw_export_text(layer_pixmap, item);
        } else {
            let mut effected = item.clone();
            effected.color = layer.effect.apply_rgba(effected.color);
            draw_export_text(layer_pixmap, &effected);
        }
    }

    for inst in &fd.symbol_instances {
        if let Some(sym) = project.library_symbols.get(&inst.symbol_name) {
            let sym_strokes = project.evaluate_symbol_strokes(sym, frame_idx);
            let ts = Transform::from_translate(-inst.anchor_offset_x, -inst.anchor_offset_y)
                .post_scale(inst.scale, inst.scale)
                .post_rotate(inst.rotation_deg)
                .post_translate(inst.x + inst.anchor_offset_x, inst.y + inst.anchor_offset_y);
            for s in sym_strokes {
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

// Shared media resize, tint, premultiplication and transform semantics.
// The bounded reference path validates source and destination separately.
fn prepare_export_media_pixmap(img:image::DynamicImage,m:&crate::project::MediaItem,
    effect:crate::project::LayerEffectPreset)->Option<Pixmap>{
    let mut resized=img.resize_exact(m.width.max(1.) as u32,m.height.max(1.) as u32,
        image::imageops::FilterType::Triangle).to_rgba8();
    if effect!=crate::project::LayerEffectPreset::None{
        for pixel in resized.pixels_mut(){pixel.0=effect.apply_rgba(pixel.0);}
    }
    let mut pix=Pixmap::new(resized.width(),resized.height())?;
    copy_straight_rgba_to_pixmap(&resized,&mut pix);
    Some(pix)
}
fn export_media_transform(m:&crate::project::MediaItem,w:u32,h:u32)->Transform{
    Transform::from_translate(-(w as f32)*0.5,-(h as f32)*0.5)
        .post_scale(if m.flip_h{-1.}else{1.},if m.flip_v{-1.}else{1.})
        .post_rotate(m.rotation_deg)
        .post_translate(m.x+m.width*0.5,m.y+m.height*0.5)
}

/// A single-operation immutable media snapshot, not a new project format.
pub(crate) struct ReferenceMedia{pix:Pixmap,transform:Transform,rect:(i64,i64,i64,i64)}
pub(crate) struct ReferenceMediaBudget{remaining_bytes:u64,remaining_source:u64,remaining_target:u64}
impl Default for ReferenceMediaBudget{
    fn default()->Self{Self{remaining_bytes:32*1024*1024,remaining_source:32*1024*1024,remaining_target:4*1024*1024}}
}
impl ReferenceMedia{
    pub(crate) fn prepare(m:&crate::project::MediaItem,effect:crate::project::LayerEffectPreset,
        budget:&mut ReferenceMediaBudget)->Result<Self,String>{
        if m.rotation_deg!=0.||[m.x,m.y,m.width,m.height].iter().any(|v|!v.is_finite()||v.fract()!=0.||v.abs()>32768.)||
            m.width<1.||m.height<1.||m.width>8192.||m.height>8192.{
            return Err("Reference media requires bounded integer-aligned unrotated geometry".into());
        }
        let target=u64::from(m.width as u32)*u64::from(m.height as u32);
        if target>budget.remaining_target{return Err("Reference media target pixel budget exceeded".into());}
        let format=ImageFormat::from_path(&m.path).map_err(|_|"Unsupported reference media format")?;
        if !matches!(format,ImageFormat::Png|ImageFormat::Jpeg){return Err("Reference media supports PNG and JPEG only".into());}
        let mut file=fs::File::open(&m.path).map_err(|_|"Reference media file is unavailable")?;
        let metadata=file.metadata().map_err(|_|"Could not inspect reference media")?;
        let limit=budget.remaining_bytes.min(16*1024*1024);
        if !metadata.is_file()||metadata.len()==0||metadata.len()>limit{return Err("Reference media file budget exceeded".into());}
        // Read a bounded snapshot; header inspection and decode use the
        // same bytes even if the original file changes during selection.
        let mut bytes=Vec::new();
        (&mut file).take(limit+1).read_to_end(&mut bytes).map_err(|_|"Could not read reference media")?;
        if bytes.is_empty()||bytes.len() as u64>limit{return Err("Reference media file budget exceeded".into());}
        let (sw,sh)=image::ImageReader::with_format(Cursor::new(bytes.as_slice()),format)
            .into_dimensions().map_err(|_|"Invalid reference media header")?;
        let source=u64::from(sw)*u64::from(sh);
        if sw==0||sh==0||sw>8192||sh>8192||source>8*1024*1024||source>budget.remaining_source{
            return Err("Reference media source pixel budget exceeded".into());
        }
        let mut reader=image::ImageReader::with_format(Cursor::new(bytes.as_slice()),format);
        let mut limits=image::Limits::default();
        limits.max_image_width=Some(8192);limits.max_image_height=Some(8192);
        limits.max_alloc=Some(128*1024*1024);
        reader.limits(limits);
        let img=reader.decode().map_err(|_|"Could not decode bounded reference media")?;
        if (img.width(),img.height())!=(sw,sh){return Err("Reference media dimensions changed".into());}
        let pix=prepare_export_media_pixmap(img,m,effect).ok_or("Could not allocate reference media")?;
        let transform=export_media_transform(m,pix.width(),pix.height());
        let rect=(m.x as i64,m.y as i64,m.x as i64+i64::from(pix.width()),m.y as i64+i64::from(pix.height()));
        budget.remaining_bytes-=bytes.len() as u64;
        budget.remaining_source-=source;
        budget.remaining_target-=target;
        Ok(Self{pix,transform,rect})
    }
    pub(crate) fn draw_rows(&self,dst:&mut Pixmap,top:u32,work:&mut u64,limit:u64)->Result<(),String>{
        let (l,t,r,b)=self.rect;
        let width=(r.min(i64::from(dst.width()))-l.max(0)).max(0) as u64;
        let height=(b.min(i64::from(top)+i64::from(dst.height()))-t.max(i64::from(top))).max(0) as u64;
        let cells=width*height;
        *work=work.saturating_add(cells).saturating_add(1);
        if *work>limit{return Err("Reference media replay budget exceeded".into());}
        if cells>0{
            dst.draw_pixmap(0,0,self.pix.as_ref(),&tiny_skia::PixmapPaint::default(),
                self.transform.post_translate(0.,-(top as f32)),None);
        }
        Ok(())
    }
}

pub(crate) fn render_layer_rgba(
    project: &AniProject,
    layer: &crate::project::Layer,
    fd: &crate::project::FrameData,
    frame_idx: usize,
) -> Option<RgbaImage> {
    let mut pixmap = Pixmap::new(project.width.max(1), project.height.max(1))?;
    render_layer_contents(project, layer, fd, frame_idx, &mut pixmap);
    Some(pixmap_to_rgba_image(&pixmap))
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

fn draw_export_text_unrotated(pixmap: &mut Pixmap, item: &crate::project::TextItem) {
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
    for glyph in layout.glyphs() {
        let (metrics, bitmap) = font.rasterize_config(glyph.key);
        blend_export_glyph(pixmap,0,(glyph.x.floor() as i32,glyph.y.floor() as i32),
            (metrics.width,metrics.height),&bitmap,item.color);
    }
}

// Keep absolute glyph layout and identical source-over rounding for both
// full exports and cropped reference strips. Never shift fontdue layout
// itself: fractional positions and Arabic shaping must remain unchanged.
fn blend_export_glyph(pixmap:&mut Pixmap,top:u32,origin:(i32,i32),size:(usize,usize),bitmap:&[u8],color:[u8;4]){
    let (width,height)=(pixmap.width() as i64,pixmap.height() as i64);
    let (gw,gh)=size;
    let (ox,oy)=(i64::from(origin.0),i64::from(origin.1)-i64::from(top));
    let a=(-oy).clamp(0,gh as i64) as usize;
    let b=(height-oy).clamp(0,gh as i64) as usize;
    let l=(-ox).clamp(0,gw as i64) as usize;
    let r=(width-ox).clamp(0,gw as i64) as usize;
    let bytes=pixmap.data_mut();
    for y in a..b{for x in l..r{
        let coverage=bitmap[y*gw+x] as f32/255.0;
        let src_alpha=coverage*(color[3] as f32/255.0);
        if src_alpha<=0.0{continue;}
        let target=(((oy+y as i64)*width+ox+x as i64)*4) as usize;
        let retain=1.0-src_alpha;
        for channel in 0..3{
            bytes[target+channel]=(color[channel] as f32*src_alpha+
                bytes[target+channel] as f32*retain).round().clamp(0.0,255.0) as u8;
        }
        bytes[target+3]=(255.0*src_alpha+bytes[target+3] as f32*retain).round().clamp(0.0,255.0) as u8;
    }}
}
struct ReferenceGlyph{origin:(i32,i32),size:(usize,usize),bitmap:Vec<u8>}
pub(crate) struct ReferenceText{glyphs:Vec<ReferenceGlyph>,color:[u8;4]}
impl ReferenceText{
    // Layout and rasterize once, then sample the immutable glyph masks
    // in authored order on every pass. No canvas-sized text surface.
    pub(crate) fn prepare(item:&crate::project::TextItem,remaining:&mut u64)->Result<Self,String>{
        if item.content.len()>4096||!item.x.is_finite()||!item.y.is_finite()||
            item.x.abs()>32768.||item.y.abs()>32768.||!item.font_size.is_finite()||
            !item.rotation_deg.is_finite()||item.rotation_deg.abs()>=0.001{
            return Err("Unsupported or oversized reference text".into());
        }
        let mut result=Self{glyphs:Vec::new(),color:item.color};
        if item.content.trim().is_empty()||item.color[3]==0{return Ok(result);}
        let font=export_text_font().ok_or("Reference text requires the export font")?;
        use fontdue::layout::{CoordinateSystem,Layout,LayoutSettings,TextStyle};
        let shaped=crate::fix_ar(&item.content);
        let mut layout=Layout::new(CoordinateSystem::PositiveYDown);
        layout.reset(&LayoutSettings{x:item.x,y:item.y,..LayoutSettings::default()});
        layout.append(&[font],&TextStyle::new(&shaped,item.font_size.clamp(4.0,512.0),0));
        if layout.glyphs().len()>4096{return Err("Reference glyph count exceeded".into());}
        for glyph in layout.glyphs(){
            let cells=(glyph.width as u64).saturating_mul(glyph.height as u64);
            if cells>*remaining{return Err("Reference glyph bitmap budget exceeded".into());}
            let (metrics,bitmap)=font.rasterize_config(glyph.key);
            if bitmap.len() as u64!=cells||metrics.width!=glyph.width||metrics.height!=glyph.height{
                return Err("Reference glyph dimensions differ".into());
            }
            *remaining-=cells;
            result.glyphs.push(ReferenceGlyph{origin:(glyph.x.floor() as i32,glyph.y.floor() as i32),
                size:(metrics.width,metrics.height),bitmap});
        }
        Ok(result)
    }
    pub(crate) fn draw_rows(&self,dst:&mut Pixmap,top:u32,work:&mut u64,limit:u64)->Result<(),String>{
        let bottom=i64::from(top)+i64::from(dst.height());
        for glyph in &self.glyphs{
            let a=i64::from(glyph.origin.1).max(i64::from(top));
            let b=(i64::from(glyph.origin.1)+glyph.size.1 as i64).min(bottom);
            let cells=(b-a).max(0) as u64*(glyph.size.0 as u64);
            *work=work.saturating_add(cells).saturating_add(1);
            if *work>limit{return Err("Reference text replay budget exceeded".into());}
            if cells>0{blend_export_glyph(dst,top,glyph.origin,glyph.size,&glyph.bitmap,self.color);}
        }
        Ok(())
    }
}

fn draw_export_text(pixmap: &mut Pixmap, item: &crate::project::TextItem) {
    let angle = if item.rotation_deg.is_finite() { item.rotation_deg } else { 0.0 };
    if angle.abs() < 0.001 {
        draw_export_text_unrotated(pixmap, item);
        return;
    }
    let Some(mut temp) = Pixmap::new(pixmap.width(), pixmap.height()) else { return };
    draw_export_text_unrotated(&mut temp, item);
    let transform = Transform::from_translate(-item.x, -item.y)
        .post_rotate(angle)
        .post_translate(item.x, item.y);
    pixmap.draw_pixmap(0, 0, temp.as_ref(), &tiny_skia::PixmapPaint::default(), transform, None);
}

#[cfg(test)]
mod reference_text_tests{
    use super::*;

    #[test]
    fn prepared_media_matches_export_and_survives_source_removal(){
        use crate::project::{MediaItem,MediaType,LayerEffectPreset};
        let root=std::env::temp_dir().join(format!("stick-reference-media-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&root).unwrap();
        let path=root.join("reference.png");
        let mut source=RgbaImage::new(31,23);
        for (x,y,p) in source.enumerate_pixels_mut(){
            *p=image::Rgba([(x*7) as u8,(y*11) as u8,180,((x+y)*4) as u8]);
        }
        source.save(&path).unwrap();
        let item=MediaItem{path:path.to_string_lossy().into_owned(),media_type:MediaType::Image,
            x:-5.,y:239.,width:95.,height:43.,rotation_deg:0.,flip_h:true,flip_v:true};
        let (w,h)=(129,519);
        let mut project=AniProject::default();
        project.width=w;project.height=h;project.background_transparent=false;project.background_color=[40,50,60,255];
        let layer=&mut project.layers[0];layer.opacity=0.63;layer.effect=LayerEffectPreset::Cool;
        layer.background=Some([90,40,120,125]);
        let frame=layer.keyframes.entry(1).or_default();
        frame.media_items.push(item.clone());
        let mut second=item.clone();second.x=25.;second.y=251.;second.flip_h=false;
        frame.media_items.push(second);
        let mut patch=Pixmap::new(10,7).unwrap();patch.fill(Color::from_rgba8(20,150,210,180));
        frame.strokes.push(crate::raster_patch::from_pixmap_tiled(&patch,(35,255)).unwrap());
        let full=render_reference_frame(&project,1,&|_|true).unwrap();
        let layer=&project.layers[0];let frame=&layer.keyframes[&1];
        let mut reference=crate::raster_patch::BandedColorReference::prepare_content(
            [(frame.media_items.as_slice(),frame.strokes.as_slice(),frame.text_items.as_slice(),layer.opacity,layer.background,layer.effect)],
            w,h,Some(project.background_color)).unwrap();
        let mut invalid=item.clone();invalid.rotation_deg=5.;
        assert!(ReferenceMedia::prepare(&invalid,LayerEffectPreset::None,&mut ReferenceMediaBudget::default()).is_err());
        invalid.rotation_deg=0.;invalid.width=8192.;invalid.height=8192.;
        assert!(ReferenceMedia::prepare(&invalid,LayerEffectPreset::None,&mut ReferenceMediaBudget::default()).is_err());
        let mut tiny=ReferenceMediaBudget{remaining_bytes:1,..Default::default()};
        assert!(ReferenceMedia::prepare(&item,LayerEffectPreset::None,&mut tiny).is_err());
        fs::remove_dir_all(&root).unwrap();
        assert!(ReferenceMedia::prepare(&item,LayerEffectPreset::None,&mut ReferenceMediaBudget::default()).is_err());
        for (a,b) in [(0,256),(256,512),(512,h),(255,513),(256,257)]{
            let strip=reference.render_rows(a,b).unwrap();
            for (i,(actual,want)) in strip.data().chunks_exact(4).zip(full.data()[(a*w*4) as usize..(b*w*4) as usize].chunks_exact(4)).enumerate(){
                assert_eq!(actual,want,"media pixel {},{}",i%w as usize,a as usize+i/w as usize);
            }
        }
    }
    #[test]
    fn prepared_text_matches_export_across_strips_and_preserves_effect_order(){
        let (w,h)=(321,519);
        let mut project=AniProject::default();
        project.width=w;project.height=h;project.background_transparent=false;
        project.background_color=[40,50,60,255];
        let layer=&mut project.layers[0];
        layer.opacity=0.73;layer.effect=crate::project::LayerEffectPreset::Monochrome;
        layer.background=Some([90,40,120,125]);
        let frame=layer.keyframes.entry(1).or_default();
        let mut p=Pixmap::new(180,28).unwrap();p.fill(Color::from_rgba8(10,190,60,180));
        frame.strokes.push(crate::raster_patch::from_pixmap_tiled(&p,(40,246)).unwrap());
        let mut vector=frame.strokes[0].clone();vector.brush_texture_id=None;vector.is_vector=true;
        vector.color=[0,0,255,255];vector.base_width=4.;
        vector.points=vec![crate::project::StrokePoint{x:25.,y:251.,pressure:1.,pen:None},crate::project::StrokePoint{x:290.,y:251.,pressure:1.,pen:None}];
        frame.strokes.push(vector);
        if export_text_font().is_some(){
            frame.text_items.push(crate::project::TextItem{content:"Stick نص".into(),x:50.25,y:235.5,font_size:42.,color:[250,110,20,190],rotation_deg:0.});
            frame.text_items.push(crate::project::TextItem{content:"Overlap".into(),x:80.5,y:249.25,font_size:28.,color:[20,180,240,210],rotation_deg:0.});
        }
        let full=render_reference_frame(&project,1,&|_|true).unwrap();
        let layer=&project.layers[0];let frame=&layer.keyframes[&1];
        let mut reference=crate::raster_patch::BandedColorReference::prepare_content(
            [(frame.media_items.as_slice(),frame.strokes.as_slice(),frame.text_items.as_slice(),layer.opacity,layer.background,layer.effect)],w,h,Some(project.background_color)).unwrap();
        for (a,b) in [(0,256),(256,512),(512,h),(255,513),(256,257)]{
            let strip=reference.render_rows(a,b).unwrap();
            for (i,(actual,want)) in strip.data().chunks_exact(4).zip(full.data()[(a*w*4) as usize..(b*w*4) as usize].chunks_exact(4)).enumerate(){
                assert_eq!(actual,want,"mixed text pixel {},{}",i%w as usize,a as usize+i/w as usize);
            }
        }
        let mut bad=crate::project::TextItem{content:"A".into(),x:0.,y:0.,font_size:32.,color:[0,0,0,255],rotation_deg:45.};
        assert!(ReferenceText::prepare(&bad,&mut 4096).is_err());
        bad.rotation_deg=0.;bad.content="x".repeat(4097);
        assert!(ReferenceText::prepare(&bad,&mut 4096).is_err());
        if export_text_font().is_some(){
            bad.content="A".into();
            assert!(ReferenceText::prepare(&bad,&mut 0).is_err());
        }
    }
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
    let Some(first) = s.points.first() else { return };
    let alpha = (s.color[3] as f32 * s.opacity.clamp(0.0,1.0)) as u8;
    let mut paint = Paint::default();
    paint.anti_alias = true;
    if let Some(fc) = s.fill_color.filter(|_| s.points.len() >= 3) {
        paint.set_color_rgba8(fc[0], fc[1], fc[2], (fc[3] as f32 * s.opacity.clamp(0.0,1.0)) as u8);
        fill_skia_stroke_region(pixmap,s,&paint,ts);
    }
    if alpha == 0 { return; }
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
    for (src, dst) in image.as_raw().chunks_exact(4).zip(pixmap.data_mut().chunks_exact_mut(4)) {
        let alpha = u16::from(src[3]);
        for c in 0..3 {
            dst[c] = ((u16::from(src[c]) * alpha + 127) / 255) as u8;
        }
        dst[3] = src[3];
    }
}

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

pub fn export_single_image_format(
    project: &AniProject,
    frame_idx: usize,
    out_path: &Path,
    format: ImageExportFormat,
    bg_rgba: [u8; 4],
) -> Result<(), String> {
    crate::persistence::validate_project_bounds(project)?;
    let pixmap = render_frame_pixmap(project, frame_idx, format.is_transparent(), bg_rgba);
    if matches!(format, ImageExportFormat::PngTransparent | ImageExportFormat::PngSolid) {
        // tiny-skia writes PNG using straight RGBA (including transparent pixels).
        return pixmap.save_png(out_path).map_err(|e| e.to_string());
    }
    let img_buf = pixmap_to_rgba_image(&pixmap);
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

pub fn export_transparent_png_sequence(project: &AniProject, folder: &Path) -> Result<usize, String> {
    crate::persistence::validate_project_bounds(project)?;
    fs::create_dir_all(folder).map_err(|e| format!("Failed to create folder: {}", e))?;
    let total = project.total_frames.max(1);
    let batch_size = export_batch_size(project);
    for start in (1..=total).step_by(batch_size) {
        let end = start.saturating_add(batch_size - 1).min(total);
        (start..=end).into_par_iter().try_for_each(|f| {
            let pixmap = render_frame_pixmap(project, f, true, [255, 255, 255, 255]);
            let file_path = folder.join(format!("stick_frame_{:04}.png", f));
            pixmap.save_png(&file_path).map_err(|e| format!("PNG save error: {}", e))
        })?;
    }

    Ok(total)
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

pub fn export_sprite_sheet(project: &AniProject, out_path: &Path) -> Result<usize, String> {
    crate::persistence::validate_project_bounds(project)?;
    let total = project.total_frames.max(1);
    let fw = project.width;
    let (width, height) = sprite_sheet_dimensions(fw, project.height, total)?;
    let mut sheet = RgbaImage::new(width, height);
    for f in 1..=total {
        let pix = render_frame_pixmap(project, f, project.background_transparent, project.background_color);
        let frame = pixmap_to_rgba_image(&pix);
        image::imageops::replace(&mut sheet, &frame, (f as i64 - 1) * i64::from(fw), 0);
    }
    sheet.save_with_format(out_path, ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(total)
}

pub fn export_lottie_json(project: &AniProject, out_path: &Path) -> Result<(), String> {
    let total = project.total_frames.max(1);
    let fps = project.fps.max(1);
    let mut layers_json = Vec::new();

    for (l_idx, layer) in project.layers.iter().enumerate() {
        if !layer.visible || layer.is_guide {
            continue;
        }
        let fd = project.evaluate_layer_at_frame(layer, 1);
        let mut shapes = Vec::new();
        for s in &fd.strokes {
            if crate::raster_patch::is_patch(s) {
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

// A held drawing only needs to be rendered once. Be conservative for projects
// with motion/shape tweens or nested animated symbols: render each frame.
fn export_frame_runs(project: &AniProject) -> Vec<(usize, usize)> {
    let total = project.total_frames.max(1);
    let dynamic = project.library_symbols.values().any(|s| !s.nested_keyframes.is_empty())
        || project.layers.iter().filter(|l| l.visible && !l.is_guide).any(|l| {
            l.keyframes.values().any(|f| f.motion_tween || f.tween_mode != crate::project::TweenMode::None)
        });
    if dynamic {
        return (1..=total).map(|frame| (frame, 1)).collect();
    }
    let mut starts = std::collections::BTreeSet::new();
    starts.insert(1);
    for layer in project.layers.iter().filter(|l| l.visible && !l.is_guide) {
        starts.extend(layer.keyframes.keys().copied().filter(|&f| f >= 1 && f <= total));
    }
    let starts: Vec<usize> = starts.into_iter().collect();
    starts.iter().enumerate().map(|(i, &start)| {
        let end = starts.get(i + 1).copied().unwrap_or(total.saturating_add(1));
        (start, end.saturating_sub(start).max(1))
    }).collect()
}

// Keep parallel rendering bounded by memory rather than retaining an entire
// animation in RAM. Budget includes the frame plus temporary compositing space.
fn export_batch_size(project: &AniProject) -> usize {
    let bytes = u64::from(project.width.max(1)) * u64::from(project.height.max(1)) * 8;
    let budget = 64 * 1024 * 1024u64;
    ((budget / bytes.max(1)).max(1) as usize)
        .min(rayon::current_num_threads().max(1))
        .min(8)
}

// GIF stores whole centiseconds. Round frame boundaries so errors don't accumulate.
fn gif_delay_ms(frame: usize, fps: u32) -> u32 {
    let fps = u64::from(fps.clamp(1, 100));
    let boundary = |n: u64| (n * 100 + fps / 2) / fps;
    let start = (frame - 1) as u64;
    ((boundary(start + 1) - boundary(start)) * 10) as u32
}

pub fn export_instant_gif(project: &AniProject, out_path: &Path, bg_rgba: [u8; 4]) -> Result<(), String> {
    crate::persistence::validate_project_bounds(project)?;
    let fps = project.fps.max(1);
    let file = BufWriter::new(fs::File::create(out_path).map_err(|e| e.to_string())?);
    let mut encoder = GifEncoder::new_with_speed(file, 10);
    encoder.set_repeat(Repeat::Infinite).map_err(|e| e.to_string())?;
    let runs = export_frame_runs(project);
    for batch in runs.chunks(export_batch_size(project)) {
        let images: Vec<RgbaImage> = batch.par_iter().map(|&(frame, _)| {
            pixmap_to_rgba_image(&render_frame_pixmap(project, frame, false, bg_rgba))
        }).collect();
        for (img, &(start, repeats)) in images.into_iter().zip(batch) {
            for frame_idx in start..start + repeats - 1 {
                let delay_ms = gif_delay_ms(frame_idx, fps);
                let frame = Frame::from_parts(img.clone(), 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
                encoder.encode_frame(frame).map_err(|e| e.to_string())?;
            }
            let delay_ms = gif_delay_ms(start + repeats - 1, fps);
            let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
            encoder.encode_frame(frame).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn export_video_multi_format(
    project: &AniProject,
    output_path: &Path,
    format: VideoExportFormat,
    bg_rgba: [u8; 4],
) -> Result<(), String> {
    crate::persistence::validate_project_bounds(project)?;
    if format == VideoExportFormat::GifInstant {
        return export_instant_gif(project, output_path, bg_rgba);
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let ffmpeg_bin = ensure_ffmpeg_installed(&exe_dir)?;
    let fps = project.fps.max(1).to_string();
    let size = format!("{}x{}", project.width.max(1), project.height.max(1));
    let transparent = format == VideoExportFormat::Webm && project.background_transparent;

    // Stream raw frames directly to the encoder: no intermediate PNG
    // compression/decompression, no temporary frame directory.
    let mut cmd = Command::new(&ffmpeg_bin);
    hide_ffmpeg_console(&mut cmd);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "rawvideo",
        "-pixel_format", "rgba", "-video_size", &size, "-framerate", &fps,
        "-i", "pipe:0", "-an"]);
    // Make the RGB -> YUV matrix and output metadata agree. Keep 4:2:0
    // compatibility for common video players; PNG remains the exact RGB output.
    let even_bt709 = "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv";
    let bt709 = "scale=out_color_matrix=bt709:out_range=tv";
    match format {
        VideoExportFormat::Mp4 | VideoExportFormat::Mov | VideoExportFormat::Mkv => {
            cmd.args(["-vf", even_bt709, "-c:v", "libx264", "-preset", "ultrafast",
                "-crf", "18", "-pix_fmt", "yuv420p", "-colorspace", "bt709",
                "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"]);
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
    let mut child = cmd.spawn().map_err(|e| format!("FFmpeg launch error: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("FFmpeg stdin unavailable")?;
    let mut stderr = child.stderr.take().ok_or("FFmpeg stderr unavailable")?;
    // Drain stderr concurrently so an encoder error can never block the pipe.
    let stderr_reader = thread::spawn(move || {
        read_capped_and_drain(stderr,MAX_FFMPEG_STDERR_CAPTURE_BYTES)
    });

    let write_result: Result<(), String> = (|| {
        let runs = export_frame_runs(project);
        for batch in runs.chunks(export_batch_size(project)) {
            let rendered: Vec<Pixmap> = batch.par_iter().map(|&(frame, _)| {
                render_frame_pixmap(project, frame, transparent, bg_rgba)
            }).collect();
            for (pixmap, &(_, repeats)) in rendered.into_iter().zip(batch) {
                // An opaque Pixmap already contains straight RGB because alpha=255.
                // Transparent WebM needs explicit unpremultiplication.
                let straight = transparent.then(|| pixmap_to_rgba_image(&pixmap));
                let bytes = straight.as_ref().map(|img| img.as_raw().as_slice())
                    .unwrap_or_else(|| pixmap.data());
                for _ in 0..repeats {
                    stdin.write_all(bytes).map_err(|e| format!("FFmpeg frame write error: {e}"))?;
                }
            }
        }
        Ok(())
    })();
    drop(stdin);
    if write_result.is_err() { let _ = child.kill(); }
    let status = wait_child_with_timeout(
        &mut child,FFMPEG_EXPORT_FINALIZE_TIMEOUT,"FFmpeg export finalization"
    ).map_err(|e|format!("FFmpeg wait error: {e}"))?;
    let stderr = stderr_reader.join().unwrap_or_default();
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

pub fn extract_video_frames(video_path: &Path, fps: u32, max_frames: usize) -> Result<(Vec<PathBuf>,bool), String> {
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
        let mut command=Command::new(&ffmpeg_bin);
        hide_ffmpeg_console(&mut command);
        command.args(["-hide_banner","-loglevel","error","-nostats","-nostdin","-y","-i"])
            .arg(video_path)
            .args(["-vf", &format!("fps={}", fps.max(1)), "-frames:v",
                &max_frames.saturating_add(1).to_string()])
            .arg(&pattern)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child=command.spawn().map_err(|e|format!("Failed to execute FFmpeg: {e}"))?;
        let stderr=child.stderr.take().ok_or("FFmpeg stderr unavailable")?;
        let stderr_reader=thread::spawn(move||read_capped_and_drain(stderr,MAX_FFMPEG_STDERR_CAPTURE_BYTES));
        let status=wait_child_with_timeout(&mut child,FFMPEG_FRAME_EXTRACT_TIMEOUT,"FFmpeg video import")?;
        let stderr=stderr_reader.join().unwrap_or_default();
        if !status.success(){
            let detail=String::from_utf8_lossy(&stderr);
            return Err(if detail.trim().is_empty(){
                "Failed to extract video frames.".into()
            }else{
                format!("Failed to extract video frames: {}",detail.trim())
            });
        }
        let mut files: Vec<PathBuf> = fs::read_dir(&out_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
            .collect();
        if files.is_empty() {
            return Err("Video contains no decodable frames.".into());
        }
        files.sort();
        let truncated=files.len()>max_frames;
        if truncated {
            if let Some(extra)=files.pop(){let _=fs::remove_file(extra);}
        }
        Ok((files,truncated))
    })();
    if result.is_err() { let _ = fs::remove_dir_all(&out_dir); }
    result
}

fn is_generated_video_frame_name(name:&str)->bool{
    let bytes=name.as_bytes();
    bytes.len()==16&&&bytes[..4]==b"vid_"&&
        bytes[4..12].iter().all(u8::is_ascii_digit)&&&bytes[12..]==b".png"
}

fn validated_video_import_dir(frames:&[PathBuf])->Option<PathBuf>{
    let parent=frames.first()?.parent()?;
    if frames.iter().any(|path|{
        path.parent()!=Some(parent)||
        !path.file_name().and_then(|name|name.to_str()).is_some_and(is_generated_video_frame_name)
    }){return None;}
    let root=std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir).join("Stick").join("ImportedVideo");
    let root=fs::canonicalize(root).ok()?;
    let directory=fs::canonicalize(parent).ok()?;
    if !directory.starts_with(&root)||directory.parent()!=Some(root.as_path())||
        !directory.file_name().and_then(|name|name.to_str()).is_some_and(|name|name.starts_with("video_")){
        return None;
    }
    // Do not recursively delete a directory if anything other than generated
    // frame files has appeared inside it.
    for entry in fs::read_dir(&directory).ok()?{
        let entry=entry.ok()?;
        if !entry.file_type().ok()?.is_file()||
            !entry.file_name().to_str().is_some_and(is_generated_video_frame_name){
            return None;
        }
    }
    Some(directory)
}

/// Remove selected generated frames without touching the frames retained by a partial import.
pub fn discard_imported_video_frame_files(frames:&[PathBuf]){
    let Some(directory)=validated_video_import_dir(frames) else{return;};
    for path in frames{
        if let Some(name)=path.file_name(){let _=fs::remove_file(directory.join(name));}
    }
}

/// Remove only a video-import directory created by Stick. Every file must be
/// one of the generated frame names and the canonical directory must remain
/// under Stick's dedicated ImportedVideo root.
pub fn discard_imported_video_frames(frames:&[PathBuf]){
    if let Some(directory)=validated_video_import_dir(frames){let _=fs::remove_dir_all(directory);}
}

#[cfg(test)]
mod layer_opacity_tests {
    use super::*;

    #[test]
    fn gif_timing_preserves_a_second_at_fractional_tick_rates() {
        for fps in [12, 24, 30, 60] {
            let delays = (1..=fps as usize).map(|frame| gif_delay_ms(frame, fps));
            assert_eq!(delays.sum::<u32>(), 1000);
        }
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
            .push(ProjectStroke {
                points: vec![StrokePoint { pen:None,x: 24.0, y: 24.0, pressure: 1.0 }],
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
                .map(|(x,y,pressure)| StrokePoint { pen:None,x,y,pressure }).collect();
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
            marker.points = path.iter().map(|&(x,y)| StrokePoint { pen:None,x, y, pressure: 1.0 }).collect();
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
            stroke.points.push(StrokePoint { pen:None,x: 210.0, y: 24.0, pressure: 1.0 });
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
            stroke.points.push(StrokePoint { pen:None,x: 118.0, y: 36.0, pressure: 1.0 });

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
            stroke.points.push(StrokePoint { pen:None,x: 42.0, y: 24.0, pressure: 1.0 });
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
        project.layers[0].keyframes.insert(5, crate::project::FrameData::default());
        assert_eq!(export_frame_runs(&project), vec![(1, 4), (5, 8)]);
        project.layers[0].keyframes.get_mut(&1).unwrap().motion_tween = true;
        assert_eq!(export_frame_runs(&project), (1..=12).map(|f| (f, 1)).collect::<Vec<_>>());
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
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_banded_dense_group(){
        use std::{hint::black_box,time::Instant};
        for (w,h) in [(3840u32,2160u32),(7680,4320)]{
            let mut project=AniProject::default();project.width=w;project.height=h;
            project.layers[0].opacity=0.64;
            let mut src=Pixmap::new(w/2,h/2).unwrap();
            src.fill(Color::from_rgba8(120,70,190,200));
            let patch=crate::raster_patch::from_pixmap_tiled(&src,(0,0)).unwrap();
            drop(src);
            let mut strokes=Vec::new();
            for (x,y) in [(0,0),(w/2,0),(0,h/2),(w/2,h/2)]{
                let mut s=patch.clone();
                for p in &mut s.points{p.x+=x as f32;p.y+=y as f32;}
                strokes.push(s);
            }
            let mut overlay=Pixmap::new(140,160).unwrap();
            overlay.fill(Color::from_rgba8(20,160,90,160));
            strokes.push(crate::raster_patch::from_pixmap_tiled(&overlay,(w/2-70,h/2-80)).unwrap());
            project.layers[0].keyframes.get_mut(&1).unwrap().strokes=strokes;
            let start=Instant::now();
            let actual=render_frame_pixmap_impl(&project,1,true,[0;4],true).unwrap();
            let banded=start.elapsed();
            let start=Instant::now();
            let expected=render_frame_pixmap_impl(&project,1,true,[0;4],false).unwrap();
            let dense=start.elapsed();
            assert_eq!(actual.data(),expected.data());
            black_box(&actual);
            eprintln!("raster_perf dense group {}x{}: banded {:.3}ms full {:.3}ms band scratch {} bytes full group scratch {} bytes",
                w,h,banded.as_secs_f64()*1000.,dense.as_secs_f64()*1000.,
                u64::from(w)*u64::from(h.min(256))*4,u64::from(w)*u64::from(h)*4);
        }
    }

    #[test]
    fn banded_export_matches_legacy_and_restarts_on_late_corruption(){
        use base64::{Engine as _,engine::general_purpose::STANDARD};
        let mut project=AniProject::default();
        // Above the production threshold, with an odd final band.
        project.width=2112;project.height=2049;
        project.layers[0].opacity=0.63;
        let mut p=Pixmap::new(130,390).unwrap();
        p.fill(Color::from_rgba8(130,80,200,190));
        let first=crate::raster_patch::from_pixmap_tiled(&p,(17,243)).unwrap();
        let second=crate::raster_patch::from_pixmap(&p,(31,370)).unwrap();
        project.layers[0].keyframes.get_mut(&1).unwrap().strokes=vec![first.clone(),second];
        let mut lower=project.layers[0].clone();lower.opacity=1.;
        lower.keyframes.get_mut(&1).unwrap().strokes.clear();
        lower.background=Some([30,140,90,150]);
        project.layers.push(lower);
        let expected=render_frame_pixmap_impl(&project,1,true,[0;4],false).unwrap();
        let actual=render_frame_pixmap_impl(&project,1,true,[0;4],true).unwrap();
        assert_eq!(actual.data(),expected.data());
        drop(actual);drop(expected);
        // Corrupt a zlib checksum in the final record but preserve
        // structural lengths, so the error occurs during band replay.
        let mut invalid=first;
        let prefix="stick-raster-tiles-v1:";
        let mut bytes=STANDARD.decode(invalid.brush_texture_id.as_deref().unwrap().strip_prefix(prefix).unwrap()).unwrap();
        let last=bytes.len()-1;bytes[last]^=1;
        invalid.brush_texture_id=Some(format!("{prefix}{}",STANDARD.encode(bytes)));
        project.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(invalid);
        assert!(render_frame_pixmap_impl(&project,1,true,[0;4],true).is_none());
        let actual=render_frame_pixmap(&project,1,true,[0;4]);
        let legacy=render_frame_pixmap_impl(&project,1,true,[0;4],false).unwrap();
        assert_eq!(actual.data(),legacy.data());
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
mod ffmpeg_security_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn ffmpeg_child_wait_helper_observes_process_exit(){
        let mut command=Command::new("cmd.exe");
        command.args(["/C","exit","0"]);
        hide_ffmpeg_console(&mut command);
        let mut child=command.spawn().expect("Windows command shell should be available");
        let status=wait_child_with_timeout(&mut child,Duration::from_secs(5),"test child")
            .expect("short-lived child should finish before the deadline");
        assert!(status.success());
    }

    #[test]
    fn imported_video_frame_names_are_strictly_generated_names(){
        assert!(is_generated_video_frame_name("vid_00000001.png"));
        assert!(is_generated_video_frame_name("vid_12345678.png"));
        assert!(!is_generated_video_frame_name("vid_1.png"));
        assert!(!is_generated_video_frame_name("vid_00000001.exe"));
        assert!(!is_generated_video_frame_name("vid_00000001.png/../other"));
        assert!(!is_generated_video_frame_name("other_00000001.png"));
    }

    #[test]
    fn ffmpeg_stderr_capture_is_bounded_but_fully_drained(){
        let payload=vec![b'x';MAX_FFMPEG_STDERR_CAPTURE_BYTES+32_768];
        let mut source=Cursor::new(payload);
        let retained=read_capped_and_drain(&mut source,MAX_FFMPEG_STDERR_CAPTURE_BYTES);
        assert_eq!(retained.len(),MAX_FFMPEG_STDERR_CAPTURE_BYTES);
        assert_eq!(source.position(),(MAX_FFMPEG_STDERR_CAPTURE_BYTES+32_768) as u64);
        assert!(retained.iter().all(|&byte|byte==b'x'));
    }

    #[test]
    fn checksum_parser_requires_64_hex_characters() {
        let valid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ffmpeg.zip";
        assert!(parse_sha256_checksum(valid).is_some());
        assert!(parse_sha256_checksum("not-a-checksum").is_none());
        assert!(parse_sha256_checksum("0123").is_none());
    }

    #[test]
    fn pe_validation_requires_both_mz_and_pe_headers() {
        let mut bytes = vec![0u8; 256];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&(0x80u32).to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert!(is_valid_pe_bytes(&bytes));
        bytes[0x80..0x84].copy_from_slice(b"NOPE");
        assert!(!is_valid_pe_bytes(&bytes));
        bytes[0..2].copy_from_slice(b"NO");
        assert!(!is_valid_pe_bytes(&bytes));
    }
}
