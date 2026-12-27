//! Exposure notes are distinct from animation data: marking a held frame never creates a key.
use crate::{advanced_timeline::CelAddress, egui, fix_ar, tr, AppLang, StickApp};
use egui::{vec2, Color32 as C, Rect, Shape, Stroke, Ui};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub shape: u8,
    pub rgb: [u8; 3],
    pub label: String,
}
// Palette defaults are local. Each annotation keeps its exact project color.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Palette([[u8; 3]; 3]);
impl Default for Palette {
    fn default() -> Self {
        Self([[255, 179, 61], [96, 230, 205], [220, 140, 255]])
    }
}

const KEY: usize = 0;
const BETWEEN: usize = 1;
const CUSTOM: usize = 2;
pub struct Editor {
    choices: [Mark; 3],
    active: usize,
    recent: Vec<Mark>,
    // Room keys guard against an incoming layer insertion during a drag.
    targets: Vec<(CelAddress, u64)>,
    marked: usize,
    mixed: bool,
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Action {
    Apply,
    ColorOnly,
    Clear,
    Cancel,
}

impl Palette {
    pub(crate) fn motion_mark(&self, key: bool) -> Mark {
        let slot = if key { KEY } else { BETWEEN };
        Mark {
            shape: slot as u8,
            rgb: self.0[slot],
            label: if key {
                "Key".into()
            } else {
                "In-between".into()
            },
        }
    }
}

impl Mark {
    fn slot(&self) -> usize {
        match (self.shape, self.label.as_str()) {
            (0, "Key") => KEY,
            (1, "In-between") => BETWEEN,
            _ => CUSTOM,
        }
    }

    fn color(&self) -> C {
        C::from_rgb(self.rgb[0], self.rgb[1], self.rgb[2])
    }
    pub fn paint(&self, ui: &Ui, r: Rect) {
        let p = ui.painter();
        let c = r.center();
        let h = (r.width().min(r.height()) * 0.39).clamp(2., 7.);
        let color = self.color();
        // Give even black marks a visible outline on the dark timeline.
        let outline = if color.r().max(color.g()).max(color.b()) < 90 {
            C::from_gray(210)
        } else {
            C::from_gray(22)
        };
        let stroke = Stroke::new(1_f32, outline);
        match self.shape {
            0 => {
                p.add(Shape::convex_polygon(
                    vec![
                        c - vec2(0., h),
                        c + vec2(h, 0.),
                        c + vec2(0., h),
                        c - vec2(h, 0.),
                    ],
                    color,
                    stroke,
                ));
            }
            1 => {
                p.circle(c, h, color, stroke);
            }
            2 => {
                p.add(Shape::convex_polygon(
                    vec![c - vec2(0., h), c + vec2(h, h), c + vec2(-h, h)],
                    color,
                    stroke,
                ));
            }
            3 => {
                p.rect(
                    Rect::from_center_size(c, vec2(h * 1.7, h * 1.7)),
                    1.,
                    color,
                    stroke,
                );
            }
            _ => {
                p.line_segment([c - vec2(h, h), c + vec2(h, h)], Stroke::new(2_f32, color));
                p.line_segment(
                    [c + vec2(-h, h), c + vec2(h, -h)],
                    Stroke::new(2_f32, color),
                );
            }
        }
    }
}
impl Editor {
    fn load(&mut self, mark: Mark) {
        self.active = mark.slot();
        self.choices[self.active] = mark;
    }

    fn icon(ui: &mut Ui, m: &Mark, selected: bool) -> egui::Response {
        let (rect, hit) = ui.allocate_exact_size(vec2(28., 26.), egui::Sense::click());
        let visuals = ui.style().interact_selectable(&hit, selected);
        ui.painter()
            .rect(rect, 5., visuals.weak_bg_fill, visuals.bg_stroke);
        m.paint(ui, rect);
        hit.on_hover_text(fix_ar(&m.label))
    }

