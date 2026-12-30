//! Hand-drawn motion paths become ordinary editable keyframes. The trajectory,
//! preview texture and drawing speed stay local. No new file or wire format.
use crate::{
    advanced_timeline::translate_frame,
    egui::{self, pos2, vec2, Color32 as Color, Pos2, Rect, Vec2},
    project::{EasingCurve, FrameData, FrameMarkerKind, MediaType, TweenMode},
    timeline_ops::MAX_TIMELINE_FRAMES,
    tr, AppLang, StickApp, WorkspaceMode,
};
const LIMIT: usize = 120;
const GOLD: Color = Color::from_rgb(255, 187, 75);
const MINT: Color = Color::from_rgb(81, 224, 191);

#[derive(Default)]
struct Path {
    // Points and cumulative distance measured in project pixels.
    samples: Vec<(Pos2, f32)>,
}
impl Path {
    fn push(&mut self, p: Pos2) {
        if !p.is_finite() || self.samples.len() >= 4096 {
            return;
        }
        let mut length = 0.;
        if let Some((last, total)) = self.samples.last() {
            let step = p.distance(*last);
            if step < 0.01 {
                return;
            }
            length = total + step;
        }
        self.samples.push((p, length));
    }
    // Constant distance per step, even if the pen paused halfway.
    fn offset(&self, t: f32) -> Vec2 {
        if self.samples.len() < 2 {
            return Vec2::ZERO;
        }
        let distance = self.samples.last().unwrap().1 * t.clamp(0., 1.);
        let i = self
            .samples
            .partition_point(|(_, s)| *s < distance)
            .clamp(1, self.samples.len() - 1);
        let (a, d0) = self.samples[i - 1];
        let (b, d1) = self.samples[i];
        a.lerp(b, (distance - d0) / (d1 - d0)) - self.samples[0].0
    }
}

