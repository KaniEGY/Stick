//! Local export options. A camera is evaluated after compositing. A replay
//! references the actual retained undo states, never screenshots or input events.
use crate::{
    egui::{self, pos2, vec2, Color32, Rect, Ui, Vec2},
    exporter::{self, ExportProgress, Job, VideoExportFormat},
    project::{AniProject, EasingCurve},
    tr, AppLang, StickApp,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

pub(crate) fn thumbnail(src: &Pixmap) -> Option<egui::ColorImage> {
    let scale = (768. / src.width().max(src.height()) as f32).min(1.);
    let mut small = Pixmap::new(
        (src.width() as f32 * scale).round().max(1.) as u32,
        (src.height() as f32 * scale).round().max(1.) as u32,
    )?;
    small.draw_pixmap(
        0,
        0,
        src.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        },
        Transform::from_scale(
            small.width() as f32 / src.width() as f32,
            small.height() as f32 / src.height() as f32,
        ),
        None,
    );
    Some(egui::ColorImage::from_rgba_premultiplied(
        [small.width() as _, small.height() as _],
        small.data(),
    ))
}

#[derive(Debug, PartialEq, Clone, Copy, Serialize, Deserialize)]
struct Shot {
    x: f32,
    y: f32,
    zoom: f32,
}
impl Default for Shot {
    fn default() -> Self {
        Self {
            x: 0.5,
            y: 0.5,
            zoom: 1.,
        }
    }
}
impl Shot {
    fn bounded(self) -> Self {
        if !self.x.is_finite() || !self.y.is_finite() || !self.zoom.is_finite() {
            return Self::default();
        }
        let zoom = self.zoom.clamp(1., 8.);
        let edge = 0.5 / zoom;
        Self {
            x: self.x.clamp(edge, 1. - edge),
            y: self.y.clamp(edge, 1. - edge),
            zoom,
        }
    }
    fn uv(self) -> Rect {
        let view = self.bounded();
        Rect::from_center_size(pos2(view.x, view.y), Vec2::splat(1. / view.zoom))
    }
    fn crop(self, src: &Pixmap) -> Result<Pixmap, String> {
        let z = self.bounded().zoom;
        let origin = self.uv().min;
        let (w, h) = (src.width(), src.height());
        let mut dst = Pixmap::new(w, h).ok_or_else(|| "Camera frame is too large".to_string())?;
        let transform = Transform::from_row(
            z,
            0.,
            0.,
            z,
            -origin.x * w as f32 * z,
            -origin.y * h as f32 * z,
        );
        dst.draw_pixmap(
            0,
            0,
            src.as_ref(),
            &PixmapPaint {
                quality: FilterQuality::Bilinear,
                ..Default::default()
            },
            transform,
            None,
        );
        Ok(dst)
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Track {
    keys: BTreeMap<usize, Shot>,
    curve: EasingCurve,
}
impl Track {
    fn sample(&self, frame: usize) -> Shot {
        let (&start, first) = match self.keys.range(..=frame).next_back() {
            Some(pair) => pair,
            None => {
                return self
                    .keys
                    .first_key_value()
                    .map(|(_, p)| p.bounded())
                    .unwrap_or_default()
            }
        };
        let a = first.bounded();
        let Some((&end, last)) = self.keys.range(frame..).next() else {
            return a;
        };
        let b = last.bounded();
        if end == start || a == b {
            return a;
        }
        let t = self
            .curve
            .apply((frame - start) as f32 / (end - start) as f32);
        // Interpolate crop boundaries so pans stay within the canvas at every zoom.
        let center = a.uv().center().lerp(b.uv().center(), t);
        Shot {
            x: center.x,
            y: center.y,
            zoom: 1. / ((1. - t) / a.zoom + t / b.zoom),
        }
        .bounded()
    }
    fn set(&mut self, frame: usize, shot: Shot) {
        if self.keys.is_empty() && frame > 1 {
            self.keys.insert(1, Shot::default());
        }
        self.keys.insert(frame, shot.bounded());
    }
    fn fit(&self, old_end: usize, new_end: usize) -> Self {
        let old_span = old_end.saturating_sub(1).max(1) as f64;
        let span = new_end.saturating_sub(1) as f64;
        let mut keys = BTreeMap::new();
        for (&f, shot) in &self.keys {
            if f == 0 || f > crate::timeline_ops::MAX_TIMELINE_FRAMES {
                continue;
            }
            let index = 1 + (((f - 1) as f64 / old_span).min(1.) * span).round() as usize;
            keys.insert(index, shot.bounded());
        }
        Self {
            keys,
            curve: self.curve,
        }
    }
}

type State = (Arc<AniProject>, usize);
pub(crate) enum Cut {
    Plain,
    Timeline {
        track: Track,
        first: usize,
        last: usize,
    },
    Replay {
        states: Vec<State>,
        fps: u32,
    },
}
impl Cut {
    pub(crate) fn offset(&self) -> usize {
        if let Self::Timeline { first, .. } = self {
            first.saturating_sub(1)
        } else {
            0
        }
    }
    pub(crate) fn length(&self, total: usize) -> usize {
        if let Self::Timeline { first, last, .. } = self {
            last.saturating_sub(*first) + 1
        } else {
            total
        }
    }
    pub(crate) fn output_project(&self, original: &AniProject, length: usize) -> AniProject {
        if let Self::Replay { states, fps } = self {
            return AniProject {
                width: original.width,
                height: original.height,
                background_color: original.background_color,
                fps: (*fps).clamp(1, 30),
                total_frames: states.len(),
                ..Default::default()
            };
        }
        let mut p = original.clone();
        p.total_frames = length.max(1);
        p
    }

    pub(crate) fn validate(
        &self,
        p: &AniProject,
        path: &Path,
        fmt: VideoExportFormat,
        progress: &ExportProgress,
    ) -> Result<(), String> {
        if let Self::Timeline { first, last, .. } = self {
            if *first == 0 || first > last || *last > p.total_frames {
                return Err("Invalid video range".into());
            }
        }
        if let Self::Replay { states, .. } = self {
            if !(2..=101).contains(&states.len())
                || p.total_frames != states.len()
                || !p.audio_tracks.is_empty()
            {
                return Err("Invalid replay length or audio".into());
            }
            for (step, frame) in states {
                if (p.width, p.height) != (step.width, step.height)
                    || !(1..=crate::timeline_ops::MAX_TIMELINE_FRAMES).contains(frame)
                {
                    return Err("Incompatible replay frame".into());
                }
                crate::persistence::validate_project_bounds(step)?;
                // Older steps may have used files that are no longer in the final project.
                Job::Video(fmt).check_target(step, path, progress)?;
            }
        }
        Ok(())
    }

    pub(crate) fn runs(&self, p: &AniProject) -> Vec<(usize, usize)> {
        match self {
            Self::Plain => crate::timeline_render::runs(p),
            Self::Replay { states, .. } => (1..=states.len()).map(|f| (f, 1)).collect(),
            Self::Timeline { track, first, last } => {
                let mut spans = vec![];
                for (source, length) in crate::timeline_render::runs(p) {
                    let start = source.max(*first);
                    let until = (source + length).min(*last + 1);
                    if start >= until {
                        continue;
                    }
                    let count = until - start;
                    if track.keys.is_empty() {
                        spans.push((start - self.offset(), count));
                        continue;
                    }
                    let mut from = start;
                    let mut view = track.sample(start);
                    for f in start + 1..start + count {
                        let next = track.sample(f);
                        if next != view {
                            spans.push((from - self.offset(), f - from));
                            view = next;
                            from = f;
                        }
                    }
                    spans.push((from - self.offset(), start + count - from));
                }
                spans
            }
        }
    }
    pub(crate) fn renderer<'a>(
        &'a self,
        p: &'a AniProject,
        transparent: bool,
        bg: [u8; 4],
        progress: &'a ExportProgress,
    ) -> Renderer<'a> {
        let mut held = Vec::new();
        if matches!(self,Self::Timeline{track,..} if !track.keys.is_empty()) {
            held.resize(p.total_frames + 1, 0);
            for (start, count) in crate::timeline_render::runs(p) {
                if count > 1 {
                    held[start..start + count].fill(start);
                }
            }
        }
        Renderer {
            cut: self,
            p,
            transparent,
            bg,
            progress,
            held,
            cache: Default::default(),
        }
    }
}

