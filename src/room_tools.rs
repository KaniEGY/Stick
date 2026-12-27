//! Session controls: opening the panel never starts audio.
use crate::{
    collab::{control::Action, OnlineMode, OnlineSession, Participant},
    fix_ar, studio_ui, tr, AppLang, StickApp, WorkspaceMode,
};
use egui::{Context, Ui};

#[derive(Default)]
pub(crate) struct Tools {
    pub offline: bool,
    requests: std::collections::VecDeque<u64>,
    sent: Option<std::time::Instant>,
    block: Option<(u64, String)>,
    reason: String,
    amount: u32,
    unit: usize,
    pub notice: Option<String>,
    error: String,
}
impl Tools {
    pub fn request(&mut self, id: u64) {
        if id != 0 && self.requests.len() < 64 && !self.requests.contains(&id) {
            self.requests.push_back(id);
        }
    }
    pub fn decision(&mut self, lang: AppLang, yes: bool) {
        self.sent = None;
        self.error.clear();
        self.notice = Some(if yes {
            tr(
                lang,
                "You can now moderate this room from People & voice.",
                "بقيت أدمن الغرفة. افتح الأعضاء والصوت للتحكم في الأعضاء.",
            )
        } else {
            tr(
                lang,
                "The host declined or revoked room access.",
                "المضيف رفض الطلب أو سحب صلاحيات الإشراف.",
            )
        });
    }
    pub fn button(
        &mut self,
        ui: &mut Ui,
        lang: AppLang,
        s: &OnlineSession,
        people: &[Participant],
        vip: bool,
    ) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let id = s.member_id();
        let admin = s.rules.moderators.contains(&id);
        let muted = s.rules.muted.contains(&id);
        let label = if s.mic() {
            t("Mic ON • People", "المايك شغّال • الأعضاء")
        } else {
            t("People & voice", "الأعضاء والصوت")
        };
        ui.menu_button(
            egui::RichText::new(label).color(if s.mic() {
                studio_ui::MINT
            } else {
                studio_ui::SKY
            }),
            |ui| {
                ui.set_max_width(385.);
                ui.set_min_width(285.);
                if !s.internet {
                    ui.colored_label(
                        studio_ui::ROSE,
                        t(
                            "Unencrypted LAN audio. Trusted networks only.",
                            "صوت الشبكة المحلية غير مشفر. استخدم شبكة موثوقة.",
                        ),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    let mut mic = s.mic();
                    let mut hear = s.hearing();
                    if ui
                        .add_enabled(
                            !muted,
                            egui::Checkbox::new(&mut mic, t("Microphone", "المايك")),
                        )
                        .changed()
                    {
                        s.set_mic(mic);
                    }
                    if ui.checkbox(&mut hear, t("Speakers", "السماعة")).changed() {
                        s.set_hearing(hear);
                    }
                    if muted {
                        ui.colored_label(studio_ui::ROSE, t("Muted", "مكتوم"));
                    }
                });
                if s.mic() {
                    let peak = s.mic_level();
                    let color = if peak >= 97 {
                        studio_ui::ROSE
                    } else {
                        studio_ui::MINT
                    };
                    ui.add(
                        egui::ProgressBar::new(peak as f32 / 100.)
                            .fill(color)
                            .text(format!("{}   {peak}%", t("Mic level", "مستوى المايك"))),
                    );
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(50));
                }
                if s.hearing() {
                    let mut volume = s.speaker_volume();
                    if ui
                        .add(
                            egui::Slider::new(&mut volume, 0..=100)
                                .suffix("%")
                                .text(t("Local volume", "صوت السماعة عندك")),
                        )
                        .changed()
                    {
                        s.set_speaker_volume(volume);
                    }
                }
                ui.small(t(
                    "Everyone in the room can hear an open mic. Use headphones.",
                    "كل الموجودين يقدروا يسمعوا المايك المفتوح. يفضّل تستخدم سماعات.",
                ));
                if admin {
                    ui.colored_label(
                        studio_ui::MINT,
                        t("Room admin • active", "أدمن الغرفة • الصلاحيات مفعّلة"),
                    );
                } else if !s.is_host && vip {
                    let pending = self.sent.is_some_and(|when| when.elapsed().as_secs() < 30);
                    if pending {
                        ui.label(t("Waiting for the host…", "مستني موافقة المضيف…"));
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_secs(1));
                    } else if ui
                        .button(t("Request room admin access", "طلب صلاحيات الأدمن"))
                        .clicked()
                    {
                        match s.request_moderator() {
                            Ok(()) => {
                                self.sent = Some(std::time::Instant::now());
                                self.error.clear();
                            }
                            Err(e) => self.error = e,
                        }
                    }
                }
                if !self.error.is_empty() {
                    ui.colored_label(studio_ui::ROSE, &self.error);
                }
                let mut action = None;
                egui::ScrollArea::vertical()
                    .max_height((ui.ctx().screen_rect().height() * 0.52).clamp(105., 430.))
                    .show(ui, |ui| {
                        for p in people {
                            let who = p.id;
                            let moderator = s.rules.moderators.contains(&who);
                            let silent = s.rules.muted.contains(&who);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(fix_ar(&p.name));
                                if let Some(ms)=s.ping_ms(who){
                                    let color=if ms<100 {studio_ui::MINT} else if ms<220 {egui::Color32::from_rgb(245,186,79)} else {studio_ui::ROSE};
                                    ui.colored_label(color,format!("{ms} ms")).on_hover_text(t("Round trip to host","زمن الذهاب والرجوع للمضيف"));
                                }
                                if !silent && s.speaking(who) {
                                    ui.colored_label(studio_ui::MINT,t("Speaking","بيتكلم"));
                                }
                                if who == 0 {
                                    ui.small(t("Host", "مضيف"));
                                }
                                if moderator {
                                    ui.colored_label(studio_ui::MINT, t("Moderator", "مشرف"));
                                }
                                if silent {
                                    ui.colored_label(studio_ui::ROSE, t("Muted", "مكتوم"));
                                }
                                if !p.can_draw {
                                    ui.small(t("Viewer", "مشاهد"));
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                if s.is_host
                                    && who != 0
                                    && ui
                                        .small_button(if moderator {
                                            t("Revoke moderator", "سحب الإشراف")
                                        } else {
                                            t("Make moderator", "تعيين مشرف")
                                        })
                                        .clicked()
                                {
                                    action = Some((who, Action::Moderator(!moderator)));
                                }
                                if (s.is_host || admin)
                                    && (who != id || silent)
                                    && ui
                                        .small_button(if silent {
                                            t("Unmute", "فك الكتم")
                                        } else {
                                            t("Mute", "كتم")
                                        })
                                        .clicked()
                                {
                                    action = Some((who, Action::Mute(!silent)));
                                }
                                if who != 0 && who != id && (s.is_host || (admin && !moderator)) {
                                    if ui
                                        .small_button(if p.can_draw {
                                            t("Stop drawing", "منع الرسم")
                                        } else {
                                            t("Allow drawing", "سماح بالرسم")
                                        })
                                        .clicked()
                                    {
                                        action = Some((who, Action::Draw(!p.can_draw)));
                                    }
                                    if ui
                                        .small_button(if p.can_reorder {
                                            t("Lock layer order", "منع ترتيب الليرات")
                                        } else {
                                            t("Allow layer order", "سماح بترتيب الليرات")
                                        })
                                        .clicked()
                                    {
                                        action = Some((who, Action::Reorder(!p.can_reorder)));
                                    }
                                    if ui.small_button(t("Kick", "طرد")).clicked() {
                                        action = Some((who, Action::Kick));
                                    }
                                    if ui
                                        .small_button(t("Block in room…", "حظر من الغرفة…"))
                                        .clicked()
                                    {
                                        self.block = Some((who, p.name.clone()));
                                        self.reason.clear();
                                        self.amount = 10;
                                        self.unit = 1;
                                        ui.close_menu();
                                    }
                                }
                            });
                        }
                    });
                if let Some((who, what)) = action {
                    self.error = s.moderate(who, what).err().unwrap_or_default();
                }
            },
        );
    }
}

