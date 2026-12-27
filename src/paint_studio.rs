//! Per-device palettes and reference material stay outside the shared document.
use crate::{tr, ActiveToolUI, AppLang, StickApp, Stroke};
use eframe::egui::{self, Color32, Context, Pos2, Rect, Ui, Vec2};
use serde::{Deserialize, Serialize};
use std::sync::mpsc;
type Color = [u8; 4];

#[derive(Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) enum Preview {
    #[default]
    Auto,
    Fast,
    Quality,
}
impl Preview {
    pub fn light(self, size: (u32, u32), cores: usize) -> bool {
        match self {
            Self::Auto => cores <= 4 || u64::from(size.0) * u64::from(size.1) > 5_000_000,
            Self::Fast => true,
            Self::Quality => false,
        }
    }
    pub fn edit(&mut self, ui: &mut Ui, lang: AppLang) -> bool {
        let before = *self;
        ui.strong(tr(lang, "Canvas preview", "معاينة الكانفا"));
        ui.horizontal_wrapped(|ui| {
            for (mode, en, ar) in [
                (Self::Auto, "Auto", "تلقائي"),
                (Self::Fast, "Performance", "الأداء"),
                (Self::Quality, "Quality", "الجودة"),
            ] {
                ui.selectable_value(self, mode, tr(lang, en, ar));
            }
        });
        ui.small(tr(lang,"Performance reduces idle motion refresh and distant onion frames while drawing. Exports keep full quality.",
            "وضع الأداء بيقلل تحديث الحركة وقت السكون وبيخفي الفريمات الشبحية البعيدة أثناء الرسم. جودة التصدير ثابتة."));
        *self != before
    }
}

#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default)]
pub(crate) struct Choices {
    pub preview: Preview,
    pub snap_on_hold: bool,
    pub raw_pen: bool,
    pub icon_tools:bool,
    pub recent: Vec<Color>,
    #[serde(skip)]
    pub recent_changed: bool,
    favorites: Vec<Color>,
}
fn remember(list: &mut Vec<Color>, color: Color, cap: usize) {
    list.retain(|c| *c != color);
    list.insert(0, color);
    list.truncate(cap);
}
impl Choices {
    pub fn used(&mut self, c: Color) {
        if c[3] > 0 && self.recent.first() != Some(&c) {
            remember(&mut self.recent, c, 30);
            self.recent_changed = true;
        }
    }
}

fn encode([r, g, b, a]: Color) -> String {
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}
fn decode(value: &str) -> Option<Color> {
    let raw = value.trim();
    let s = raw.strip_prefix('#').unwrap_or(raw);
    if !s.bytes().all(|v| v.is_ascii_hexdigit()) {
        return None;
    }
    let n = match s.len() {
        3 | 4 => 1,
        6 | 8 => 2,
        _ => return None,
    };
    let mut c = [255; 4];
    for (i, chunk) in s.as_bytes().chunks_exact(n).enumerate() {
        let val = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
        c[i] = if n == 1 { val * 17 } else { val };
    }
    Some(c)
}

fn swatches(ui: &mut Ui, colors: &[Color], selected: &mut Color) -> bool {
    let mut hit = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(4.);
        for &c in colors {
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(22.), egui::Sense::click());
            let r = if resp.hovered() { r.expand(1.) } else { r };
            let ink = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
            ui.painter().rect_filled(r, 5., ink);
            let stroke = if *selected == c {
                egui::Stroke::new(2.0_f32, Color32::GOLD)
            } else {
                egui::Stroke::new(1.0_f32, Color32::from_white_alpha(86))
            };
            ui.painter().rect_stroke(r, 5., stroke);
            if resp.on_hover_text(encode(c)).clicked() {
                *selected = c;
                hit = true;
            }
        }
    });
    hit
}