// Share the composited artwork for a hold across camera positions. Cache one
// exposure per encoding pass. Dynamic brush and tween frames never enter it.
pub(crate) struct Renderer<'a> {
    cut: &'a Cut,
    p: &'a AniProject,
    transparent: bool,
    bg: [u8; 4],
    progress: &'a ExportProgress,
    held: Vec<usize>,
    cache: std::sync::Mutex<Option<(usize, Arc<Pixmap>)>>,
}
impl Renderer<'_> {
    pub(crate) fn frame(&self, f: usize) -> Result<Pixmap, String> {
        let render = |frame| {
            self.progress
                .render(self.p, frame, self.transparent, self.bg)
        };
        match self.cut {
            Cut::Plain => Ok(render(f)),
            Cut::Timeline { track, .. } => {
                let original = f + self.cut.offset();
                let shot = track.sample(original);
                if shot.zoom == 1. {
                    return Ok(render(original));
                }
                let key = self.held[original];
                if key == 0 {
                    return shot.crop(&render(original));
                }
                let image = {
                    let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                    if cache.as_ref().is_none_or(|(prior, _)| *prior != key) {
                        *cache = Some((key, Arc::new(render(original))));
                    }
                    Arc::clone(&cache.as_ref().unwrap().1)
                };
                shot.crop(&image)
            }
            Cut::Replay { states, .. } => {
                let (doc, frame) = states.get(f.wrapping_sub(1)).ok_or("Missing replay step")?;
                Ok(self
                    .progress
                    .render(doc, *frame, false, doc.background_color))
            }
        }
    }
}

