//! The admin panel is separate from the audio menu. A local activation
//! reveals room eligibility; only a confirmed seat unlocks moderation.
use super::*;
use crate::collab::{AdminMessage, Staff};
use egui::{Color32, RichText};

#[derive(Default)]
pub(super) struct Panel {
    open: bool,
    draft: Option<Draft>,
    feedback: String,
}
struct Draft {
    id: u64,
    original: u32,
    next: u32,
    text: String,
}
impl Draft {
    fn new(p: &Participant) -> Self {
        Self {
            id: p.id,
            original: p.level,
            next: p.level,
            text: String::new(),
        }
    }
    fn message(&self) -> Option<Action> {
        let levels = (self.original != self.next).then_some((self.original, self.next));
        let text = self.text.trim();
        if !(crate::room_chat::valid(text) || (text.is_empty() && levels.is_some())) {
            return None;
        }
        Some(Action::Message {
            text: text.into(),
            levels,
        })
    }
}

impl Tools {
    pub(crate) fn receive_message(&mut self, note: AdminMessage, people: &[Participant]) {
        let sender = people
            .iter()
            .find(|m| m.id == note.actor)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("#{}", note.actor));
        if self.inbox.len() >= 16 {
            self.inbox.pop_front();
        }
        self.inbox.push_back((sender, note));
    }
    pub(super) fn admin_button(
        &mut self,
        ui: &mut Ui,
        lang: AppLang,
        s: &OnlineSession,
        staff: Option<&Staff>,
    ) {
        if staff.is_none() && !s.active_admin() {
            self.panel = Panel::default();
            return;
        }
        let title = RichText::new(tr(lang, "Admin", "الأدمن"))
            .strong()
            .color(Color32::GOLD);
        if ui
            .selectable_label(self.panel.open, title)
            .on_hover_text(tr(
                lang,
                "Room controls and system messages",
                "إدارة الروم ورسائل النظام",
            ))
            .clicked()
        {
            self.panel.open = !self.panel.open;
        }
    }
    fn panel_contents(
        &mut self,
        ui: &mut Ui,
        lang: AppLang,
        s: &OnlineSession,
        people: &[Participant],
        staff: Option<&Staff>,
    ) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let active = s.active_admin();
        if !s.internet || !s.rules.managed {
            ui.colored_label(
                Color32::GOLD,
                t(
                    "Stick management is off",
                    "إدارة Stick مش مفعّلة في الروم دي",
                ),
            );
            ui.label(t("For supervised rooms, select Internet and Allow Stick admin access at creation. Private rooms keep their own password and controls.",
                "للإشراف، اختار إنترنت وفعّل «السماح بإدارة Stick» وقت إنشاء الروم. الغرف الخاصة بتحتفظ بكلمة السر وصلاحياتها."));
            return;
        }
        if !active
            && !(s.can_activate_here()
                || (s.is_host && s.rules.active_admin.is_none() && s.rules.delegate.is_none()))
        {
            let msg = if s.rules.visitor == Some(s.member_id()) {
                t(
                    "A visitor cannot take control. Rejoin as admin.",
                    "الضيف المؤقت مش أدمن. ارجع واختار «دخول كأدمن».",
                )
            } else if s.rules.active_admin.is_some() || s.rules.delegate.is_some() {
                t("The admin seat is occupied.", "في حد مستلم الإدارة بالفعل.")
            } else {
                t(
                    "Wait for room permissions or update the host.",
                    "استنى وصول الصلاحيات أو حدّث جهاز المضيف.",
                )
            };
            ui.label(msg);
            return;
        }
        if !s.is_host || !active {
            let pending = self
                .takeover_since
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(10));
            let caption = if pending {
                t("Taking control…", "جاري الاستلام…")
            } else if s.is_host {
                t("Activate admin for this room", "تفعيل الأدمن للروم")
            } else {
                t("Take control", "استلام الروم")
            };
            if ui
                .add_enabled(
                    !pending,
                    egui::Button::new(RichText::new(caption).color(Color32::GOLD).strong()),
                )
                .clicked()
            {
                let result = if s.is_host {
                    staff
                        .ok_or_else(|| t("Activate first", "فعّل الكود الأول"))
                        .and_then(|role| s.claim_host_admin(role))
                } else {
                    s.take_control(staff)
                };
                match result {
                    Ok(()) => {
                        self.takeover_since = Some(std::time::Instant::now());
                        self.panel.feedback.clear();
                    }
                    Err(msg) => self.panel.feedback = msg,
                }
            }
            ui.small(t(
                "Everyone will be notified. No approval prompt.",
                "الكل هيشوف تنبيه بالاستلام من غير طلب موافقة.",
            ));
        } else {
            self.takeover_since = None;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(MINT, t("You manage this room", "الروم تحت إدارتك"));
                if let Some(p) = people.iter().find(|p| {
                    Some(p.id) == s.rules.former_host && p.id != 0 && Some(p.id) != s.rules.visitor
                }) {
                    if ui.button(t("Return hosting", "رجّع الاستضافة")).clicked() {
                        self.give_confirm = Some((p.id, p.name.clone()));
                    }
                }
                if ui
                    .button(RichText::new(t("End room", "إنهاء الروم")).color(ROSE))
                    .clicked()
                {
                    self.offline = true;
                }
            });
        }
        if !self.panel.feedback.is_empty() {
            ui.label(&self.panel.feedback);
        }
        if !active {
            return;
        }
        ui.separator();
        ui.label(t("Choose a member", "اختار عضو"));
        let me = s.member_id();
        let mut choose = None;
        ui.horizontal_wrapped(|ui| {
            for p in people.iter().filter(|p| p.id != me) {
                let selected = self.panel.draft.as_ref().is_some_and(|d| d.id == p.id);
                if ui
                    .selectable_label(
                        selected,
                        format!("#{}  {}  ·  Lv.{}", p.id, fix_ar(&p.name), p.level),
                    )
                    .clicked()
                    && !selected
                {
                    choose = Some(p);
                }
            }
        });
        if people.iter().all(|p| p.id == me) {
            ui.small(t("No other members yet.", "لسه مفيش أعضاء تانيين."));
        }
        if let Some(p) = choose {
            self.panel.draft = Some(Draft::new(p));
            self.panel.feedback.clear();
        }
        let Some(p) = self
            .panel
            .draft
            .as_ref()
            .and_then(|d| people.iter().find(|p| p.id == d.id && p.id != me))
        else {
            self.panel.draft = None;
            return;
        };
        ui.separator();
        ui.strong(format!("{}   #{}", fix_ar(&p.name), p.id));
        ui.push_id(("admin-member", p.id), |ui| {
            if let Some((who, action)) = self.member_controls(ui, lang, s, p) {
                self.panel.feedback = s.moderate(who, action).err().unwrap_or_default();
            }
        });
        ui.separator();
        if !s.rules.admin_messages {
            ui.label(t(
                "Update the host or take control to use messages and levels.",
                "حدّث المضيف أو استلم الروم لتعديل المستوى وإرسال الرسائل.",
            ));
            return;
        }
        let Some(d) = self.panel.draft.as_mut() else {
            return;
        };
        if d.original != p.level {
            d.original = p.level;
            d.next = p.level;
        }
        let limit = crate::profile::max_artist_level();
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Room level", "مستوى الروم"));
            ui.label(format!("{}  →", d.original));
            if ui.small_button("−").clicked() {
                d.next = d.next.saturating_sub(1).min(limit);
            }
            ui.add(egui::DragValue::new(&mut d.next).range(0..=limit));
            if ui.small_button("+").clicked() {
                d.next = d.next.saturating_add(1).min(limit);
            }
            if d.next != d.original && ui.small_button(t("Reset", "إلغاء التعديل")).clicked()
            {
                d.next = d.original;
            }
        });
        ui.add(
            egui::TextEdit::singleline(&mut d.text)
                .id_salt(("admin-note", d.id))
                .char_limit(400)
                .desired_width(f32::INFINITY)
                .hint_text(t("System message to this member", "رسالة نظام للعضو ده بس")),
        );
        ui.small(t(
            "Routed by the host. Only the artist can save a level to their profile.",
            "الرسالة بتمرّ عبر المضيف. حفظ المستوى في ملف الفنان باختياره.",
        ));
        let action = d.message();
        let label = if d.original == d.next {
            t("Send message", "إرسال الرسالة")
        } else {
            t("Apply level and notify", "تعديل المستوى وإبلاغ العضو")
        };
        if ui
            .add_enabled(
                action.is_some(),
                egui::Button::new(RichText::new(label).color(MINT).strong()),
            )
            .clicked()
        {
            if let Some(cmd) = action {
                self.panel.feedback = match s.moderate(d.id, cmd) {
                    Ok(()) => {
                        d.text.clear();
                        d.next = d.original;
                        if s.is_host {
                            t("Queued for this member", "الرسالة في انتظار التوصيل للعضو")
                        } else {
                            t("Sent to room host", "اتبعث للمضيف للتوصيل")
                        }
                    }
                    Err(e) if e == "Member needs update" => t(
                        "This member needs to update Stick.",
                        "العضو محتاج يحدّث Stick.",
                    ),
                    Err(e) if e == "Level changed" => t(
                        "Level changed. Check and retry.",
                        "المستوى اتغيّر، راجعه وجرّب تاني.",
                    ),
                    Err(e) => e,
                };
            }
        }
    }
}
impl StickApp {
    pub(super) fn admin_popups(&mut self, ctx: &Context, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let Some(s) = self.online_session.as_ref() else {
            return;
        };
        if self.room_tools.panel.open && (s.active_admin() || self.extras.staff.is_some()) {
            let mut open = true;
            egui::Window::new(t("Room admin", "إدارة الروم"))
                .id("stick-admin-tools".into())
                .open(&mut open)
                .default_width(390.)
                .min_width(260.)
                .resizable(true)
                .vscroll(true)
                .show(ctx, |ui| {
                    self.room_tools.panel_contents(
                        ui,
                        lang,
                        s,
                        &self.online_participants,
                        self.extras.staff.as_ref(),
                    );
                });
            self.room_tools.panel.open = open;
        }
        let Some((sender, note)) = self.room_tools.inbox.front() else {
            return;
        };
        let mut dismiss = false;
        let mut save = None;
        egui::Window::new(t("System message · Room admin", "رسالة نظام من أدمن الروم"))
            .id("stick-admin-inbox".into())
            .default_width(355.)
            .resizable(true)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.colored_label(
                    Color32::GOLD,
                    format!("{}  ·  #{}", fix_ar(sender), note.actor),
                );
                if !note.text.is_empty() {
                    ui.label(egui::RichText::new(fix_ar(&note.text)).size(16.));
                }
                if let Some((from, to)) = note.levels {
                    ui.separator();
                    ui.strong(format!(
                        "{}   {from} → {to}",
                        t("Room level", "مستواك في الروم")
                    ));
                    let current = self.user_profile.get_level_progress().0;
                    let latest = self
                        .online_participants
                        .iter()
                        .any(|p| p.id == s.member_id() && p.level == to);
                    if current != to && latest && s.rules.active_admin == Some(note.actor) {
                        if let Some(xp) = self.user_profile.xp_at_level(to) {
                            ui.label(format!(
                                "{}   {current} → {to}",
                                t("Artist profile (optional)", "ملف الفنان (اختياري)")
                            ));
                            ui.label(format!("XP  {} → {xp}", self.user_profile.xp));
                            if ui
                                .button(t("Save level to my profile", "حفظ المستوى في ملفي"))
                                .clicked()
                            {
                                save = Some(xp);
                            }
                        }
                    }
                }
                if ui.button(t("Close", "إغلاق")).clicked() {
                    dismiss = true;
                }
            });
        if let Some(xp) = save {
            let previous = self.user_profile.xp;
            self.user_profile.xp = xp;
            if self.user_profile.try_save() {
                self.profile_sync_pending = true;
                dismiss = true;
            } else {
                self.user_profile.xp = previous;
                self.room_tools.notice = Some(crate::tr_notice(
                    lang,
                    "Cannot save the artist profile. Your XP has not changed.",
                    "تعذّر حفظ ملف الفنان. نقاطك زي ما هي.",
                ));
            }
        }
        if dismiss {
            self.room_tools.inbox.pop_front();
        }
    }
}
