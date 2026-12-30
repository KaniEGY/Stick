use crate::{fix_ar, launcher_app_icon_texture, studio_ui, tr, AppLang, StickApp};
use egui::{vec2, Color32 as C, RichText};

pub fn frame() -> egui::Frame {
    egui::Frame::none()
        .fill(C::from_rgb(46, 36, 34))
        .stroke(egui::Stroke::new(1_f32, C::from_rgb(138, 98, 62)))
        .rounding(17.)
        .inner_margin(18.)
}

impl StickApp {
    pub(crate) fn artist_card(&self, ui: &mut egui::Ui, lang: AppLang) {
        let (level, xp, target) = self.user_profile.get_level_progress();
        let rank = self.user_profile.get_hunter_rank();
        let time = self.user_profile.format_playtime(lang == AppLang::Arabic);
        let photo = self
            .artist_avatar
            .clone()
            .unwrap_or_else(|| launcher_app_icon_texture(ui.ctx()));
        crate::menu_motion::pin(ui.ctx(), &photo);
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::Image::new((photo.id(), vec2(68., 68.))).rounding(16.));
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr(lang, "Artist studio", "نظام الفنان"))
                        .size(14.)
                        .color(studio_ui::SKY),
                );
                ui.label(
                    RichText::new(fix_ar(&self.user_profile.username))
                        .strong()
                        .size(21.)
                        .color(C::WHITE),
                );
                ui.label(
                    RichText::new(format!(
                        "{}  {}    /    {}",
                        tr(lang, "Level", "المستوى"),
                        level,
                        rank
                    ))
                    .strong()
                    .color(studio_ui::MINT),
                );
            });
        });
        ui.add_space(6.);
        ui.add(
            egui::ProgressBar::new((xp as f32 / target.max(1) as f32).clamp(0., 1.))
                .fill(C::from_rgb(150, 86, 38))
                .desired_width(ui.available_width())
                .text(format!("{xp} / {target} XP")),
        );
        ui.horizontal_wrapped(|ui| {
            for (value, label) in [
                (fix_ar(&time), tr(lang, "Studio time", "وقت الرسم")),
                (
                    self.user_profile.total_frames_drawn.to_string(),
                    tr(lang, "Frames", "الفريمات"),
                ),
                (
                    self.user_profile.total_painted_layers.to_string(),
                    tr(lang, "Layers", "الطبقات"),
                ),
            ] {
                egui::Frame::none()
                    .rounding(9.)
                    .inner_margin(9.)
                    .fill(C::from_rgb(65, 50, 43))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.small(label);
                            ui.label(
                                RichText::new(value)
                                    .color(studio_ui::SKY)
                                    .size(16.)
                                    .strong(),
                            );
                        });
                    });
            }
        });
    }
}