struct Preview {
    replay: bool,
    step: usize,
    texture: egui::TextureHandle,
}

#[derive(Default)]
pub(crate) struct Studio {
    camera: Track,
    enabled: bool,
    range: bool,
    first: usize,
    last: usize,
    frame: usize,
    preview: Option<Preview>,
    fps: u32,
    steps: usize,
    review: usize,
}
impl Studio {
    fn limits(&self, total: usize) -> (usize, usize) {
        let total = total.max(1);
        if !self.range {
            return (1, total);
        }
        let first = self.first.clamp(1, total);
        (first, self.last.clamp(first, total))
    }
    pub(crate) fn video_cut(&self, total: usize) -> Cut {
        let (first, last) = self.limits(total);
        let moving = self.enabled && !self.camera.keys.is_empty();
        if !moving && first == 1 && last == total {
            return Cut::Plain;
        }
        Cut::Timeline {
            track: if moving {
                self.camera.clone()
            } else {
                Track::default()
            },
            first,
            last,
        }
    }
    pub(crate) fn clear_preview(&mut self) {
        self.preview = None;
    }
    fn thumbnail(
        &mut self,
        ui: &mut Ui,
        doc: &AniProject,
        frame: usize,
        index: Option<usize>,
        view: Shot,
    ) -> egui::Response {
        let replay = index.is_some();
        let step = index.unwrap_or(frame);
        let size = vec2(doc.width.max(1) as f32, doc.height.max(1) as f32);
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width().max(110.), 187.),
            egui::Sense::hover(),
        );
        let rect = Rect::from_center_size(
            r.center(),
            size * (r.width() / size.x).min(r.height() / size.y),
        );
        let response = ui.interact(
            rect,
            ui.id().with("camera-preview"),
            if replay {
                egui::Sense::hover()
            } else {
                egui::Sense::drag()
            },
        );
        let stale = self
            .preview
            .as_ref()
            .is_none_or(|p| p.replay != replay || p.step != step);
        // Don't rasterize a large project at pointer speed when scrubbing.
        if stale && (self.preview.is_none() || !ui.input(|i| i.pointer.primary_down())) {
            let pix = exporter::render_frame_pixmap(doc, frame, false, doc.background_color);
            self.preview = thumbnail(&pix).map(|image| Preview {
                step,
                replay,
                texture: ui.ctx().load_texture(
                    "Export preview",
                    image,
                    egui::TextureOptions::LINEAR,
                ),
            });
        }
        let paint = ui.painter_at(r);
        paint.rect_filled(r, 6., Color32::from_gray(19));
        if let Some(prev) = &self.preview {
            paint.image(prev.texture.id(), rect, view.uv(), Color32::WHITE);
        }
        response
    }
}