// Count serialized data without duplicating a potentially large embedded PNG.
pub(crate) struct Budget(pub(crate) usize);
impl std::io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("too large"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Editor {
    layer: usize,
    key: u64,
    name: String,
    start: usize,
    size: Vec2,
    source: FrameData,
    source_bytes: usize,
    pending: Vec<(usize, FrameData)>,
    preview: egui::TextureHandle,
    path: Path,
    frames: usize,
    curve: EasingCurve,
    marks: bool,
    playing: bool,
    error: Option<String>,
}

fn target(app: &StickApp) -> Result<(&crate::Layer, &FrameData), String> {
    let t = |en: &str, ar: &str| tr(app.config.lang, en, ar);
    let invalid = || {
        t(
            "Choose the final drawing of an editable layer.",
            "اختار آخر رسمة في لير مفتوح تقدر تعدّل عليه.",
        )
    };
    if app.workspace_mode != WorkspaceMode::AnimationStudio
        || app.is_active_layer_locked()
        || app.editing_symbol_name.is_some()
        || app.current_stroke.is_some()
        || !(1..MAX_TIMELINE_FRAMES).contains(&app.current_frame)
    {
        return Err(invalid());
    }
    let layer = app
        .project
        .layers
        .get(app.active_layer_idx)
        .ok_or_else(invalid)?;
    if layer.is_guide || !layer.visible || layer.opacity <= 0. || layer.background.is_some() {
        return Err(t(
            "Use a visible drawing layer with a transparent background.",
            "اختار لير رسم ظاهر بخلفية شفافة.",
        ));
    }
    if layer
        .keyframes
        .range(app.current_frame + 1..)
        .next()
        .is_some()
    {
        return Err(t(
            "Later keys are protected. Start at the last drawing.",
            "فيه مفاتيح بعدها. ابدأ من آخر رسمة عشان تحافظ على شغلك.",
        ));
    }
    let (_, fd) = layer.exposure_at(app.current_frame).ok_or_else(invalid)?;
    if fd.strokes.is_empty()
        && fd.symbol_instances.is_empty()
        && fd.text_items.is_empty()
        && fd.media_items.is_empty()
    {
        return Err(invalid());
    }
    if fd.motion_tween
        || fd.tween_mode != TweenMode::None
        || fd
            .media_items
            .iter()
            .any(|m| m.media_type == MediaType::VideoFrame)
    {
        return Err(t(
            "Choose a still drawing without tweening or video.",
            "اختار رسمة ثابتة من غير توين أو فيديو.",
        ));
    }
    Ok((layer, fd))
}

fn too_large(lang: AppLang) -> String {
    tr(
        lang,
        "Too much artwork. Use fewer frames or convert the artwork to a symbol.",
        "حجم الرسمة كبير. قلّل الفريمات أو حوّل الرسمة لرمز.",
    )
}

impl Editor {
    fn new(app: &StickApp, ctx: &egui::Context) -> Result<Self, String> {
        let (layer, fd) = target(app)?;
        let mut budget = Budget(8 * 1024 * 1024);
        serde_json::to_writer(&mut budget, fd).map_err(|_| too_large(app.config.lang))?;
        if crate::canvas_sizes::validate_canvas_size(app.project.width, app.project.height).is_err()
        {
            return Err(too_large(app.config.lang));
        }
        let img = crate::exporter::render_filtered_frame(
            &app.project,
            app.current_frame,
            true,
            [0; 4],
            |i, _| i == app.active_layer_idx,
        );
        let size = vec2(img.width() as f32, img.height() as f32);
        let view = crate::director::thumbnail(&img).ok_or_else(|| too_large(app.config.lang))?;
        Ok(Self {
            layer: app.active_layer_idx,
            key: layer.room_key,
            name: layer.name.clone(),
            start: app.current_frame,
            size,
            source: fd.clone(),
            source_bytes: 8 * 1024 * 1024 - budget.0,
            pending: Vec::new(),
            preview: ctx.load_texture("Motion path", view, egui::TextureOptions::LINEAR),
            path: Path::default(),
            frames: (app.project.fps as usize)
                .clamp(2, LIMIT)
                .min(MAX_TIMELINE_FRAMES + 1 - app.current_frame),
            curve: EasingCurve::EaseInOut,
            marks: false,
            playing: true,
            error: None,
        })
    }

    fn step(&self, index: usize) -> Vec2 {
        self.path
            .offset(self.curve.apply(index as f32 / (self.frames - 1) as f32))
    }

    // Stage frames privately in bounded slices. Closing the window just
    // drops the staging buffer. Recheck permissions and source on every
    // slice because the network worker can change them between passes.
    fn apply(&mut self, app: &mut StickApp) -> Result<bool, String> {
        let lang = app.config.lang;
        let (layer, fd) = target(app)?;
        if app.active_layer_idx != self.layer
            || app.current_frame != self.start
            || layer.room_key != self.key
            || layer.name != self.name
            || fd != &self.source
            || self.size != vec2(app.project.width as f32, app.project.height as f32)
        {
            return Err(tr(
                lang,
                "The selected drawing changed. Reopen Motion path.",
                "الرسمة اتغيّرت. افتح مسار الحركة من جديد.",
            ));
        }
        if !(2..=LIMIT).contains(&self.frames)
            || self.start + self.frames - 1 > MAX_TIMELINE_FRAMES
            || self.path.samples.len() < 2
            || !(1..self.frames).any(|i| self.step(i).length() >= 0.1)
        {
            return Err(tr(
                lang,
                "Draw a longer path or increase the frame count.",
                "ارسم مسار أطول أو زوّد عدد الفريمات.",
            ));
        }
        let end = self.start + self.frames - 1;
        if layer
            .annotations
            .range(self.start + 1..=end)
            .next()
            .is_some()
        {
            return Err(tr(
                lang,
                "A marked frame is in the way. Use a shorter range.",
                "فيه علامة في الفريمات المطلوبة. قلّل عدد الفريمات.",
            ));
        }
        // Bound work before allocating copies and before taking an Undo snapshot.
        let online = app.online_session.is_some();
        let cap = if online {
            2 * 1024 * 1024
        } else {
            24 * 1024 * 1024
        };
        if self.source_bytes > cap / (self.frames - 1) {
            return Err(too_large(lang));
        }
        let before = std::time::Instant::now();
        let mut count = 0;
        while self.pending.len() < self.frames - 1 {
            let i = self.pending.len() + 1;
            let mut next = self.source.clone();
            next.timeline_marker = FrameMarkerKind::CopiedPose;
            next.label.clear();
            let delta = self.step(i);
            translate_frame(&mut next, delta.x, delta.y);
            self.pending.push((self.start + i, next));
            count += 1;
            if self.pending.len() < self.frames - 1
                && (count >= 16 || before.elapsed() >= std::time::Duration::from_millis(3))
            {
                return Ok(false);
            }
        }
        if online {
            serde_json::to_writer(Budget(60 * 1024 * 1024), &app.project)
                .map_err(|_| too_large(lang))?;
        }
        if app.is_playing {
            app.stop_playback();
        }
        app.save_undo_state();
        let layer = &mut app.project.layers[self.layer];
        layer.exposure_end = layer.end_frame().max(end);
        layer.keyframes.extend(self.pending.drain(..));
        if self.marks {
            for i in self.start..=end {
                layer.annotations.entry(i).or_insert_with(|| {
                    app.config
                        .mark_colors
                        .motion_mark(i == self.start || i == end)
                });
            }
        }
        app.commit_timeline_duration(end);
        app.clear_cel_selection();
        app.advanced_selected_cels.clear();
        app.has_unsaved_changes = true;
        app.status_message = format!(
            "{}  {} – {}   ·   Ctrl+Z",
            tr(lang, "Motion path", "مسار الحركة"),
            self.start,
            end
        );
        Ok(true)
    }

    fn pad(&mut self, ui: &mut egui::Ui, fps: u32) {
        let (outer, _) = ui.allocate_exact_size(
            vec2(ui.available_width().max(160.), 224.),
            egui::Sense::hover(),
        );
        let scale = (outer.width() / self.size.x).min(outer.height() / self.size.y);
        let stage = Rect::from_center_size(outer.center(), self.size * scale);
        let resp = ui
            .interact(stage, ui.id().with("motion-pad"), egui::Sense::drag())
            .on_hover_cursor(egui::CursorIcon::Crosshair);
        if resp.drag_started() {
            self.path.samples.clear();
            self.error = None;
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                self.path
                    .push(((stage.clamp(p) - stage.min) / scale).to_pos2());
            }
        }
        if resp.dragged() || resp.drag_stopped() {
            if let Some(p) = resp.interact_pointer_pos() {
                self.path
                    .push(((stage.clamp(p) - stage.min) / scale).to_pos2());
            }
        }
        let screen = |p: Pos2| stage.min + p.to_vec2() * scale;
        let paint = ui.painter_at(stage);
        paint.rect_filled(stage, 3., Color::from_gray(182));
        for i in 1..4 {
            let x = stage.left() + stage.width() * i as f32 / 4.;
            let y = stage.top() + stage.height() * i as f32 / 4.;
            let grid = egui::Stroke::new(1_f32, Color::from_black_alpha(22));
            paint.line_segment([pos2(x, stage.top()), pos2(x, stage.bottom())], grid);
            paint.line_segment([pos2(stage.left(), y), pos2(stage.right(), y)], grid);
        }
        let index = if self.playing && self.path.samples.len() > 1 && !resp.dragged() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
            (ui.input(|i| i.time) * fps.max(1) as f64) as usize % self.frames
        } else if resp.dragged() {
            0
        } else {
            self.frames - 1
        };
        let shift = self.step(index) * scale;
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
        crate::menu_motion::pin(ui.ctx(), &self.preview);
        paint.image(self.preview.id(), stage.translate(shift), uv, Color::WHITE);
        if let Some((origin, _)) = self.path.samples.first() {
            let start = screen(*origin);
            let points: Vec<_> = self.path.samples.iter().map(|(p, _)| screen(*p)).collect();
            if points.len() > 1 {
                paint.add(egui::Shape::line(
                    points.clone(),
                    egui::Stroke::new(3.8_f32, Color::from_black_alpha(142)),
                ));
                paint.add(egui::Shape::line(points, egui::Stroke::new(1.6_f32, GOLD)));
            }
            for i in 1..self.frames {
                paint.circle_filled(start + self.step(i) * scale, 1.75, Color::WHITE);
            }
            paint.circle_filled(start, 4., MINT);
            paint.circle_filled(start + shift, 5., GOLD);
            paint.circle_stroke(start + shift, 5., egui::Stroke::new(1_f32, Color::BLACK));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, lang: AppLang, fps: u32) -> bool {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        ui.horizontal_wrapped(|ui| {
            ui.strong(crate::fix_ar(&self.name));
            ui.colored_label(
                GOLD,
                format!(
                    "{} – {}    ·    {:.2} s",
                    self.start,
                    self.start + self.frames - 1,
                    self.frames as f32 / fps.max(1) as f32
                ),
            );
        });
        ui.small(t(
            "Drag from your artwork to trace a path. The entire layer moves by that distance.",
            "اسحب من فوق الرسمة عشان ترسم مسار. كل محتوى اللير هيتحرّك بنفس المسافة.",
        ));
        self.pad(ui, fps);
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.playing, t("Preview", "معاينة"));
            if ui.button(t("Clear path", "مسح المسار")).clicked() {
                self.path = Path::default();
                self.error = None;
            }
            let d = self.step(self.frames - 1);
            ui.monospace(format!("ΔX {:.0}  ΔY {:.0} px", d.x, d.y));
        });
        let max = LIMIT.min(MAX_TIMELINE_FRAMES + 1 - self.start);
        if ui
            .add(egui::Slider::new(&mut self.frames, 2..=max).text(t("Frames", "عدد الفريمات")))
            .changed()
        {
            self.error = None;
        }
        ui.horizontal_wrapped(|ui| {
            for (curve, en, ar) in [
                (EasingCurve::Linear, "Linear", "منتظم"),
                (EasingCurve::EaseIn, "Ease in", "تسارع"),
                (EasingCurve::EaseOut, "Ease out", "تباطؤ"),
                (EasingCurve::EaseInOut, "Ease both", "تسارع وتباطؤ"),
            ] {
                ui.selectable_value(&mut self.curve, curve, t(en, ar));
            }
        });
        ui.checkbox(
            &mut self.marks,
            t("Mark keys and in-betweens", "علّم الكيهات والإنبتوين"),
        );
        if let Some(msg) = &self.error {
            ui.colored_label(crate::studio_ui::ROSE, msg);
        }
        ui.small(t(
            "Adds editable frames on this layer. Undo together with Ctrl+Z.",
            "بيضيف فريمات قابلة للتعديل في اللير ده. تقدر ترجع الكل بـ Ctrl+Z.",
        ));
        ui.add_enabled(
            self.path.samples.len() > 1,
            egui::Button::new(t("Create frames", "إنشاء الفريمات"))
                .fill(Color::from_rgb(23, 105, 89)),
        )
        .clicked()
    }
}