    fn controls(&mut self, ui: &mut Ui, lang: AppLang) {
        let label = |en: &str, ar: &str| tr(lang, en, ar);
        ui.horizontal_wrapped(|ui| {
            for (i, name) in [
                label("Key pose", "كيه رئيسي"),
                label("In-between", "إنبتوين"),
                label("Custom", "مخصصة"),
            ]
            .into_iter()
            .enumerate()
            {
                if ui.selectable_label(self.active == i, name).clicked() {
                    self.active = i;
                }
            }
        });
        let draft = &mut self.choices[self.active];
        if self.active == CUSTOM {
            ui.horizontal_wrapped(|ui| {
                for shape in 0..5 {
                    let icon = Mark {
                        shape,
                        ..draft.clone()
                    };
                    if Self::icon(ui, &icon, draft.shape == shape).clicked() {
                        draft.shape = shape;
                    }
                }
                ui.add(
                    egui::TextEdit::singleline(&mut draft.label)
                        .char_limit(28)
                        .desired_width(130.)
                        .hint_text(label("Meaning", "معنى العلامة")),
                );
            });
        }
        ui.separator();
        // Inline picker: a second popup inside a bottom-edge menu steals clicks
        // and can place the hue strip behind the taskbar.
        let mut color = draft.color();
        // Reserve a fixed column so changing the number of RGB digits
        // during a drag cannot shift the swatches under the pointer.
        let column = (ui.available_width() - 70.).clamp(195., 260.);
        let side = column
            .min(ui.ctx().screen_rect().height() - 335.)
            .clamp(145., 250.);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(column);
                ui.spacing_mut().slider_width = side;
                egui::color_picker::color_picker_color32(
                    ui,
                    &mut color,
                    egui::color_picker::Alpha::Opaque,
                );
            });
            ui.vertical(|ui| {
                let colors = [
                    [255, 179, 61],
                    [96, 230, 205],
                    [220, 140, 255],
                    [239, 88, 85],
                    [255, 124, 48],
                    [255, 226, 75],
                    [68, 200, 103],
                    [78, 183, 249],
                    [75, 101, 254],
                    [255, 109, 179],
                    [255, 255, 255],
                    [0, 0, 0],
                ];
                for row in colors.as_chunks::<2>().0 {
                    ui.horizontal(|ui| {
                        for &[r, g, b] in row {
                            let c = C::from_rgb(r, g, b);
                            let (rect, hit) =
                                ui.allocate_exact_size(vec2(23., 23.), egui::Sense::click());
                            if hit.clicked() {
                                color = c;
                            }
                            let outline = if c == color || hit.hovered() {
                                Stroke::new(2_f32, ui.visuals().strong_text_color())
                            } else {
                                Stroke::new(1_f32, C::GRAY)
                            };
                            ui.painter().rect(rect, 5., c, outline);
                            hit.on_hover_text(format!("#{r:02X}{g:02X}{b:02X}"));
                        }
                    });
                }
                if ui.small_button(label("Reset", "افتراضي")).clicked() {
                    let [r, g, b] = Palette::default().0[self.active];
                    color = C::from_rgb(r, g, b);
                }
            });
        });
        draft.rgb = [color.r(), color.g(), color.b()];
        if !self.recent.is_empty() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.small(label("In this project", "في المشروع"));
                for i in 0..self.recent.len() {
                    let m = &self.recent[i];
                    if Self::icon(ui, m, false).clicked() {
                        self.load(m.clone());
                    }
                }
            });
        }
    }

    fn show(&mut self, ctx: &egui::Context, lang: AppLang) -> Option<Action> {
        let label = |en: &str, ar: &str| tr(lang, en, ar);
        let screen = ctx.screen_rect().size();
        let mut open = true;
        let mut action = None;
        let width = (screen.x - 52.).clamp(280., 354.);
        egui::Window::new(label("Frame marks", "علامات الفريمات"))
            .id(egui::Id::new("stick.frame_marks"))
            .default_pos(egui::pos2((screen.x - width - 28.).max(4.), 12.))
            .order(egui::Order::Foreground)
            .collapsible(true)
            .resizable(true)
            .min_size(vec2(278., 160.))
            .default_height((screen.y - 82.).clamp(160., 504.))
            .default_width(width)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = vec2(5., 6.);
                // Keep the preview and actions reachable even on short screens.
                egui::ScrollArea::vertical()
                    .id_salt("mark_options")
                    .drag_to_scroll(false)
                    .max_height((ui.available_height().min(screen.y - 54.) - 104.).max(56.))
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.controls(ui, lang));
                ui.separator();
                let m = &self.choices[self.active];
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(24., 24.), egui::Sense::hover());
                    m.paint(ui, rect);
                    let [r, g, b] = m.rgb;
                    ui.monospace(format!("#{r:02X}{g:02X}{b:02X}"));
                    ui.label(format!(
                        "{}  {}",
                        label("Frames", "الفريمات"),
                        self.targets.len()
                    ));
                    if self.mixed {
                        ui.small(label("Mixed marks", "علامات مختلفة"));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let apply = egui::Button::new(
                        egui::RichText::new(label("Apply mark", "تطبيق العلامة"))
                            .strong()
                            .color(C::from_gray(22)),
                    )
                    .fill(C::from_rgb(255, 190, 82));
                    if ui.add_enabled(!self.targets.is_empty(), apply).clicked() {
                        action = Some(Action::Apply);
                    }
                    if ui
                        .add_enabled(
                            self.marked > 0,
                            egui::Button::new(label("Color only", "اللون فقط")),
                        )
                        .on_hover_text(label(
                            "Keep the existing names and shapes. Skip unmarked frames.",
                            "احتفظ بالأسماء والأشكال وسيب الفريمات من غير علامات زي ما هي.",
                        ))
                        .clicked()
                    {
                        action = Some(Action::ColorOnly);
                    }
                    if ui
                        .add_enabled(
                            self.marked > 0,
                            egui::Button::new(label("Clear marks", "مسح العلامات")),
                        )
                        .clicked()
                    {
                        action = Some(Action::Clear);
                    }
                    if ui.button(label("Cancel", "إلغاء")).clicked() {
                        action = Some(Action::Cancel);
                    }
                });
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(Action::Cancel);
        }
        action
    }
}

