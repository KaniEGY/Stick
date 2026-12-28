//! Ephemeral, host-attributed messages. Never serialized in a project or recovery file.
use crate::*;
use egui::{Color32 as C, RichText};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::mpsc::SyncSender, time::Instant};

const HISTORY: usize = 100;
const LIMIT: usize = 400;
pub fn valid(text: &str) -> bool {
    text.len() <= LIMIT * 4
        && !text.trim().is_empty()
        && text.chars().count() <= LIMIT
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub id: u64,
    pub name: String,
    pub color: [u8; 3],
    pub text: String,
}
impl Line {
    pub fn valid(&self) -> bool {
        valid(&self.name) && self.name.chars().count() <= 40 && valid(&self.text)
    }
}
#[derive(Debug)]
pub struct Visit {
    pub name: String,
    pub expires: Instant,
    pub reply: SyncSender<bool>,
}

#[derive(Default)]
pub struct Chat {
    lines: VecDeque<Line>,
    formatted: VecDeque<(u32, String, String, bool)>,
    draft: String,
    open: bool,
    unread: usize,
    last: Option<Instant>,
    focus: bool,
    pub visit: Option<Visit>,
    pub requesting: bool,
}
impl Chat {
    pub fn push(&mut self, line: Line) {
        if !line.valid() {
            return;
        }
        if self.lines.len() >= HISTORY {
            self.lines.pop_front();
            self.formatted.pop_front();
        }
        self.lines.push_back(line);
        self.formatted.push_back(Default::default());
        if !self.open {
            self.unread = (self.unread + 1).min(HISTORY);
        }
    }
    pub fn button(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let mut label = tr(lang, "Chat", "الشات");
        if self.unread > 0 {
            label.push_str(&format!("  ({})", self.unread));
        }
        if studio_ui::control(
            ui,
            studio_ui::Icon::Chat,
            &label,
            studio_ui::SKY,
            true,
            self.open || self.unread > 0,
        )
        .clicked()
        {
            self.open = !self.open;
            self.focus = self.open;
            self.unread = 0;
        }
    }
    fn request(&mut self, ctx: &egui::Context, lang: AppLang) {
        let Some(req) = &self.visit else {
            return;
        };
        let left = req.expires.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.visit = None;
            return;
        }
        let mut answer = None;
        egui::Window::new(tr(lang,"Guest request","طلب دخول ضيف"))
            .id("visitor_request".into()).default_pos(egui::pos2((ctx.screen_rect().width()-380.).max(0.),92.))
            .resizable(true).collapsible(true).show(ctx,|ui|{
                ui.set_width(280.);
                ui.colored_label(studio_ui::SKY,fix_ar(&req.name));
                ui.label(tr(lang,"This name is self-reported. Allow one extra viewer to see the project and chat without a password until you leave?",
                    "الاسم بيكتبه الضيف بنفسه. تسمح له يشوف المشروع ويشارك في الشات من غير باسورد بمقعد إضافي لحد ما تخرج؟"));
                ui.horizontal(|ui|{
                    if ui.button(tr(lang,"Decline","رفض")).clicked(){answer=Some(false);}
                    if ui.button(tr(lang,"Allow once","سماح مرة واحدة")).clicked(){answer=Some(true);}
                    ui.monospace(format!("{} s",left.as_secs()+1));
                });
            });
        if let Some(ok) = answer {
            let _ = req.reply.try_send(ok);
            self.visit = None;
        }
    }
}
impl StickApp {
    pub fn room_chat_ui(&mut self, ctx: &egui::Context, lang: AppLang) {
        let Some(session) = self.online_session.as_ref() else {
            return;
        };
        let chat = &mut self.extras.chat;
        if session.is_host {
            chat.request(ctx, lang);
        }
        if !chat.open || session.member_id() == u64::MAX {
            return;
        }
        let mut show = true;
        egui::Window::new(tr(lang, "Room chat", "شات الغرفة"))
            .id("stick_chat".into())
            .open(&mut show)
            .default_size([344., 378.])
            .min_width(235.)
            .default_pos([32., 126.])
            .collapsible(true)
            .show(ctx, |ui| {
                let h = (ui.available_height() - 100.).max(94.);
                egui::ScrollArea::vertical()
                    .id_salt("chat_scroll")
                    .stick_to_bottom(true)
                    .max_height(h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if chat.lines.is_empty() {
                            ui.weak(tr(
                                lang,
                                "Messages stay in this session.",
                                "الرسائل بتفضل في الجلسة دي بس.",
                            ));
                        }
                        // Cache bidi shaping and line breaks during pointer/animation repaints.
                        let width = ui.available_width().max(70.).floor() as u32;
                        for (line, cached) in chat.lines.iter().zip(&mut chat.formatted) {
                            let [r, g, b] = line.color;
                            if cached.0 != width {
                                let rtl = line
                                    .text
                                    .chars()
                                    .find(|c| c.is_alphabetic())
                                    .is_some_and(|c| ('\u{0600}'..='\u{06ff}').contains(&c));
                                let body = if rtl {
                                    room_ui::wrap(&line.text, width as f32, |s| {
                                        ui.painter()
                                            .layout_no_wrap(
                                                fix_ar(s),
                                                egui::FontId::proportional(15.),
                                                C::WHITE,
                                            )
                                            .size()
                                            .x
                                    })
                                    .into_iter()
                                    .map(|s| fix_ar(&s))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                                } else {
                                    fix_ar(&line.text)
                                };
                                *cached = (width, fix_ar(&line.name), body, rtl);
                            }
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(
                                    C::from_rgb(r, g, b),
                                    RichText::new(&cached.1).strong(),
                                );
                                ui.weak(format!("#{}", line.id));
                                if line.id == 0 {
                                    ui.small(tr(lang, "Host", "المضيف"));
                                }
                            });
                            let align = if cached.3 {
                                egui::Align::Max
                            } else {
                                egui::Align::Min
                            };
                            ui.add(
                                egui::Label::new(RichText::new(&cached.2).size(15.))
                                    .halign(align)
                                    .wrap(),
                            );
                            ui.separator();
                        }
                    });
                if session.rules.read_only_chat.contains(&session.member_id()){
                    ui.colored_label(egui::Color32::GOLD,tr(lang,"Read only · sending is disabled by a moderator","قراءة بس • المشرف وقف إرسال الرسايل"));
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    for emoji in ["😀", "😂", "😍", "👍", "👏", "🔥", "🎨", "❤"] {
                        if ui.small_button(RichText::new(emoji).size(15.)).clicked()
                            && chat.draft.chars().count() < LIMIT
                        {
                            chat.draft.push_str(emoji);
                            chat.focus = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let input = ui.add(
                        egui::TextEdit::singleline(&mut chat.draft)
                            .id_salt("chat_draft")
                            .char_limit(LIMIT)
                            .desired_width((ui.available_width() - 80.).max(100.))
                            .hint_text(tr(lang, "Message", "اكتب رسالة")),
                    );
                    if chat.focus {
                        input.request_focus();
                        chat.focus = false;
                    }
                    let send = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let ready = valid(&chat.draft)
                        && chat
                            .last
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(300));
                    if (ui
                        .add_enabled(ready, egui::Button::new(tr(lang, "Send", "إرسال")))
                        .clicked()
                        || send)
                        && ready
                        && session.send_chat(chat.draft.trim().to_string())
                    {
                        chat.last = Some(Instant::now());
                        chat.draft.clear();
                        input.request_focus();
                    }
                });
                if chat
                    .draft
                    .chars()
                    .any(|c| ('\u{0600}'..='\u{06ff}').contains(&c))
                {
                    ui.weak(fix_ar(&chat.draft));
                }
            });
        chat.open = show;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_unicode_chat() {
        assert!(valid("هادي معاك 👋 Hello ❤️ 🎨"));
        assert!(valid("👩‍🎨"));
        assert!(!valid("x\u{202e}admin"));
        assert!(!valid(" \n "));
        assert!(!valid(&"😀".repeat(401)));
        let mut c = Chat::default();
        for id in 0..110 {
            c.push(Line {
                id,
                name: "هادي".into(),
                color: [255; 3],
                text: "Hi 😀".into(),
            });
        }
        assert_eq!(c.unread, 100);
        assert_eq!(c.lines.front().unwrap().id, 10);
    }
}