impl StickApp {
    pub(crate) fn open_motion_path(&mut self, ctx: &egui::Context) {
        if self.is_playing {
            self.stop_playback();
        }
        match Editor::new(self, ctx) {
            Ok(editor) => self.path_editor = Some(editor),
            Err(msg) => {
                self.path_editor = None;
                self.paint.feedback(ctx, &msg, true);
                self.status_message = msg;
            }
        }
    }
    pub(crate) fn show_motion_path(&mut self, ctx: &egui::Context, lang: AppLang) {
        let Some(mut edit) = self.path_editor.take() else {
            return;
        };
        if self.workspace_mode != WorkspaceMode::AnimationStudio
            || ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            crate::menu_motion::retire(ctx, edit.preview);
            return;
        }
        let mut open = true;
        let mut apply = false;
        egui::Window::new(tr(lang, "Motion path", "مسار الحركة"))
            .id(egui::Id::new("motion-path-editor"))
            .open(&mut open)
            .default_width(430.)
            .resizable(true)
            .collapsible(true)
            .vscroll(true)
            .show(ctx, |ui| {
                if edit.pending.is_empty() {
                    apply = edit.ui(ui, lang, self.project.fps);
                } else {
                    ui.add(
                        egui::ProgressBar::new(
                            edit.pending.len() as f32 / (edit.frames - 1) as f32,
                        )
                        .show_percentage(),
                    );
                    if ui
                        .button(tr(lang, "Cancel generation", "إلغاء التوليد"))
                        .clicked()
                    {
                        edit.pending.clear();
                    }
                }
            });
        if open && (apply || !edit.pending.is_empty()) {
            match edit.apply(self) {
                Ok(false) => ctx.request_repaint(),
                Ok(true) => {
                    crate::menu_motion::retire(ctx, edit.preview);
                    self.paint.feedback(ctx, &self.status_message, false);
                    return;
                }
                Err(e) => {
                    edit.pending.clear();
                    edit.error = Some(e);
                }
            }
        }
        if open {
            self.path_editor = Some(edit);
        } else {
            crate::menu_motion::retire(ctx, edit.preview);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{project::AniProject, project_sync};
    fn example(ctx: &egui::Context) -> (StickApp, Editor) {
        let mut app = StickApp::new(ctx);
        app.workspace_mode = WorkspaceMode::AnimationStudio;
        app.project = AniProject {
            width: 120,
            height: 64,
            ..Default::default()
        };
        app.current_frame = 1;
        app.timeline_length = 1;
        app.active_layer_idx = 0;
        app.project.layers.push(app.project.layers[0].clone());
        let ink = crate::build_geometric_stroke(
            crate::GeometricShapeKind::StraightLine,
            pos2(5., 20.),
            pos2(20., 20.),
            [255, 0, 0, 255],
            6.,
        );
        let fd = app.project.layers[0].keyframes.get_mut(&1).unwrap();
        fd.strokes.push(ink);
        fd.label = "Opening pose".into();
        let mut ed = Editor::new(&app, ctx).unwrap();
        ed.frames = 5;
        ed.marks = true;
        ed.curve = EasingCurve::Linear;
        for x in [7., 7., 7.1, 8., 10., 47.] {
            ed.path.push(pos2(x, 2.));
        }
        (app, ed)
    }
    #[test]
    fn spacing_is_independent_of_pen_speed_and_follows_corners() {
        let mut p = Path::default();
        for v in [
            pos2(10., 10.),
            pos2(10., 11.),
            pos2(10., 12.),
            pos2(10., 20.),
            pos2(40., 20.),
        ] {
            p.push(v)
        }
        assert_eq!(p.offset(0.25), vec2(0., 10.));
        assert_eq!(p.offset(0.5), vec2(10., 10.));
        assert_eq!(p.offset(1.), vec2(30., 10.));
        assert_eq!(p.offset(EasingCurve::EaseIn.apply(0.5)), vec2(0., 10.));
    }
    #[test]
    fn editable_keys_export_sync_and_undo_as_a_single_action() {
        let ctx = egui::Context::default();
        let (mut app, mut ed) = example(&ctx);
        let before = app.project.clone();
        while !ed.apply(&mut app).unwrap() {}
        let layer = &app.project.layers[0];
        assert_eq!(app.project.layers[1], before.layers[1]);
        assert_eq!(layer.keyframes.len(), 5);
        assert_eq!(layer.end_frame(), 5);
        assert_eq!(layer.annotations[&1].label, "Key");
        assert_eq!(layer.annotations[&3].label, "In-between");
        assert_eq!(layer.annotations[&5].label, "Key");
        assert_eq!(layer.keyframes[&1], before.layers[0].keyframes[&1]);
        assert!(layer.keyframes[&5].label.is_empty());
        assert!((layer.keyframes[&3].strokes[0].points[0].x - 25.).abs() < 0.001);
        let end = crate::exporter::render_frame_pixmap(&app.project, 5, true, [0; 4]);
        assert_eq!(end.pixel(10, 20).unwrap().alpha(), 0);
        assert_eq!(end.pixel(50, 20).unwrap().red(), 255);
        let ops = project_sync::diff_projects(&before, &app.project).unwrap();
        let mut remote = before.clone();
        project_sync::apply_edits(&mut remote, &ops).unwrap();
        assert_eq!(remote, app.project);
        app.undo();
        assert_eq!(before, app.project);
        app.redo();
        assert_eq!(remote, app.project);
    }
    #[test]
    fn long_generation_is_incremental_and_cancellation_leaves_no_partial_keys() {
        let ctx = egui::Context::default();
        let (mut app, mut edit) = example(&ctx);
        let before = app.project.clone();
        edit.frames = 120;
        assert!(!edit.apply(&mut app).unwrap());
        assert!(edit.pending.len() <= 16 && !edit.pending.is_empty());
        assert_eq!(app.project, before);
        app.path_editor = Some(edit);
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show_motion_path(ctx, AppLang::Arabic),
        );
        assert!(app.path_editor.is_none());
        assert_eq!(before, app.project);
        assert!(app.undo_stack.is_empty());
        let (_, mut edit) = example(&ctx);
        edit.frames = 120;
        assert!(!edit.apply(&mut app).unwrap());
        app.project.layers[0].locked = true;
        assert!(edit.apply(&mut app).is_err());
        app.project.layers[0].locked = false;
        assert_eq!(app.project, before);
        while !edit.apply(&mut app).unwrap() {}
        assert_eq!(app.project.layers[0].end_frame(), 120);
        assert_eq!(app.undo_stack.len(), 1);
        app.undo();
        assert_eq!(app.project, before);
    }