// Quantize only for grouping. Each swatch is an actual source pixel, including
// its alpha. A bounded sample avoids sorting millions of pixels on large photos.
fn extract(img: &image::RgbaImage) -> Vec<Color> {
    let mut bins = vec![(0u32, [0u8; 4]); 4096];
    let step = (img.len() / 4).div_ceil(100_000).max(1);
    for p in img.pixels().step_by(step) {
        let [r, g, b, a] = p.0;
        if a < 64 {
            continue;
        }
        let i = ((r as usize >> 4) << 8) | ((g as usize >> 4) << 4) | (b as usize >> 4);
        bins[i].0 += 1;
        if bins[i].0 == 1 {
            bins[i].1 = p.0;
        }
    }
    bins.sort_unstable_by_key(|(count, col)| (std::cmp::Reverse(*count), *col));
    let mut palette = Vec::<Color>::new();
    for (count, c) in bins {
        if count == 0 || palette.len() >= 10 {
            break;
        }
        if palette.iter().any(|old| {
            (0..3)
                .map(|i| (old[i] as i32 - c[i] as i32).pow(2))
                .sum::<i32>()
                < 34 * 34
        }) {
            continue;
        }
        palette.push(c);
    }
    palette
}

struct Reference {
    original: image::RgbaImage,
    preview: egui::ColorImage,
    colors: Vec<Color>,
}
impl Reference {
    fn open(path: &std::path::Path) -> Result<Self, ()> {
        let img = crate::decode_bounded_avatar(path.to_str().ok_or(())?).ok_or(())?;
        let small = if img.width().max(img.height()) > 2048 {
            img.thumbnail(2048, 2048).into_rgba8()
        } else {
            img.to_rgba8()
        };
        let preview = egui::ColorImage::from_rgba_unmultiplied(
            [small.width() as _, small.height() as _],
            small.as_raw(),
        );
        let colors = extract(&small);
        Ok(Self {
            original: img.into_rgba8(),
            preview,
            colors,
        })
    }
}
type Pick = Result<Option<Reference>, ()>;
struct Board {
    pixels: image::RgbaImage,
    texture: egui::TextureHandle,
    colors: Vec<Color>,
    zoom: f32,
    pan: Vec2,
    flip: bool,
}
fn pixel(rect: Rect, at: Pos2, flip: bool, (w, h): (u32, u32)) -> Option<(u32, u32)> {
    if !rect.contains(at) || w == 0 || h == 0 || rect.width() <= 0. || rect.height() <= 0. {
        return None;
    }
    let uv = (at - rect.min) / rect.size();
    let x = ((uv.x * w as f32) as u32).min(w - 1);
    let y = ((uv.y * h as f32) as u32).min(h - 1);
    Some((if flip { w - 1 - x } else { x }, y))
}
impl Board {
    fn show(&mut self, ui: &mut Ui, lang: AppLang, color: &mut Color) -> bool {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        ui.horizontal_wrapped(|ui| {
            if ui.button(t("Fit", "ملاءمة")).clicked() {
                self.zoom = 1.;
                self.pan = Vec2::ZERO;
            }
            ui.toggle_value(&mut self.flip, t("Mirror", "اعكس"));
            ui.add(
                egui::Slider::new(&mut self.zoom, 1.0..=8.)
                    .suffix("×")
                    .logarithmic(true),
            );
        });
        let size = Vec2::new(
            ui.available_width().max(145.),
            (ui.available_height() - 100.).clamp(96., 800.),
        );
        let (viewport, res) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let image = self.texture.size_vec2();
        let fit = (size.x / image.x).min(size.y / image.y);
        if res.hovered() {
            let wheel = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            if wheel != 0. {
                let old = self.zoom;
                self.zoom = (old * (wheel * 0.005).exp()).clamp(1., 8.);
                if let Some(p) = res.hover_pos() {
                    let delta = p - viewport.center();
                    self.pan = delta - (delta - self.pan) * (self.zoom / old);
                }
            }
        }
        if res.dragged() {
            self.pan += res.drag_delta();
        }
        let draw = image * fit * self.zoom;
        let limit = ((draw - size) * 0.5).max(Vec2::ZERO);
        self.pan = self.pan.max(-limit).min(limit);
        let rect = Rect::from_center_size(viewport.center() + self.pan, draw);
        let paint = ui.painter_at(viewport);
        paint.rect_filled(viewport, 5., Color32::from_gray(23));
        let uv = if self.flip {
            Rect {
                min: Pos2::new(1., 0.),
                max: Pos2::new(0., 1.),
            }
        } else {
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.))
        };
        paint.image(self.texture.id(), rect, uv, Color32::WHITE);
        let mut picked = false;
        if let Some((x, y)) = res
            .hover_pos()
            .and_then(|p| pixel(rect, p, self.flip, self.pixels.dimensions()))
        {
            let c = self.pixels.get_pixel(x, y).0;
            if res.clicked() && c[3] > 0 {
                *color = c;
                picked = true;
            }
            res.on_hover_cursor(egui::CursorIcon::Crosshair)
                .on_hover_text(encode(c));
        }
        ui.small(t(
            "Click to sample • Drag to pan • Scroll to zoom",
            "اضغط لاختيار لون، اسحب للتحريك، ولف العجلة للتكبير",
        ));
        swatches(ui, &self.colors, color) || picked
    }
}

