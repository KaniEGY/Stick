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
#[derive(Default)]
pub struct Editor {
    custom: Option<Mark>,
}
impl Mark {
    fn color(&self) -> C {
        C::from_rgb(self.rgb[0], self.rgb[1], self.rgb[2])
    }
    pub fn paint(&self, ui: &Ui, r: Rect) {
        let p = ui.painter();
        let c = r.center();
        let h = (r.width().min(r.height()) * 0.39).clamp(2., 7.);
        let color = self.color();
        let stroke = Stroke::new(1_f32, C::from_gray(22));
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
impl StickApp {
    pub fn mark_frames(&mut self, tag: Option<Mark>) {
        let mut targets = self.advanced_selected_cels.clone();
        if targets.is_empty() {
            targets.push(CelAddress {
                layer: self.active_layer_idx,
                frame: self.current_frame,
            });
        }
        targets.retain(|t| {
            self.owns(t.layer)
                && (1..=self.timeline_length).contains(&t.frame)
                && self.project.layers.get(t.layer).is_some_and(|l| {
                    !l.locked && !l.is_guide && l.annotations.get(&t.frame) != tag.as_ref()
                })
        });
        if targets.is_empty() {
            return;
        }
        self.save_undo_state();
        for t in targets {
            let notes = &mut self.project.layers[t.layer].annotations;
            if let Some(m) = &tag {
                notes.insert(t.frame, m.clone());
            } else {
                notes.remove(&t.frame);
            }
        }
        self.has_unsaved_changes = true;
    }
    pub fn tags_menu(&mut self, ui: &mut Ui, lang: AppLang) {
        let label = |en: &str, ar: &str| tr(lang, en, ar);
        ui.menu_button(label("Frame marks", "علامات الفريمات"), |ui| {
            ui.set_min_width(205.);
            ui.small(label(
                "Ctrl+click to mark several frames",
                "حدّد أكتر من فريم بالكنترول",
            ));
            let key = Mark {
                shape: 0,
                rgb: [255, 179, 61],
                label: "Key".into(),
            };
            let between = Mark {
                shape: 1,
                rgb: [96, 230, 205],
                label: "In-between".into(),
            };
            for (m, name) in [
                (key, label("Key pose", "كيه رئيسي")),
                (between, label("In-between", "إنبتوين")),
            ] {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(18., 18.), egui::Sense::hover());
                    m.paint(ui, r);
                    if ui.button(name).clicked() {
                        self.mark_frames(Some(m));
                        ui.close_menu();
                    }
                });
            }
            ui.separator();
            let m = self.extras.tags.custom.get_or_insert_with(|| Mark {
                shape: 2,
                rgb: [220, 140, 255],
                label: String::new(),
            });
            ui.add(
                egui::TextEdit::singleline(&mut m.label)
                    .char_limit(28)
                    .hint_text(label("Custom meaning", "معنى العلامة")),
            );
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut m.rgb);
                for shape in 0..5 {
                    let (r, res) = ui.allocate_exact_size(vec2(22., 22.), egui::Sense::click());
                    if res.clicked() {
                        m.shape = shape;
                    }
                    if shape == m.shape {
                        ui.painter().rect_filled(r, 4., C::from_gray(95));
                    }
                    Mark { shape, ..m.clone() }.paint(ui, r);
                }
            });
            let m = m.clone();
            if ui
                .button(label("Apply custom mark", "تطبيق العلامة المخصصة"))
                .clicked()
            {
                self.mark_frames(Some(m));
                ui.close_menu();
            }
            if ui.button(label("Clear marks", "مسح العلامات")).clicked() {
                self.mark_frames(None);
                ui.close_menu();
            }
            let mut marks = Vec::new();
            for tag in self
                .project
                .layers
                .iter()
                .flat_map(|l| l.annotations.values())
            {
                if !tag.label.is_empty() && !marks.contains(tag) {
                    marks.push(tag.clone());
                }
                if marks.len() == 16 {
                    break;
                }
            }
            for m in marks {
                if ui
                    .colored_label(m.color(), fix_ar(&m.label))
                    .interact(egui::Sense::click())
                    .clicked()
                {
                    self.mark_frames(Some(m));
                    ui.close_menu();
                    break;
                }
            }
        });
    }
}