impl StickApp {
    fn mark_targets(&self) -> Vec<(CelAddress, u64)> {
        let current = [CelAddress {
            layer: self.active_layer_idx,
            frame: self.current_frame,
        }];
        let selection = if self.advanced_selected_cels.is_empty() {
            &current[..]
        } else {
            &self.advanced_selected_cels
        };
        selection
            .iter()
            .filter_map(|&t| {
                let layer = self.project.layers.get(t.layer)?;
                (self.owns(t.layer)
                    && (1..=self.timeline_length).contains(&t.frame)
                    && !layer.locked
                    && !layer.is_guide)
                    .then_some((t, layer.room_key))
            })
            .collect()
    }

    fn update_marks(&mut self, update: impl Fn(Option<&Mark>) -> Option<Mark>) {
        let changes: Vec<_> = self
            .mark_targets()
            .into_iter()
            .filter_map(|(t, _)| {
                let old = self.project.layers[t.layer].annotations.get(&t.frame);
                let next = update(old);
                (old != next.as_ref()).then_some((t, next))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        self.save_undo_state();
        for (t, tag) in changes {
            let notes = &mut self.project.layers[t.layer].annotations;
            if let Some(m) = tag {
                notes.insert(t.frame, m);
            } else {
                notes.remove(&t.frame);
            }
        }
        self.has_unsaved_changes = true;
    }

    pub fn mark_frames(&mut self, tag: Option<Mark>) {
        self.update_marks(|_| tag.clone());
    }

    fn recolor_marks(&mut self, rgb: [u8; 3]) {
        self.update_marks(|old| old.map(|m| Mark { rgb, ..m.clone() }));
    }

    pub fn open_mark_editor(&mut self) {
        if self.is_playing {
            self.stop_playback();
        }
        let targets = self.mark_targets();
        if targets.is_empty() {
            self.extras.tags = None;
            self.status_message = tr(
                self.config.lang,
                "Select an existing frame on your unlocked layer.",
                "اختار فريم موجود في لير مفتوح من ليراتك.",
            );
            return;
        }
        let [key, between, custom] = self.config.mark_colors.0;
        let mut editor = Editor {
            active: KEY,
            choices: [
                Mark {
                    shape: 0,
                    rgb: key,
                    label: "Key".into(),
                },
                Mark {
                    shape: 1,
                    rgb: between,
                    label: "In-between".into(),
                },
                Mark {
                    shape: 2,
                    rgb: custom,
                    label: String::new(),
                },
            ],
            targets,
            marked: 0,
            mixed: false,
            recent: Vec::new(),
        };
        let mut sample = None;
        for (t, _) in &editor.targets {
            if let Some(m) = self.project.layers[t.layer].annotations.get(&t.frame) {
                editor.marked += 1;
                if sample.is_some_and(|old| old != m) {
                    editor.mixed = true;
                }
                sample = Some(m);
            }
        }
        if let Some(m) = sample {
            editor.load(m.clone());
        }
        for m in self
            .project
            .layers
            .iter()
            .flat_map(|l| l.annotations.values())
        {
            if !editor.recent.contains(m) {
                editor.recent.push(m.clone());
            }
            if editor.recent.len() >= 16 {
                break;
            }
        }
        self.extras.tags = Some(editor);
    }

    pub fn show_mark_editor(&mut self, ctx: &egui::Context, lang: AppLang) {
        let Some(mut editor) = self.extras.tags.take() else {
            return;
        };
        let targets = self.mark_targets();
        if targets != editor.targets {
            editor.targets = targets;
            editor.marked = 0;
            editor.mixed = false;
            let mut previous = None;
            for (t, _) in &editor.targets {
                if let Some(mark) = self.project.layers[t.layer].annotations.get(&t.frame) {
                    editor.marked += 1;
                    editor.mixed |= previous.is_some_and(|old| old != mark);
                    previous = Some(mark);
                }
            }
        }
        match editor.show(ctx, lang) {
            None => {
                self.extras.tags = Some(editor);
                return;
            }
            Some(Action::Cancel) => return,
            Some(Action::Clear) => self.mark_frames(None),
            Some(Action::ColorOnly) => self.recolor_marks(editor.choices[editor.active].rgb),
            Some(Action::Apply) => {
                let mark = editor.choices[editor.active].clone();
                if self.config.mark_colors.0[editor.active] != mark.rgb {
                    self.config.mark_colors.0[editor.active] = mark.rgb;
                    self.config.save();
                }
                self.mark_frames(Some(mark.clone()));
                if !editor.recent.contains(&mark) {
                    editor.recent.insert(0, mark);
                    editor.recent.truncate(16);
                }
            }
        }
        editor.targets.clear();
        editor.marked = 0;
        editor.mixed = false;
        self.extras.tags = Some(editor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2};

    fn app(ctx: &egui::Context) -> StickApp {
        let mut app = StickApp::new(ctx);
        app.config.sound_effects_enabled = false;
        app.config.mark_colors = Palette::default();
        app.timeline_length = 5;
        app.project.total_frames = 5;
        app
    }

    #[test]
    fn recolor_keeps_mixed_names_shapes_and_held_frames_and_undo_is_atomic() {
        let mut app = app(&egui::Context::default());
        app.open_mark_editor();
        let mut choices = app.extras.tags.take().unwrap().choices;
        choices[CUSTOM].label = "ثانوي".into();
        choices[CUSTOM].shape = 4;
        for (n, m) in choices.iter().enumerate() {
            app.project.layers[0].annotations.insert(n + 1, m.clone());
        }
        let mut locked = app.project.layers[0].clone();
        locked.locked = true;
        app.project.layers.push(locked.clone());
        app.advanced_selected_cels = (1..=4)
            .map(|frame| CelAddress { frame, layer: 0 })
            .collect();
        app.advanced_selected_cels
            .push(CelAddress { frame: 1, layer: 1 });
        app.open_mark_editor();
        let editor = app.extras.tags.take().unwrap();
        assert!(editor.mixed);
        assert_eq!((editor.marked, editor.targets.len()), (3, 4));
        let original = app.project.clone();
        app.recolor_marks([20, 81, 176]);
        app.recolor_marks([20, 81, 176]);
        assert_eq!(app.undo_stack.len(), 1);
        assert_eq!(app.project.layers[1], locked);
        assert_eq!(
            app.project.layers[0].keyframes,
            original.layers[0].keyframes
        );
        let notes = &app.project.layers[0].annotations;
        assert_eq!(notes.len(), 3);
        for (n, m) in choices.iter().enumerate() {
            assert_eq!(
                notes[&(n + 1)],
                Mark {
                    rgb: [20, 81, 176],
                    ..m.clone()
                }
            );
        }
        let colored = app.project.clone();
        app.undo();
        assert_eq!(app.project, original);
        app.redo();
        assert_eq!(app.project, colored);
        app.advanced_selected_cels.clear();
        app.current_frame = 3;
        app.open_mark_editor();
        let editor = app.extras.tags.unwrap();
        assert_eq!(editor.active, CUSTOM);
        assert_eq!(editor.choices[CUSTOM], colored.layers[0].annotations[&3]);
    }

    #[test]
    fn palette_loads_old_settings_and_roundtrips_independently() {
        let mut data = serde_json::to_value(crate::AppConfig::default()).unwrap();
        data.as_object_mut().unwrap().remove("mark_colors");
        let mut config: crate::AppConfig = serde_json::from_value(data).unwrap();
        assert_eq!(config.mark_colors, Palette::default());
        config.mark_colors.0[BETWEEN] = [0, 10, 220];
        let loaded: crate::AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(loaded.mark_colors, config.mark_colors);
        assert_eq!(loaded.mark_colors.0[KEY], Palette::default().0[KEY]);
    }

    // Send real egui input through the picker and toolbar. The former nested
    // menu closed before a user could finish dragging or reach the apply button.
    fn frame(
        app: &mut StickApp,
        ctx: &egui::Context,
        lang: AppLang,
        size: egui::Vec2,
        events: Vec<Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| app.show_mark_editor(ctx, lang),
        )
    }
    fn button(out: &egui::FullOutput, name: &str) -> Pos2 {
        out.shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == name => {
                    let p = t.pos + t.galley.size() * 0.5;
                    s.clip_rect.contains(p).then_some(p)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing control {name}"))
    }
    fn mouse(pos: Pos2, pressed: bool) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            },
        ]
    }