#[derive(Default)]
pub(crate) struct Studio {
    hex: String,
    hex_source: Option<Color>,
    pub show_reference: bool,
    image: Option<Board>,
    loading: Option<mpsc::Receiver<Pick>>,
    error: bool,
    pub compact: bool,
    hint: Option<(String, f64, bool)>,
    pub hold: Hold,
    pub docks: Option<(bool, bool)>,
}
impl Studio {
    pub(crate) fn feedback(&mut self, ctx: &Context, body: &str, problem: bool) {
        self.hint = Some((body.into(), ctx.input(|i| i.time), problem));
        ctx.request_repaint();
    }
    pub(crate) fn show_feedback(&mut self, ctx: &Context) {
        let Some((msg, at, problem)) = &self.hint else {
            return;
        };
        let age = (ctx.input(|i| i.time) - *at).max(0.);
        if age >= 3.2 {
            self.hint = None;
            return;
        }
        // A paint-only overlay never steals a pen press from the canvas.
        let paint = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("painting-feedback"),
        ));
        let screen = ctx.screen_rect();
        let accent = if *problem {
            crate::studio_ui::ROSE
        } else {
            Color32::from_rgb(106, 231, 201)
        };
        let alpha = (age / 0.14).min((3.2 - age) / 0.25).clamp(0., 1.) as f32;
        let c = accent.gamma_multiply(alpha);
        let label = paint.layout(
            msg.clone(),
            egui::FontId::proportional(14.),
            c,
            (screen.width() - 58.).max(120.),
        );
        let center = Pos2::new(screen.center().x, screen.top() + 84. - (1. - alpha) * 9.);
        let card = Rect::from_center_size(center, label.size() + Vec2::new(28., 17.));
        paint.rect_filled(
            card,
            10.,
            Color32::from_rgb(34, 29, 29).gamma_multiply(alpha),
        );
        paint.rect_stroke(card, 10., egui::Stroke::new(1_f32, c.gamma_multiply(0.55)));
        paint.galley(center - label.size() * 0.5, label, c);
        if alpha < 1. {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((2.95 - age).max(0.)));
        }
    }
    fn choose(&mut self, ctx: &Context) {
        if self.loading.is_some() {
            return;
        }
        self.error = false;
        let wake = ctx.clone();
        let (tx, rx) = mpsc::channel();
        let result = std::thread::Builder::new()
            .name("Stick reference".into())
            .spawn(move || {
                let selected = rfd::FileDialog::new()
                    .add_filter("Reference", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
                    .pick_file();
                let _ = tx.send(selected.as_deref().map(Reference::open).transpose());
                wake.request_repaint();
            });
        match result {
            Ok(_) => self.loading = Some(rx),
            Err(_) => self.error = true,
        }
    }
    pub fn show(&mut self, ctx: &Context, lang: AppLang, c: &mut Color, options: &mut Choices) {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                }
                result => {
                    self.loading = None;
                    match result {
                        Ok(Ok(Some(pic))) => {
                            self.image = Some(Board {
                                pixels: pic.original,
                                texture: ctx.load_texture(
                                    "Reference",
                                    pic.preview,
                                    egui::TextureOptions::LINEAR,
                                ),
                                colors: pic.colors,
                                zoom: 1.,
                                pan: Vec2::ZERO,
                                flip: false,
                            });
                        }
                        Ok(Ok(None)) => {}
                        _ => self.error = true,
                    }
                }
            }
        }
        if !self.show_reference {
            return;
        }
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let mut open = true;
        egui::Window::new(t("Reference board", "صورة مرجعية"))
            .id(egui::Id::new("local-reference"))
            .open(&mut open)
            .default_size(Vec2::new(305., 368.))
            .min_size(Vec2::new(170., 168.))
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            self.loading.is_none(),
                            egui::Button::new(t("Choose image", "اختار صورة")),
                        )
                        .clicked()
                    {
                        self.choose(ctx);
                    }
                    if self.loading.is_some() {
                        ui.spinner();
                    }
                    if self.image.is_some() && ui.button(t("Remove", "إزالة")).clicked() {
                        self.image = None;
                    }
                });
                if self.error {
                    ui.colored_label(
                        crate::studio_ui::ROSE,
                        t(
                            "Unable to open. Limit 32 MB, 16 MP.",
                            "تعذّر الفتح. الحد ٣٢ ميجا و١٦ ميجابكسل.",
                        ),
                    );
                }
                if let Some(board) = &mut self.image {
                    if board.show(ui, lang, c) {
                        options.used(*c);
                    }
                } else {
                    ui.label(t(
                        "Private reference. Never exported or sent to the room.",
                        "الصورة عندك بس، مش بتظهر في التصدير أو عند حد في الغرفة.",
                    ));
                    ui.allocate_space(ui.available_size().max(Vec2::splat(1.)));
                }
            });
        self.show_reference = open;
        if !open {
            self.loading = None;
            self.image = None;
            self.error = false;
        }
    }
}

