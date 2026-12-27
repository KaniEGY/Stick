//! Pinned invitations live only in local settings. A pin is an address,
//! not proof that a room is available, nor permission to enter.
use crate::{egui, online_invite, tr, AppLang, StickApp};
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Serialize, Deserialize, Debug, PartialEq)]
pub(crate) struct Pins(Vec<(String, String)>);
impl Pins {
    fn canonical(text: &str) -> Option<String> {
        let v = online_invite::parse_invite(text).ok()?;
        online_invite::make_invite(&v.address, &v.code, v.animation).ok()
    }
    fn toggle(&mut self, text: &str, title: &str) {
        let Some(link) = Self::canonical(text) else {
            return;
        };
        if let Some(i) = self.0.iter().position(|(key, _)| key == &link) {
            self.0.remove(i);
        } else {
            let name = title
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(48)
                .collect();
            self.0.insert(0, (link, name));
            self.0.truncate(12);
        }
    }
}

impl StickApp {
    pub(crate) fn pin_invite(&mut self, ui: &mut egui::Ui, lang: AppLang, text: &str, title: &str) {
        let Some(link) = Pins::canonical(text) else {
            return;
        };
        let pinned = self.config.room_pins.0.iter().any(|(url, _)| url == &link);
        let tip = if pinned {
            tr(lang, "Remove saved invite", "شيل الدعوة المحفوظة")
        } else {
            tr(
                lang,
                "Save invitation on this device · no password",
                "احفظ الدعوة على الجهاز من غير كلمة السر",
            )
        };
        let (area, button) = ui.allocate_exact_size(egui::Vec2::splat(24.), egui::Sense::click());
        let accent = if pinned || button.hovered() {
            crate::studio_ui::SKY
        } else {
            egui::Color32::LIGHT_GRAY
        };
        let outer = if button.hovered() { 11. } else { 9. };
        let points: Vec<_> = (0..10)
            .map(|i| {
                let angle = std::f32::consts::PI * (0.2 * i as f32 - 0.5);
                area.center()
                    + egui::Vec2::angled(angle) * if i % 2 == 0 { outer } else { outer * 0.48 }
            })
            .collect();
        if pinned {
            for i in 0..10 {
                ui.painter().add(egui::Shape::convex_polygon(
                    vec![area.center(), points[i], points[(i + 1) % 10]],
                    accent,
                    egui::Stroke::NONE,
                ));
            }
        }
        ui.painter().add(egui::Shape::closed_line(
            points,
            egui::Stroke::new(1.5_f32, accent),
        ));
        if button
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tip)
            .clicked()
        {
            self.config.room_pins.toggle(&link, title);
            self.config.save();
        }
    }

    fn choose_pin(&mut self, index: usize) {
        let Some((link, _)) = self.config.room_pins.0.get(index) else {
            return;
        };
        let Some(valid) = Pins::canonical(link) else {
            return;
        };
        self.online_password.clear();
        self.online_invite_input = valid;
        self.online_message.clear();
    }

    pub(crate) fn saved_invites(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let current = self.online_invite_input.clone();
        let mut choose = None;
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            if Pins::canonical(&current).is_some() {
                self.pin_invite(ui, lang, &current, "");
                ui.small(t("Save on this device", "حفظ على الجهاز"));
            }
            if !self.config.room_pins.0.is_empty() {
                ui.menu_button(
                    t("Saved invitations", "الدعوات المحفوظة"),
                    |ui| {
                        ui.set_max_width(324.);
                        ui.small(t(
                            "No passwords saved. A closed room may need a new link.",
                            "كلمات السر مش بتتحفظ. لو الغرفة اتقفلت ممكن تحتاج دعوة جديدة.",
                        ));
                        for (index, (url, title)) in
                            self.config.room_pins.0.iter().take(12).enumerate()
                        {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .small_button("✕")
                                    .on_hover_text(t("Remove", "حذف"))
                                    .clicked()
                                {
                                    remove = Some(index);
                                    ui.close_menu();
                                }
                                if let Ok(invite) = online_invite::parse_invite(url) {
                                    let mode = if invite.animation {
                                        t("Animation", "أنيميشن")
                                    } else {
                                        t("Drawing", "رسم")
                                    };
                                    let name = format!(
                                        "#{}  {}   {}",
                                        invite.code,
                                        mode,
                                        crate::fix_ar(title)
                                    );
                                    if ui
                                        .selectable_label(current == *url, name)
                                        .on_hover_text(invite.address)
                                        .clicked()
                                    {
                                        choose = Some(index);
                                        ui.close_menu();
                                    }
                                }
                            });
                        }
                    },
                );
            }
        });
        if let Some(i) = choose {
            self.choose_pin(i);
        }
        if let Some(i) = remove {
            self.config.room_pins.0.remove(i);
            self.config.save();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opt_in_links_are_canonical_bounded_local_and_do_not_connect() {
        let mut app = StickApp::new(&egui::Context::default());
        app.config.room_pins = Pins::default();
        for i in 1..=15 {
            let url =
                online_invite::make_invite("private.example.invalid", &format!("{i:08}"), false)
                    .unwrap();
            app.config.room_pins.toggle(&url, "مرسم");
        }
        app.config.room_pins.toggle(
            "stick://join?address=bad&mode=drawing&code=12345678&password=secret",
            "",
        );
        assert_eq!(app.config.room_pins.0.len(), 12);
        assert!(app
            .config
            .room_pins
            .0
            .iter()
            .all(|(link, _)| !link.contains("secret")));
        app.online_password = "old".into();
        app.choose_pin(0);
        assert_eq!(
            online_invite::parse_invite(&app.online_invite_input)
                .unwrap()
                .code,
            "00000015"
        );
        assert!(app.online_password.is_empty());
        assert!(app.online_session.is_none());
        let profile = app.config.portable_json().unwrap();
        assert!(!profile.contains("private.example.invalid"));
        assert_eq!(
            crate::AppConfig::import_portable_json(&profile, &app.config)
                .unwrap()
                .room_pins,
            app.config.room_pins
        );
        app.config.room_pins.toggle(&app.online_invite_input, "");
        assert_eq!(app.config.room_pins.0.len(), 11);
    }
}