    #[test]
    fn move_resize_and_retarget_palette_without_losing_color() {
        let ctx = egui::Context::default();
        ctx.style_mut(|s| s.animation_time = 0.);
        let mut app = app(&ctx);
        app.project.layers[0].exposure_end = 5;
        app.open_mark_editor();
        let draw = |a: &mut StickApp, e| frame(a, &ctx, AppLang::English, vec2(1280., 820.), e);
        let bounds = || {
            ctx.memory(|m| m.area_rect(egui::Id::new("stick.frame_marks")))
                .unwrap()
        };
        for _ in 0..5 {
            draw(&mut app, vec![]);
        }
        let drag = |a: &mut StickApp, p: Pos2, delta: egui::Vec2| {
            draw(a, mouse(p, true));
            draw(a, vec![Event::PointerMoved(p + delta)]);
            draw(a, mouse(p + delta, false));
            draw(a, vec![]);
        };
        let initial = bounds();
        drag(
            &mut app,
            initial.center_top() + vec2(0., 14.),
            vec2(-250., 85.),
        );
        let moved = bounds();
        assert!(moved.left() < initial.left() - 150.);
        drag(
            &mut app,
            moved.right_bottom() - vec2(3., 3.),
            vec2(102., -120.),
        );
        assert!(bounds().height() < moved.height() - 40.);
        app.extras.tags.as_mut().unwrap().choices[KEY].rgb = [1, 42, 90];
        app.config.mark_colors.0[KEY] = [1, 42, 90];
        app.current_frame = 4;
        let out = draw(&mut app, vec![]);
        let at = button(&out, "Apply mark");
        for down in [true, false] {
            draw(&mut app, mouse(at, down));
        }
        assert!(app.extras.tags.is_some());
        assert_eq!(app.project.layers[0].annotations[&4].rgb, [1, 42, 90]);
        assert!(!app.project.layers[0].annotations.contains_key(&1));
    }

