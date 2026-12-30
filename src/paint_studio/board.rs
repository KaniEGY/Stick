//! Private reference desk. World units are independent of both canvas and window DPI.
use super::*;
use crate::studio_ui::{action, Icon, MINT, ROSE, SKY};

pub(super) const LIMIT: usize = 16;
struct Card {
    pixels: image::RgbaImage,
    texture: egui::TextureHandle,
    colors: Vec<Color>,
    rect: Rect,
    flip: bool,
}

#[derive(Default)]
pub(super) struct Board {
    cards: Vec<Card>, // Back to front; the last card is selected.
    offset: Vec2,
    scale: f32,
    moving: bool,
    fit: bool,
    locked: bool,
}

impl Board {
    pub fn remaining(&self) -> usize {
        LIMIT - self.cards.len()
    }

    pub fn insert(&mut self, ctx: &Context, pic: Reference) {
        if self.remaining() == 0 {
            return;
        }
        let texture = ctx.load_texture(
            "Private reference",
            pic.preview,
            egui::TextureOptions::LINEAR,
        );
        let px = texture.size_vec2();
        let size = px * (260. / px.max_elem());
        let mut top_left = Pos2::ZERO;
        // Find a free slot without reflowing any manually positioned cards.
        while let Some(other) = self.cards.iter().find(|c| {
            c.rect
                .expand(6.)
                .intersects(Rect::from_min_size(top_left, size))
        }) {
            top_left.x = other.rect.right() + 14.;
            if top_left.x > 830. {
                top_left.x = 0.;
                top_left.y += 274.;
            }
        }
        self.cards.push(Card {
            pixels: pic.original,
            texture,
            colors: pic.colors,
            rect: Rect::from_min_size(top_left, size),
            flip: false,
        });
        self.fit = true;
        self.moving = false;
    }
    pub fn toolbar(&mut self, ui: &mut Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        if self.cards.is_empty() {
            return;
        }
        if action(
            ui,
            Icon::Fit,
            t(
                "Fit all · double-click empty space",
                "عرض الكل • ضغطتين في الفراغ",
            ),
            SKY,
            true,
            false,
        )
        .clicked()
        {
            self.fit = true;
        }
        if ui
            .toggle_value(&mut self.locked, t("Lock", "تثبيت"))
            .on_hover_text(t(
                "Pan without moving images",
                "حرّك اللوحة من غير ما تنقل الصور",
            ))
            .clicked()
        {
            self.moving = false;
        }
        if let Some(c) = self.cards.last_mut() {
            ui.toggle_value(&mut c.flip, t("Mirror", "اعكس"));
        }
        if action(
            ui,
            Icon::Delete,
            t("Remove selected", "حذف المحددة"),
            ROSE,
            !self.locked,
            false,
        )
        .clicked()
        {
            if let Some(c) = self.cards.pop() {
                crate::menu_motion::retire(ui.ctx(), c.texture);
                self.moving = false;
                self.fit = true;
            }
        }
        ui.small(format!("{}/{}", self.cards.len(), LIMIT));
    }
    fn fit_all(&mut self, view: Rect) {
        let bounds = self
            .cards
            .iter()
            .fold(Rect::NOTHING, |r, c| r.union(c.rect));
        if bounds.is_positive() {
            self.scale = ((view.size() - Vec2::splat(22.)) / bounds.size().max(Vec2::splat(1.)))
                .min_elem()
                .clamp(0.0001, 12.);
            self.offset = -bounds.center().to_vec2() * self.scale;
        }
        self.fit = false;
    }
    fn pick(&self, at: Pos2) -> Option<usize> {
        self.cards.iter().rposition(|c| c.rect.contains(at))
    }
    fn select(&mut self, index: usize) {
        let c = self.cards.remove(index);
        self.cards.push(c);
    }
    fn transform(&mut self, view: Rect, at: Pos2, factor: f32, individual: bool) {
        let relative = at - view.center();
        let world = ((relative - self.offset) / self.scale).to_pos2();
        if individual && !self.locked {
            if let Some(i) = self.pick(world) {
                self.select(i);
                let rect = &mut self.cards.last_mut().unwrap().rect;
                let size = rect.size().max_elem();
                let ratio = (size * factor).clamp(24., 4096.) / size;
                *rect =
                    Rect::from_min_size(world + (rect.min - world) * ratio, rect.size() * ratio);
                return;
            }
        }
        self.scale = (self.scale * factor).clamp(0.0001, 32.);
        self.offset = relative - world.to_vec2() * self.scale;
    }
    pub fn show(&mut self, ui: &mut Ui, lang: AppLang, color: &mut Color) -> bool {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let rows = (10. / (ui.available_width() / 26.).floor().max(1.)).ceil();
        let size = Vec2::new(
            ui.available_width().max(160.),
            (ui.available_height() - rows * 27. - 12.).max(88.),
        );
        let (view, res) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let paint = ui.painter_at(view);
        paint.rect_filled(view, 5., Color32::from_rgb(21, 23, 29));
        if self.cards.is_empty() {
            crate::studio_ui::icon(
                &paint,
                view.center() - egui::vec2(0., 14.),
                33.,
                Icon::Reference,
                SKY,
            );
            paint.text(
                view.center() + egui::vec2(0., 16.),
                egui::Align2::CENTER_CENTER,
                t("Local only · add images", "ضيف صور • بتظهر لك بس"),
                egui::FontId::proportional(13.),
                Color32::LIGHT_GRAY,
            );
            return false;
        }
        if self.fit || self.scale <= 0. {
            self.fit_all(view);
        }
        if let Some(pos) = res.hover_pos() {
            let (delta, zoom, ctrl) =
                ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta(), i.modifiers.ctrl));
            let factor = (zoom * (delta * 0.005).exp()).clamp(0.45, 2.2);
            if factor != 1. {
                self.transform(view, pos, factor, ctrl);
            }
        }
        let world = |at: Pos2| ((at - view.center() - self.offset) / self.scale).to_pos2();
        let mut sample = None;
        if res.drag_started() {
            let hit = ui
                .input(|i| i.pointer.press_origin())
                .and_then(|p| self.pick(world(p)));
            self.moving = !self.locked
                && res.dragged_by(egui::PointerButton::Primary)
                && !ui.input(|i| i.key_down(egui::Key::Space))
                && hit.is_some();
            if let Some(i) = hit.filter(|_| self.moving) {
                self.select(i);
            }
        } else if res.clicked() {
            if let Some(at) = res.interact_pointer_pos().map(world) {
                if let Some(i) = self.pick(at) {
                    self.select(i);
                    let c = self.cards.last().unwrap();
                    if let Some((x, y)) = pixel(c.rect, at, c.flip, c.pixels.dimensions()) {
                        sample = Some(c.pixels.get_pixel(x, y).0);
                    }
                } else if res.double_clicked() {
                    self.fit_all(view);
                }
            }
        }
        if res.dragged() {
            if self.moving {
                let card = self.cards.last_mut().unwrap();
                card.rect = card.rect.translate(res.drag_delta() / self.scale);
            } else {
                self.offset += res.drag_delta();
            }
        } else {
            self.moving = false;
        }
        let origin = view.center() + self.offset;
        for (i, card) in self.cards.iter().enumerate() {
            let draw = Rect::from_min_size(
                origin + card.rect.min.to_vec2() * self.scale,
                card.rect.size() * self.scale,
            );
            if !draw.intersects(view) {
                continue;
            }
            let uv = if card.flip {
                Rect {
                    min: egui::pos2(1., 0.),
                    max: egui::pos2(0., 1.),
                }
            } else {
                Rect::from_min_max(Pos2::ZERO, egui::pos2(1., 1.))
            };
            crate::menu_motion::pin(ui.ctx(), &card.texture);
            paint.image(card.texture.id(), draw, uv, Color32::WHITE);
            if i + 1 == self.cards.len() {
                paint.rect_stroke(draw.expand(2.), 2., egui::Stroke::new(1_f32, MINT));
            }
        }
        if res.hovered() || res.dragged() {
            ui.ctx().set_cursor_icon(if res.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
        }
        let picked = sample.is_some_and(|c| c[3] != 0);
        if let Some(c) = sample.filter(|_| picked) {
            *color = c;
        }
        swatches(ui, &self.cards.last().unwrap().colors, color) || picked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cards_have_separate_transforms_and_zoom_stays_under_pointer() {
        let ctx = Context::default();
        let mut b = Board::default();
        for _ in 0..LIMIT + 1 {
            b.insert(
                &ctx,
                Reference {
                    original: image::RgbaImage::new(20, 10),
                    preview: egui::ColorImage::new([20, 10], Color32::RED),
                    colors: vec![],
                },
            );
        }
        assert_eq!(b.cards.len(), LIMIT);
        let view = Rect::from_min_size(Pos2::ZERO, Vec2::new(520., 380.));
        b.fit_all(view);
        let fixed = b.cards[1].rect;
        let world = b.cards[0].rect.center();
        let pos = view.center() + b.offset + world.to_vec2() * b.scale;
        b.transform(view, pos, 1.5, false);
        assert!((view.center() + b.offset + world.to_vec2() * b.scale).distance(pos) < 0.01);
        b.transform(view, pos, 1.8, true);
        assert_eq!(b.cards[0].rect, fixed);
        assert!((b.cards.last().unwrap().rect.width() - 468.).abs() < 0.01);
        assert_eq!(b.pick(world), Some(LIMIT - 1));
        b.locked = true;
        b.transform(view, pos, 2., true);
        assert!((b.cards.last().unwrap().rect.width() - 468.).abs() < 0.01);
    }
}