impl StickApp {
    pub(crate) fn export_range(&mut self, ui: &mut Ui, lang: AppLang) -> usize {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let total = self.timeline_length.max(1);
        let studio = &mut self.director;
        if total > 1 {
            if studio.last == 0 {
                studio.first = 1;
                studio.last = total;
            }
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut studio.range, t("Frame range", "نطاق الفريمات"));
                if studio.range {
                    studio.first = studio.first.clamp(1, total);
                    ui.add(egui::DragValue::new(&mut studio.first).range(1..=total));
                    ui.label("–");
                    studio.last = studio.last.clamp(studio.first, total);
                    ui.add(egui::DragValue::new(&mut studio.last).range(studio.first..=total));
                    if ui.button(t("Use loop", "استخدم نطاق التكرار")).clicked() {
                        studio.first = self.loop_start_frame.clamp(1, total);
                        studio.last = self.loop_end_frame.clamp(studio.first, total);
                    }
                    ui.monospace(format!(
                        "{:.2} s",
                        (studio.last - studio.first + 1) as f32 / self.project.fps.max(1) as f32
                    ));
                }
            });
        }
        let (first, last) = studio.limits(total);
        crate::export_audio::active(
            &self.project.audio_tracks,
            first - 1,
            last - first + 1,
            self.project.fps,
        )
    }
    pub(crate) fn camera_summary(&mut self, ui: &mut Ui, lang: AppLang) {
        if self.director.camera.keys.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut self.director.enabled,
                tr(lang, "Use export camera", "استخدم كاميرا التصدير"),
            );
            if ui
                .button(tr(lang, "Edit camera", "تعديل الكاميرا"))
                .clicked()
            {
                self.export_studio_tab = 4;
            }
        });
    }
    pub(crate) fn camera_controls(&mut self, ui: &mut Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let last = self.timeline_length.max(1);
        let studio = &mut self.director;
        if studio.frame == 0 {
            studio.frame = self.current_frame;
        }
        studio.frame = studio.frame.clamp(1, last);
        ui.small(t(
            "Set a frame and zoom. Drag the preview to pan. New keys are automatic.",
            "اختار الفريم وكبّر الصورة، واسحبها للتحريك. المفاتيح بتتضاف تلقائي.",
        ));
        ui.horizontal_wrapped(|ui| {
            let prev = studio
                .camera
                .keys
                .range(..studio.frame)
                .next_back()
                .map(|(k, _)| *k);
            let next = studio
                .camera
                .keys
                .range(studio.frame + 1..=last.max(studio.frame + 1))
                .next()
                .map(|(k, _)| *k)
                .filter(|&k| k <= last);
            if ui
                .add_enabled(prev.is_some(), egui::Button::new("◀"))
                .clicked()
            {
                studio.frame = prev.unwrap();
            }
            ui.add(egui::Slider::new(&mut studio.frame, 1..=last).text(t("Frame", "فريم")));
            if ui
                .add_enabled(next.is_some(), egui::Button::new("▶"))
                .clicked()
            {
                studio.frame = next.unwrap();
            }
            ui.monospace(format!(" / {last}"));
        });
        let frame = studio.frame;
        let mut shot = studio.camera.sample(frame);
        let previous = shot;
        let response = studio.thumbnail(ui, &self.project, frame, None, shot);
        if response.dragged() {
            let move_by = response.drag_delta() / response.rect.size() / shot.zoom;
            shot.x -= move_by.x;
            shot.y -= move_by.y;
        }
        if shot.zoom > 1. {
            response.on_hover_cursor(egui::CursorIcon::Grab);
        }
        let has_key = studio.camera.keys.contains_key(&frame);
        let mut set = false;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::Slider::new(&mut shot.zoom, 1.0..=8.)
                    .suffix("×")
                    .text(t("Zoom", "تكبير")),
            );
            if ui.button(t("Full frame", "كامل")).clicked() {
                shot = Shot::default();
                set = true;
            }
            if ui.button(t("Set key", "ثبّت مفتاح")).clicked() {
                set = true;
            }
            if ui
                .add_enabled(has_key, egui::Button::new(t("Delete key", "حذف مفتاح")))
                .clicked()
            {
                studio.camera.keys.remove(&frame);
            }
        });
        if set || previous != shot {
            studio.camera.set(frame, shot);
            studio.enabled = true;
            ui.ctx().request_repaint();
        }
        ui.horizontal_wrapped(|ui| {
            for (c, en, ar) in [
                (EasingCurve::Linear, "Linear", "منتظم"),
                (EasingCurve::EaseIn, "Ease in", "تسارع"),
                (EasingCurve::EaseOut, "Ease out", "تباطؤ"),
                (EasingCurve::EaseInOut, "Ease both", "تسارع وتباطؤ"),
            ] {
                ui.selectable_value(&mut studio.camera.curve, c, t(en, ar));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut studio.enabled,
                t("Use for video & GIF", "تطبيق على الفيديو و GIF"),
            );
            ui.monospace(format!(
                "{} {}",
                studio.camera.keys.len(),
                t("keys", "مفاتيح")
            ));
            if ui
                .add_enabled(
                    !studio.camera.keys.is_empty(),
                    egui::Button::new(t("Save preset", "حفظ الإعداد")),
                )
                .clicked()
            {
                let mut preset = studio.camera.clone();
                let end = preset.sample(last);
                preset.keys.retain(|k, _| *k <= last);
                preset.keys.insert(last, end);
                self.config.camera_preset = preset;
                self.config.save();
                self.paint.feedback(
                    ui.ctx(),
                    &t(
                        "Camera preset saved on this device",
                        "تم حفظ إعداد الكاميرا على جهازك",
                    ),
                    false,
                );
            }
            if let Some((&end, _)) = self.config.camera_preset.keys.last_key_value() {
                if ui.button(t("Load preset", "تحميل الإعداد")).clicked() {
                    studio.camera = self.config.camera_preset.fit(end, last);
                    studio.enabled = true;
                }
            }
            if ui.button(t("Reset", "تصفير")).clicked() {
                studio.camera = Default::default();
                studio.enabled = false;
            }
        });
        ui.small(t(
            "Local to this project session. Save a preset to reuse it after closing.",
            "الكاميرا محلية للجلسة دي. احفظ الإعداد عشان تقدر ترجّعه بعد الإغلاق.",
        ));
        ui.horizontal(|ui| {
            if ui.button(t("Video & GIF", "فيديو و GIF")).clicked() {
                self.export_studio_tab = 0;
            }
            if ui.button(t("Close", "إغلاق")).clicked() {
                self.show_export_studio = false;
            }
        });
    }

    fn available_steps(&self) -> usize {
        if self.online_session.is_some() {
            return 0;
        }
        self.undo_stack
            .iter()
            .rev()
            .take(100)
            .take_while(|step| {
                (step.project.width, step.project.height)
                    == (self.project.width, self.project.height)
            })
            .count()
    }
    fn replay(&self) -> Option<Cut> {
        let n = self.director.steps.min(self.available_steps());
        if n == 0 {
            return None;
        }
        let mut states: Vec<_> = self.undo_stack[self.undo_stack.len() - n..]
            .iter()
            .map(|s| (Arc::clone(&s.project), s.current_frame))
            .collect();
        states.push((Arc::new(self.project.clone()), self.current_frame));
        Some(Cut::Replay {
            states,
            fps: self.director.fps.clamp(1, 30),
        })
    }

    pub(crate) fn replay_controls(&mut self, ui: &mut Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let available = self.available_steps();
        if available == 0 {
            ui.label(t("Make some edits offline first. History starts again when the canvas size changes.",
                "ارسم أو عدّل في مشروع أوفلاين الأول. مراحل الرسم بتبدأ من جديد بعد تغيير حجم الكانفا."));
        } else {
            ui.small(t("Time-lapse of recent undo steps and the current drawing. Silent, without recording the screen.",
                "فيديو صامت لآخر خطوات التراجع والرسمة الحالية، من غير تسجيل الشاشة."));
            ui.colored_label(
                crate::studio_ui::SKY,
                t(
                    "Earlier steps may show deleted artwork. Review them before sharing.",
                    "المراحل القديمة ممكن تظهر رسم اتمسح. راجعها قبل المشاركة.",
                ),
            );
            let studio = &mut self.director;
            if studio.steps == 0 {
                studio.steps = available;
            }
            if studio.fps == 0 {
                studio.fps = 8;
            }
            studio.steps = studio.steps.clamp(1, available);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Slider::new(&mut studio.steps, 1..=available)
                            .text(t("Steps", "خطوات")),
                    )
                    .changed()
                {
                    studio.review = 0;
                    studio.clear_preview();
                }
                ui.label("FPS");
                ui.add(egui::DragValue::new(&mut studio.fps).range(1..=30));
                ui.monospace(format!(
                    "{:.2} s",
                    (studio.steps + 1) as f32 / studio.fps as f32
                ));
            });
            studio.review = studio.review.min(studio.steps);
            ui.add(
                egui::Slider::new(&mut studio.review, 0..=studio.steps)
                    .text(t("Review step", "مراجعة الخطوة")),
            );
            let index = self.undo_stack.len() - studio.steps + studio.review;
            let (doc, frame) = self
                .undo_stack
                .get(index)
                .map_or((&self.project, self.current_frame), |s| {
                    (s.project.as_ref(), s.current_frame)
                });
            studio.thumbnail(ui, doc, frame, Some(index), Shot::default());
            ui.horizontal_wrapped(|ui| {
                for fmt in [VideoExportFormat::GifInstant, VideoExportFormat::Mp4] {
                    let ext = fmt.ext();
                    if ui
                        .button(format!("{}  {}", t("Export", "تصدير"), ext.to_uppercase()))
                        .clicked()
                    {
                        if let Some(mut path) = crate::responsiveness::dialog(|| rfd::FileDialog::new()
                            .add_filter("Time-lapse", &[ext])
                            .set_file_name(format!("Stick-process.{ext}"))
                            .save_file())
                        {
                            if path.extension().is_none() {
                                path.set_extension(ext);
                            }
                            if let Some(take) = self.replay() {
                                self.export_cut(path, ui.ctx().clone(), Job::Video(fmt), take);
                            }
                        }
                    }
                }
            });
        }
        if ui.button(t("Close", "إغلاق")).clicked() {
            self.show_export_studio = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::AnimationDecoder;

    fn artwork() -> AniProject {
        let mut doc = AniProject {
            width: 96,
            height: 54,
            total_frames: 9,
            fps: 10,
            ..Default::default()
        };
        let layer = &mut doc.layers[0];
        layer.exposure_end = 9;
        let ink = crate::build_geometric_stroke(
            crate::GeometricShapeKind::StraightLine,
            pos2(12., 27.),
            pos2(36., 27.),
            [255, 0, 0, 255],
            10.,
        );
        layer.keyframes.get_mut(&1).unwrap().strokes.push(ink);
        doc
    }
    fn camera() -> Track {
        let mut view = Track::default();
        view.set(
            1,
            Shot {
                x: 0.25,
                y: 0.5,
                zoom: 2.,
            },
        );
        view.set(
            5,
            Shot {
                x: 0.75,
                y: 0.5,
                zoom: 2.,
            },
        );
        view
    }
    fn to_gif(doc: &AniProject, cut: &Cut, name: &str) -> Vec<image::Frame> {
        let path = std::env::temp_dir().join(format!("stick-{}-{name}.gif", std::process::id()));
        let progress = ExportProgress::default();
        exporter::export_cut(
            doc,
            &path,
            VideoExportFormat::GifInstant,
            doc.background_color,
            &progress,
            cut,
        )
        .unwrap();
        let data = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        image::codecs::gif::GifDecoder::new(std::io::Cursor::new(data))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap()
    }
    #[test]
    fn pan_splits_only_moving_intervals_and_exports_the_same_crop() {
        let doc = artwork();
        let original = doc.clone();
        let track = camera();
        assert_eq!(
            track.sample(3),
            Shot {
                x: 0.5,
                y: 0.5,
                zoom: 2.
            }
        );
        let cut = Cut::Timeline {
            track,
            first: 1,
            last: 9,
        };
        assert_eq!(cut.runs(&doc), vec![(1, 1), (2, 1), (3, 1), (4, 1), (5, 5)]);
        let frames = to_gif(&doc, &cut, "camera");
        assert_eq!(frames.len(), 5);
        assert_eq!(
            frames.first().unwrap().buffer().get_pixel(48, 27).0,
            [255, 0, 0, 255]
        );
        assert_eq!(
            frames.last().unwrap().buffer().get_pixel(48, 27).0,
            [255; 4]
        );
        assert_eq!(frames.last().unwrap().delay().numer_denom_ms(), (500, 1));
        assert_eq!(doc, original);
    }
    #[test]
    fn camera_reuses_static_paint_but_not_a_new_key() {
        let mut doc = artwork();
        doc.layers[0].keyframes.insert(6, Default::default());
        let track = camera();
        let cut = Cut::Timeline {
            track: track.clone(),
            first: 1,
            last: 9,
        };
        let progress = ExportProgress::default();
        let r = cut.renderer(&doc, false, doc.background_color, &progress);
        let read = || Arc::clone(&r.cache.lock().unwrap().as_ref().unwrap().1);
        r.frame(1).unwrap();
        let first = read();
        let pan = r.frame(4).unwrap();
        assert!(Arc::ptr_eq(&first, &read()));
        let expected = track
            .sample(4)
            .crop(&exporter::render_frame_pixmap(
                &doc,
                4,
                false,
                doc.background_color,
            ))
            .unwrap();
        assert_eq!(pan.data(), expected.data());
        r.frame(8).unwrap();
        assert!(!Arc::ptr_eq(&first, &read()));
    }
    #[test]
    fn range_clips_a_hold_and_keeps_absolute_scene_and_camera_times() {
        let mut doc = artwork();
        doc.layers[0].keyframes.insert(8, Default::default());
        let cut = Cut::Timeline {
            track: camera(),
            first: 3,
            last: 8,
        };
        assert_eq!(cut.length(9), 6);
        assert_eq!(cut.runs(&doc), vec![(1, 1), (2, 1), (3, 3), (6, 1)]);
        let frames = to_gif(&doc, &cut, "range");
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].buffer().get_pixel(10, 27).0, [255, 0, 0, 255]);
        assert_eq!(frames[0].buffer().get_pixel(48, 27).0, [255; 4]);
        let plain = Cut::Timeline {
            track: Track::default(),
            first: 6,
            last: 9,
        };
        assert_eq!(plain.runs(&doc), vec![(1, 2), (3, 2)]);
        let frames = to_gif(&doc, &plain, "held");
        assert_eq!(frames[0].buffer().get_pixel(19, 27).0, [255, 0, 0, 255]);
        assert_eq!(frames[1].buffer().get_pixel(19, 27).0, [255; 4]);
    }

    #[test]
    fn actual_encoder_trims_audio_to_the_chosen_frame_range() {
        let Some(exe) = exporter::find_ffmpeg_executable() else {
            return;
        };
        let wav = crate::voice_pose::wav_test_signal("test-cut", 48000, 2, 1, 33600..38400);
        let dest = wav.with_extension("mkv");
        let mut doc = artwork();
        let mut track: crate::project::AudioTrack =
            serde_json::from_str(r#"{"start_frame":1,"end_frame":9}"#).unwrap();
        track.file_path = wav.to_string_lossy().into_owned();
        doc.audio_tracks.push(track);
        let cut = Cut::Timeline {
            track: camera(),
            first: 6,
            last: 9,
        };
        let progress = ExportProgress::default();
        exporter::export_cut(
            &doc,
            &dest,
            VideoExportFormat::Mkv,
            doc.background_color,
            &progress,
            &cut,
        )
        .unwrap();
        assert_eq!(
            progress.frames.load(std::sync::atomic::Ordering::Relaxed),
            4
        );
        let bytes = crate::hidden_command(&exe)
            .args(["-v", "error", "-i"])
            .arg(&dest)
            .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1"])
            .output()
            .unwrap();
        std::fs::remove_file(wav).unwrap();
        std::fs::remove_file(dest).unwrap();
        assert!(bytes.status.success());
        let samples: Vec<i16> = bytes
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
            .collect();
        assert_eq!(samples.len(), 19200);
        assert!(samples[..9580].iter().all(|&x| x.unsigned_abs() < 10));
        assert!(samples[9620..14380].iter().all(|&x| x > 10000));
        assert!(samples[14420..].iter().all(|&x| x.unsigned_abs() < 10));
    }

    #[test]
    fn preset_fits_a_new_timeline_and_extreme_values_stay_inside_the_canvas() {
        let t = camera();
        let loaded: Track = serde_json::from_slice(&serde_json::to_vec(&t).unwrap()).unwrap();
        let mut long = loaded.fit(5, 13);
        assert_eq!(long.sample(7), t.sample(3));
        assert_eq!(long.sample(13), t.sample(5));
        long.set(
            4,
            Shot {
                x: -2.,
                y: 88.,
                zoom: 120.,
            },
        );
        long.set(
            9,
            Shot {
                x: f32::NAN,
                y: 0.,
                zoom: 0.,
            },
        );
        for f in 1..=13 {
            let r = long.sample(f).uv();
            assert!(
                r.left() >= -0.00001
                    && r.right() <= 1.00001
                    && r.top() >= -0.00001
                    && r.bottom() <= 1.00001
            );
        }
        assert_eq!(long.sample(9), Shot::default());
    }

    fn replay_app(ctx: &egui::Context) -> StickApp {
        let mut a = StickApp::new(ctx);
        a.project = artwork();
        a.current_frame = 1;
        a.timeline_length = 9;
        a.save_undo_state();
        a.project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0].color = [0, 255, 0, 255];
        a.save_undo_state();
        a.project.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .strokes
            .clear();
        a.director.steps = 2;
        a.director.fps = 5;
        a
    }
    #[test]
    fn chronological_replay_survives_concurrent_undo_keeps_erasure_and_preserves_redo() {
        let ctx = egui::Context::default();
        let mut app = replay_app(&ctx);
        let final_doc = app.project.clone();
        let cut = app.replay().unwrap();
        let header = cut.output_project(&app.project, 9);
        assert_eq!(header.total_frames, 3);
        assert!(header.audio_tracks.is_empty());
        app.undo();
        assert_eq!(app.undo_stack.len(), 1);
        app.project.layers[0].keyframes.get_mut(&1).unwrap().strokes[0].color = [0, 0, 255, 255];
        let frames = to_gif(&header, &cut, "replay");
        assert_eq!(frames.len(), 3);
        for (i, color) in [[255, 0, 0, 255], [0, 255, 0, 255], [255; 4]]
            .into_iter()
            .enumerate()
        {
            assert_eq!(frames[i].buffer().get_pixel(20, 27).0, color);
            assert_eq!(frames[i].delay().numer_denom_ms(), (200, 1));
        }
        app.redo();
        assert_eq!(app.project, final_doc);
        app.project.width = 100;
        assert!(app.replay().is_none());
    }
    #[test]
    fn hidden_source_file_in_an_earlier_step_cannot_be_overwritten() {
        let path = std::env::temp_dir().join(format!("stick-original-{}.mp4", std::process::id()));
        std::fs::write(&path, b"unchanged").unwrap();
        let mut app = replay_app(&egui::Context::default());
        let old = Arc::make_mut(&mut app.undo_stack[0].project);
        let mut item: crate::project::MediaItem = serde_json::from_str("{}").unwrap();
        item.path = path.to_string_lossy().into_owned();
        old.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .media_items
            .push(item);
        let cut = app.replay().unwrap();
        let header = cut.output_project(&app.project, 9);
        assert!(exporter::export_cut(
            &header,
            &path,
            VideoExportFormat::Mp4,
            [255; 4],
            &ExportProgress::default(),
            &cut
        )
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"unchanged");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn camera_and_replay_windows_in_both_languages_leave_the_source_untouched() {
        for lang in [AppLang::Arabic, AppLang::English] {
            let ctx = egui::Context::default();
            let mut a = replay_app(&ctx);
            let original = a.project.clone();
            for replay in [true, false] {
                for _ in 0..4 {
                    let _ = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                egui::Pos2::ZERO,
                                vec2(960., 640.),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::Window::new("Export")
                                .default_width(510.)
                                .resizable(false)
                                .vscroll(true)
                                .show(ctx, |ui| {
                                    if replay {
                                        a.replay_controls(ui, lang)
                                    } else {
                                        a.camera_controls(ui, lang)
                                    }
                                });
                        },
                    );
                }
                assert_eq!(a.director.preview.as_ref().unwrap().replay, replay);
                assert_eq!(a.project, original);
                assert_eq!(a.undo_stack.len(), 2);
            }
        }
    }
}