    #[test]
    fn small_screen_palette_and_picker_accept_clicks_in_both_languages() {
        for lang in [AppLang::Arabic, AppLang::English] {
            let ctx = egui::Context::default();
            let mut app = app(&ctx);
            ctx.style_mut(|s| s.animation_time = 0.);
            app.mark_frames(Some(Mark {
                shape: 0,
                rgb: [14, 46, 80],
                label: "Key".into(),
            }));
            app.open_mark_editor();
            let size = vec2(520., 480.);
            let draw = |app: &mut StickApp, events| frame(app, &ctx, lang, size, events);
            draw(&mut app, vec![]);
            draw(&mut app, vec![]);
            let out = draw(&mut app, vec![]);
            let pt = button(&out, &tr(lang, "In-between", "إنبتوين"));
            for pressed in [true, false] {
                draw(&mut app, mouse(pt, pressed));
            }
            assert_eq!(app.extras.tags.as_ref().unwrap().active, BETWEEN);
            let out = draw(&mut app, vec![]);
            let gradient = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Mesh(mesh) if mesh.vertices.len() > 100 => {
                        Some(mesh.calc_bounds().intersect(s.clip_rect))
                    }
                    _ => None,
                })
                .expect("Inline color field");
            let hue = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Mesh(mesh)
                        if mesh.vertices.len() > 40 && mesh.calc_bounds().height() < 40. =>
                    {
                        let bounds = mesh.calc_bounds();
                        assert!(
                            s.clip_rect.contains(bounds.center()),
                            "Hue control is clipped"
                        );
                        Some(bounds)
                    }
                    _ => None,
                })
                .expect("Hue strip");
            let hue_pt = hue.center() + vec2(hue.width() * 0.3, 0.);
            for pressed in [true, false] {
                draw(&mut app, mouse(hue_pt, pressed));
            }
            assert_ne!(
                app.extras.tags.as_ref().unwrap().choices[BETWEEN].rgb,
                Palette::default().0[BETWEEN]
            );
            let start = gradient.center() - vec2(48., 20.);
            let end = gradient.center() + vec2(48., 20.);
            draw(&mut app, mouse(start, true));
            let before = app.extras.tags.as_ref().unwrap().choices[BETWEEN].rgb;
            draw(&mut app, vec![Event::PointerMoved(end)]);
            draw(&mut app, mouse(end, false));
            let after = app.extras.tags.as_ref().unwrap().choices[BETWEEN].rgb;
            assert_ne!(before, after);
            let swatch = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Rect(r)
                        if r.fill == C::from_rgb(239, 88, 85)
                            && s.clip_rect.contains(r.rect.center()) =>
                    {
                        Some(r.rect.center())
                    }
                    _ => None,
                })
                .expect("Visible red swatch");
            for pressed in [true, false] {
                draw(&mut app, mouse(swatch, pressed));
            }
            assert_eq!(
                app.extras.tags.as_ref().unwrap().choices[BETWEEN].rgb,
                [239, 88, 85]
            );
            assert_eq!(app.project.layers[0].annotations[&1].rgb, [14, 46, 80]);
            let out = draw(&mut app, vec![]);
            let pt = button(&out, &tr(lang, "Color only", "اللون فقط"));
            assert!(Rect::from_min_size(Pos2::ZERO, size).contains(pt));
            for pressed in [true, false] {
                draw(&mut app, mouse(pt, pressed));
            }
            assert!(
                app.extras.tags.is_some(),
                "palette stays open for the next selection"
            );
            let mark = &app.project.layers[0].annotations[&1];
            assert_eq!(mark.slot(), KEY);
            assert_eq!(mark.rgb, [239, 88, 85]);

            // Reopen on the saved mark, switch to Custom, cancel, then check
            // that neither the project nor the local defaults were modified.
            let unchanged = app.project.clone();
            let history = app.undo_stack.len();
            app.open_mark_editor();
            draw(&mut app, vec![]);
            let out = draw(&mut app, vec![]);
            let pt = button(&out, &tr(lang, "Custom", "مخصصة"));
            for pressed in [true, false] {
                draw(&mut app, mouse(pt, pressed));
            }
            assert_eq!(app.extras.tags.as_ref().unwrap().active, CUSTOM);
            draw(&mut app, vec![]);
            let out = draw(&mut app, vec![]);
            let pt = button(&out, &tr(lang, "Cancel", "إلغاء"));
            assert!(Rect::from_min_size(Pos2::ZERO, size).contains(pt));
            for pressed in [true, false] {
                draw(&mut app, mouse(pt, pressed));
            }
            assert!(app.extras.tags.is_none());
            assert_eq!(app.project, unchanged);
            assert_eq!(app.undo_stack.len(), history);
            assert_eq!(app.config.mark_colors, Palette::default());
        }
    }
}