impl StickApp {
    pub(crate) fn apply_mode(&mut self, mode: OnlineMode) {
        let Some(s) = self.online_session.as_mut() else {
            return;
        };
        s.mode = mode;
        self.online_mode = mode;
        self.stop_playback();
        self.workspace_mode = if mode == OnlineMode::Animation {
            WorkspaceMode::AnimationStudio
        } else {
            WorkspaceMode::DrawingOnly
        };
        self.status_message = if mode == OnlineMode::Animation {
            tr(self.config.lang, "Animation room", "الغرفة في وضع الأنيميشن")
        } else {
            tr(self.config.lang, "Drawing room", "الغرفة في وضع الرسم")
        };
    }
    pub(crate) fn continue_offline(&mut self) -> Result<(), String> {
        let Some(session) = &self.online_session else {
            return Err("Not in a room".into());
        };
        if !session.is_host {
            return Err("Host only".into());
        }
        if self.project.layers.iter().any(|l| l.room_key == 0) {
            crate::owned_layers::assign(&mut self.project, 0);
        }
        session.sync_local_changes(&self.project)?;
        let snapshot = session.end_session()?;
        let active = self
            .project
            .layers
            .get(self.active_layer_idx)
            .map(|l| l.room_key);
        session.reconcile(&mut self.project, &snapshot);
        self.remap_layers(active, true);
        self.online_session = None;
        self.leave_online_session();
        self.online_enabled = false;
        self.online_rooms.clear();
        self.online_discovery = None;
        self.online_remote_info = None;
        self.detach_room_history();
        self.has_unsaved_changes = true;
        self.status_message = tr(
            self.config.lang,
            "Room closed. Editing offline.",
            "الغرفة اتقفلت. تقدر تكمّل أوفلاين.",
        );
        Ok(())
    }
    pub(crate) fn detach_room_history(&mut self) {
        // A private undo snapshot is not a complete record of other artists'
        // latest changes. Do not allow an offline undo to roll those back.
        self.undo_stack.clear();
        self.redo_stack.clear();
        for l in &mut self.project.layers {
            l.room_key = 0;
        }
    }
    pub(crate) fn removed_layer(&mut self, key: u64) {
        if self.project.layers.len() <= 1 || !self.project.layers.iter().any(|l| l.room_key == key)
        {
            return;
        }
        let active = self
            .project
            .layers
            .get(self.active_layer_idx)
            .map(|l| l.room_key);
        if let Some(session) = &self.online_session {
            session.forget_layer(key);
        }
        crate::collab::control::forget(&mut self.project, key);
        for stack in [&mut self.undo_stack, &mut self.redo_stack] {
            stack.retain_mut(|snap| {
                crate::collab::control::forget(std::sync::Arc::make_mut(&mut snap.project), key);
                snap.timeline_length = snap.project.total_frames;
                !snap.project.layers.is_empty()
            });
        }
        self.remap_layers(active, true);
        self.sync_project_length();
        self.has_unsaved_changes = true;
    }
    pub(crate) fn room_popups(&mut self, ctx: &Context, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        if let Some(text) = self.room_tools.notice.clone() {
            egui::Window::new(t("Room notice", "تنبيه الغرفة"))
                .id("room_notice".into())
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.set_width(350.);
                    ui.label(fix_ar(&text));
                    if ui.button(t("Close", "إغلاق")).clicked() {
                        self.room_tools.notice = None;
                    }
                });
        }
        let Some(s) = &self.online_session else {
            return;
        };
        if s.is_host {
            self.room_tools.requests.retain(|&id| {
                !s.rules.moderators.contains(&id)
                    && self.online_participants.iter().any(|p| p.id == id)
            });
            if let Some(&id) = self.room_tools.requests.front() {
                if let Some(p) = self.online_participants.iter().find(|p| p.id == id) {
                    let mut choice = None;
                    egui::Window::new(t("Admin request","طلب صلاحيات الأدمن")).id("room_role".into()).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{
                        ui.set_width(350.);
                        ui.strong(format!("#{}  {}",id,fix_ar(&p.name)));
                        ui.label(t("Allow this person to mute anyone, restrict drawing or layer order and remove or block members in this room?","تسمح للعضو ده بكتم أي شخص ومنع الرسم وترتيب الليرات والطرد والحظر من الغرفة دي؟"));
                        ui.horizontal(|ui|{
                            if ui.button(t("Decline","رفض")).clicked(){choice=Some(false);}
                            if ui.button(t("Grant access","تفعيل الصلاحيات")).clicked(){choice=Some(true);}
                        });
                    });
                    if let Some(allow) = choice {
                        self.room_tools.requests.pop_front();
                        if let Err(e) = s.moderate(id, Action::Moderator(allow)) {
                            self.room_tools.notice = Some(e);
                        }
                    }
                }
            }
        }
        if let Some(e) = s.audio_error() {
            self.room_tools.error = e.clone();
            self.status_message = e;
        }
        if self.room_tools.offline && s.is_host {
            let mut apply = false;
            egui::Window::new(t("End this room?","إنهاء الغرفة؟")).id("room_end".into()).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{
                ui.set_width(345.);
                ui.label(t("Everyone will disconnect. Keep this drawing offline and start a new undo history. Save a copy first if needed.",
                    "كل الموجودين هيفصلوا، والرسمة هتفضل عندك أوفلاين بسجل تراجع جديد. احفظ نسخة الأول لو محتاج."));
                ui.horizontal(|ui|{
                    if ui.button(t("Cancel","إلغاء")).clicked(){self.room_tools.offline=false;}
                    apply=ui.button(t("End room & work offline","إنهاء الغرفة والعمل أوفلاين")).clicked();
                });
            });
            if apply {
                self.room_tools.offline = false;
                if let Err(e) = self.continue_offline() {
                    self.room_tools.notice = Some(e);
                }
            }
            return;
        }
        if let Some((id, name)) = self.room_tools.block.clone() {
            if !self.online_participants.iter().any(|p| p.id == id) {
                self.room_tools.block = None;
                return;
            }
            egui::Window::new(t("Block in this room", "حظر من الغرفة دي"))
                .id("room_block".into())
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.set_width(332.);
                    ui.strong(fix_ar(&name));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.room_tools.reason)
                            .char_limit(120)
                            .hint_text(t(
                                "Reason visible to this artist",
                                "سبب الحظر اللي هيشوفه الشخص",
                            )),
                    );
                    let units = [
                        (1, "Seconds", "ثواني"),
                        (60, "Minutes", "دقايق"),
                        (3600, "Hours", "ساعات"),
                        (86400, "Days", "أيام"),
                        (0, "Until room ends", "لنهاية الغرفة"),
                    ];
                    ui.horizontal_wrapped(|ui| {
                        for (i, (_, en, ar)) in units.iter().enumerate() {
                            ui.selectable_value(&mut self.room_tools.unit, i, t(en, ar));
                        }
                    });
                    let factor = units[self.room_tools.unit].0;
                    if let Some(maximum) = 31536000u32.checked_div(factor) {
                        ui.add(
                            egui::DragValue::new(&mut self.room_tools.amount).range(1..=maximum),
                        );
                    }
                    let msg = self.room_tools.reason.trim().to_owned();
                    ui.horizontal(|ui| {
                        if ui.button(t("Cancel", "إلغاء")).clicked() {
                            self.room_tools.block = None;
                        }
                        if ui
                            .add_enabled(
                                crate::room_chat::valid(&msg),
                                egui::Button::new(t("Confirm block", "تأكيد الحظر")),
                            )
                            .clicked()
                        {
                            self.room_tools.notice = s
                                .moderate(
                                    id,
                                    Action::Block {
                                        seconds: u64::from(self.room_tools.amount * factor),
                                        reason: msg,
                                    },
                                )
                                .err();
                            self.room_tools.block = None;
                        }
                    });
                });
        }
    }
}