#[derive(Default)]
pub(crate) struct Hold {
    point: Option<(Pos2, f64)>,
    pub preview: Option<Stroke>,
    attempted: bool,
}
impl Hold {
    pub fn finish(
        &mut self,
        last: Option<&crate::project::StrokePoint>,
        scale: f32,
    ) -> Option<Stroke> {
        let held = std::mem::take(self);
        let last = last?;
        let (anchor, _) = held.point?;
        if anchor.distance(Pos2::new(last.x, last.y)) * scale > 4. {
            return None;
        }
        held.preview
    }
    pub fn update(&mut self, stroke: Option<&Stroke>, now: f64, scale: f32, ctx: &Context) {
        let Some(s) = stroke.filter(|s| s.points.len() >= 4) else {
            *self = Self::default();
            return;
        };
        let end = s.points.last().unwrap();
        let pos = Pos2::new(end.x, end.y);
        if self
            .point
            .is_none_or(|(anchor, _)| anchor.distance(pos) * scale > 3.)
        {
            self.point = Some((pos, now));
            self.attempted = false;
            self.preview = None;
        }
        if self.attempted {
            return;
        }
        let wait = 0.55 - (now - self.point.unwrap().1);
        if wait > 0. {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait.min(0.55)));
            return;
        }
        self.attempted = true;
        if let Some(shape) = crate::drawing_power::recognize_smart_shape(&s.points) {
            let mut copy = s.clone();
            copy.points = shape.points;
            self.preview = Some(copy);
        }
    }
}