    #[test]
    fn permission_changes_later_keys_marks_and_overflow_are_atomic() {
        let ctx = egui::Context::default();
        let (mut app, mut ed) = example(&ctx);
        let before = app.project.clone();
        for i in 0..6 {
            app.project = before.clone();
            let layer = &mut app.project.layers[0];
            match i {
                0 => layer.locked = true,
                1 => {
                    layer.keyframes.entry(4).or_default();
                }
                2 => layer.room_key = 687,
                3 => {
                    layer
                        .annotations
                        .insert(3, app.config.mark_colors.motion_mark(true));
                }
                4 => layer.keyframes.get_mut(&1).unwrap().label.clear(),
                _ => ed.frames = usize::MAX,
            }
            let snapshot = app.project.clone();
            assert!(ed.apply(&mut app).is_err());
            assert_eq!(app.project, snapshot);
            assert!(app.undo_stack.is_empty());
        }
    }
    #[test]
    fn pointer_draws_a_path_in_both_interfaces_without_writing_keys() {
        use egui::{Event, Modifiers, PointerButton};
        for lang in [AppLang::Arabic, AppLang::English] {
            let ctx = egui::Context::default();
            let (mut app, mut ed) = example(&ctx);
            ed.path = Path::default();
            app.path_editor = Some(ed);
            let mut frame = |events| {
                let _ = ctx.run(
                    egui::RawInput {
                        events,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024., 700.))),
                        ..Default::default()
                    },
                    |ctx| app.show_motion_path(ctx, lang),
                );
            };
            for _ in 0..6 {
                frame(vec![]);
            }
            let rect = ctx
                .memory(|m| m.area_rect(egui::Id::new("motion-path-editor")))
                .unwrap();
            assert!(rect.height() < 690. && rect.width() < 700., "{rect:?}");
            let a = rect.left_top() + vec2(94., 161.);
            let b = a + vec2(100., 50.);
            let click = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::default(),
            };
            frame(vec![Event::PointerMoved(a), click(a, true)]);
            frame(vec![Event::PointerMoved(b)]);
            frame(vec![click(b, false)]);
            assert!(app.path_editor.as_ref().unwrap().path.samples.len() >= 2);
            assert_eq!(app.project.layers[0].end_frame(), 1);
        }
    }

    #[test]
    fn repeated_generation_and_escape_never_commit_partial_frames() {
        let ctx=egui::Context::default();
        let (mut app,_)=example(&ctx);
        let original=app.project.clone();
        for i in 0..100 {
            let mut editor=Editor::new(&app,&ctx).unwrap();
            editor.frames=if i%4<2 {24} else {120};
            editor.path.push(pos2(2.,2.));
            editor.path.push(pos2(75.,23.));
            assert!(!editor.apply(&mut app).unwrap());
            let n=editor.frames;
            if i%2==0 {
                app.path_editor=Some(editor);
                let input=egui::RawInput{events:vec![egui::Event::Key{
                    key:egui::Key::Escape,physical_key:None,pressed:true,
                    repeat:false,modifiers:Default::default(),
                }],..Default::default()};
                let _=ctx.run(input,|ctx| app.show_motion_path(ctx,AppLang::Arabic));
                assert!(app.path_editor.is_none());
                let _=ctx.run(Default::default(), |_| {});
            } else {
                while !editor.apply(&mut app).unwrap() {}
                assert_eq!(app.project.layers[0].end_frame(),n);
                assert_eq!(app.project.layers[1],original.layers[1]);
                app.undo();
            }
            assert_eq!(app.project,original);
            assert!(app.undo_stack.is_empty());
        }
    }

    #[test]
    fn closing_and_applying_never_replay_a_freed_preview() {
        for apply in [true, false] {
            let ctx = egui::Context::default();
            let (mut app, ed) = example(&ctx);
            let tex = ed.preview.id();
            app.path_editor = Some(ed);
            let mut freed = false;
            let mut step = |events| {
                let out = ctx.run(
                    egui::RawInput {
                        events,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024., 700.))),
                        ..Default::default()
                    },
                    |ctx| app.show_motion_path(ctx, AppLang::English),
                );
                assert!(
                    !(freed || out.textures_delta.free.contains(&tex))
                        || !out.shapes.iter().any(|s| s.shape.texture_id() == tex),
                    "stale motion preview"
                );
                freed |= out.textures_delta.free.contains(&tex);
                out
            };
            for _ in 0..8 {
                step(vec![]);
            }
            let out = step(vec![]);
            assert!(out.shapes.iter().any(|s| s.shape.texture_id() == tex));
            let rect = ctx
                .memory(|m| m.area_rect(egui::Id::new("motion-path-editor")))
                .unwrap();
            let at = if apply {
                out.shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == "Create frames" => {
                            Some(t.pos + t.galley.size() * 0.5)
                        }
                        _ => None,
                    })
                    .expect("create button")
            } else {
                rect.right_top() + vec2(-16., 16.)
            };
            for pressed in [true, false] {
                step(vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]);
            }
            for _ in 0..22 {
                step(vec![]);
            }
            assert!(app.path_editor.is_none() && freed);
            assert_eq!(app.project.layers[0].end_frame(), if apply { 5 } else { 1 });
        }
    }
}