impl StickApp {
    pub(crate) fn color_tools(&mut self, ui: &mut Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let current = self.brush_color;
        if self.paint.hex_source != Some(current) {
            self.paint.hex = encode(current);
            self.paint.hex_source = Some(current);
        }
        ui.horizontal_wrapped(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.paint.hex)
                    .char_limit(9)
                    .desired_width(82.),
            );
            let valid = decode(&self.paint.hex);
            let apply = ui
                .add_enabled(valid.is_some(), egui::Button::new(t("Apply", "تطبيق")))
                .clicked()
                || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if let Some(c) = valid.filter(|_| apply) {
                self.brush_color = c;
                self.config.paint.used(c);
            }
            if ui.button(t("Copy HEX", "نسخ HEX")).clicked() {
                ui.ctx().copy_text(encode(current));
            }
            let pinned = self.config.paint.favorites.contains(&current);
            if ui
                .button(if pinned {
                    t("Unpin", "فك التثبيت")
                } else {
                    t("Pin", "تثبيت")
                })
                .clicked()
            {
                let pins = &mut self.config.paint.favorites;
                if pinned {
                    pins.retain(|c| *c != current);
                } else {
                    remember(pins, current, 12);
                }
                self.config.save();
            }
        });
        if !self.config.paint.favorites.is_empty() {
            ui.small(t("Pinned", "المثبتة"));
            swatches(ui, &self.config.paint.favorites, &mut self.brush_color);
        }
        if !self.config.paint.recent.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.small(t("Recent colors", "آخر الألوان"));
                if ui.small_button(t("Clear", "مسح")).clicked() {
                    self.config.paint.recent.clear();
                    self.config.save();
                }
            });
            swatches(ui, &self.config.paint.recent, &mut self.brush_color);
        }
        if ui.button(t("Reference board", "صورة مرجعية")).clicked() {
            self.paint.show_reference = true;
            self.extras.picker_open = false;
        }
    }

    pub(crate) fn mask_controls(&mut self, ui: &mut Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        ui.label(t(
            "Clip brush to visible pixels",
            "تحديد حدود التلوين من البكسلات الظاهرة",
        ));
        ui.horizontal_wrapped(|ui| {
            for (offset, en, ar) in [
                (0, "This layer", "اللير الحالي"),
                (1, "Layer below", "اللير اللي تحته"),
            ] {
                if ui
                    .add_enabled(
                        self.active_layer_idx + offset < self.project.layers.len(),
                        egui::Button::new(t(en, ar)),
                    )
                    .clicked()
                {
                    let mask = self.alpha_selection(self.active_layer_idx + offset, ui.ctx());
                    let failed = mask.is_err();
                    match mask {
                        Ok(()) => {
                            self.active_tool_ui = ActiveToolUI::Brush;
                            self.extras.picker_open = false;
                            self.status_message = t(
                                "Mask set • Ctrl+D to release",
                                "التحديد جاهز، Ctrl+D لإلغائه",
                            );
                        }
                        Err(msg) => self.status_message = msg,
                    }
                    self.paint.feedback(ui.ctx(), &self.status_message, failed);
                }
            }
            if self.pixel_selection.is_some() && ui.button(t("Release", "إلغاء")).clicked() {
                self.clear_cel_selection();
            }
        });
        ui.small(t(
            "Samples this frame once. Ctrl+D clears the selection.",
            "بياخد حدود الفريم الحالي مرة واحدة. Ctrl+D لإلغاء التحديد.",
        ));
    }
    fn alpha_selection(&mut self, index: usize, ctx: &Context) -> Result<(), String> {
        let lang = self.config.lang;
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        if self.is_active_layer_locked() || self.editing_symbol_name.is_some() {
            return Err(t("Choose an editable layer.", "اختار لير قابل للرسم."));
        }
        let p = &self.project;
        let Some(_) = p.layers.get(index).filter(|l| {
            l.visible
                && !l.is_guide
                && !l.is_pose_rig
                && l.opacity > 0.
                && self.current_frame <= l.end_frame()
        }) else {
            return Err(t("Select a visible layer.", "اختار لير ظاهر."));
        };
        let mut mask = crate::pixel_selection::PixelSelection::empty(p.width, p.height)
            .ok_or_else(|| t("Selection limit is 16 MP.", "حد التحديد ١٦ ميجابكسل."))?;
        let image =
            crate::exporter::render_filtered_frame(p, self.current_frame, true, [0; 4], |i, _| {
                i == index
            });
        if !mask.read_coverage(image.data()) {
            return Err(t(
                "No visible pixels or too many mixed edges.",
                "مفيش بكسلات ظاهرة أو الحواف المختلطة كتير.",
            ));
        }
        self.clear_cel_selection();
        self.pixel_selection = Some(mask);
        self.pixel_selection_context = Some(self.selection_context());
        self.refresh_pixel_selection_preview(ctx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn color_tools_respect_alpha_and_caps() {
        for c in [[16, 31, 255, 255], [50, 200, 1, 0]] {
            assert_eq!(decode(&encode(c)), Some(c));
        }
        assert_eq!(decode(" #abc "), Some([170, 187, 204, 255]));
        assert_eq!(decode("#0f08"), Some([0, 255, 0, 136]));
        for raw in ["#12", "XYZ", "##FFFA", "أحمر"] {
            assert_eq!(decode(raw), None);
        }
        let mut c = Choices::default();
        for i in 0..44 {
            c.used([i, 45, 55, 255]);
        }
        c.used([30, 45, 55, 255]);
        assert_eq!(c.recent.len(), 30);
        assert_eq!(c.recent[0][0], 30);
        assert_eq!(c.recent.iter().filter(|p| p[0] == 30).count(), 1);
    }
    #[test]
    fn reference_mirror_and_sample_follow_the_viewport() {
        let r = Rect::from_min_size(Pos2::new(12., 30.), Vec2::new(100., 80.));
        assert_eq!(pixel(r, Pos2::new(12., 31.), true, (20, 10)), Some((19, 0)));
        assert_eq!(pixel(r, r.max, false, (20, 10)), Some((19, 9)));
        assert_eq!(pixel(r, Pos2::ZERO, false, (20, 10)), None);
        let mut img = image::RgbaImage::new(4, 1);
        for i in 0..3 {
            img.put_pixel(i, 0, image::Rgba([200, 0, 1, 255]));
        }
        assert_eq!(extract(&img), vec![[200, 0, 1, 255]]);
    }
    #[test]
    fn hold_snaps_after_pause_and_moving_again_cancels_it() {
        let mut h = Hold::default();
        let ctx = Context::default();
        let mut s: Stroke = serde_json::from_str("{}").unwrap();
        s.points = (0..10)
            .map(|i| crate::project::StrokePoint {
                x: i as f32 * 4.,
                y: 1.,
                pressure: 1.,
            })
            .collect();
        h.update(Some(&s), 2., 1., &ctx);
        assert!(h.preview.is_none());
        h.update(Some(&s), 2.6, 1., &ctx);
        assert_eq!(h.preview.as_ref().unwrap().points.len(), 2);
        s.points.last_mut().unwrap().y += 12.;
        h.update(Some(&s), 2.65, 1., &ctx);
        assert!(h.preview.is_none());
        h.update(Some(&s), 3.25, 1., &ctx);
        assert!(h.finish(s.points.last(), 1.).is_none());
    }
    #[test]
    fn clip_from_layer_below_changes_only_top_ink_and_respects_undo() {
        let ctx = Context::default();
        let mut app = StickApp::new(&ctx);
        app.project = crate::AniProject::default();
        app.project.width = 64;
        app.project.height = 64;
        app.active_layer_idx = 0;
        app.current_frame = 1;
        app.active_tool_ui = ActiveToolUI::Brush;
        let mut s: Stroke = serde_json::from_str("{}").unwrap();
        s.opacity = 1.;
        s.base_width = 12.;
        s.color = [255, 0, 0, 255];
        let pt = |x, y| crate::project::StrokePoint { x, y, pressure: 1. };
        s.points = vec![pt(32., 4.), pt(32., 58.)];
        app.project.layers.insert(0, app.project.layers[0].clone());
        app.project.layers[1]
            .keyframes
            .entry(1)
            .or_default()
            .strokes
            .push(s.clone());
        let original = app.project.layers.clone();
        app.alpha_selection(1, &ctx).unwrap();
        s.color = [0, 0, 255, 255];
        s.points = vec![pt(4., 32.), pt(58., 32.)];
        app.commit_stroke_with_symmetry(s, 2.);
        let image =
            crate::exporter::render_filtered_frame(&app.project, 1, true, [0; 4], |i, _| i == 0);
        assert_eq!(image.pixel(6, 32).unwrap().alpha(), 0);
        assert_eq!(image.pixel(32, 32).unwrap().blue(), 255);
        assert_eq!(app.project.layers[1], original[1]);
        app.undo();
        assert_eq!(app.project.layers, original);
    }
    #[test]
    fn reference_does_not_change_project_or_fill_workspace() {
        for lang in [AppLang::English, AppLang::Arabic] {
            let ctx = Context::default();
            let mut app = StickApp::new(&ctx);
            let before = app.project.clone();
            let pixels = image::RgbaImage::from_pixel(10, 10, image::Rgba([100, 30, 40, 255]));
            let texture = ctx.load_texture(
                "ref",
                egui::ColorImage::new([10, 10], Color32::RED),
                egui::TextureOptions::LINEAR,
            );
            app.paint.image = Some(Board {
                pixels,
                texture,
                colors: vec![[255, 0, 0, 255]; 10],
                zoom: 1.,
                pan: Vec2::ZERO,
                flip: false,
            });
            app.paint.show_reference = true;
            for _ in 0..8 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000., 720.))),
                        ..Default::default()
                    },
                    |ctx| {
                        app.paint
                            .show(ctx, lang, &mut app.brush_color, &mut app.config.paint)
                    },
                );
            }
            let r = ctx
                .memory(|m| m.area_rect(egui::Id::new("local-reference")))
                .unwrap();
            assert!(r.width() < 500. && r.height() < 600., "{r:?}");
            assert_eq!(app.project, before);
        }
    }
    #[test]
    fn automatic_mode_considers_canvas_and_processor() {
        assert!(Preview::Auto.light((900, 900), 2));
        assert!(Preview::Auto.light((4000, 3000), 12));
        assert!(!Preview::Quality.light((4000, 3000), 1));
        assert!(!Preview::Auto.light((1280, 720), 8));
    }
}
