//! Local activation and presentation. The room host enforces its own access policy.
use crate::*;
use egui::{vec2, Color32 as C, RichText};
const GOLD: C = C::from_rgb(255, 208, 102);
const DIM: C = C::from_rgb(135, 91, 37);
#[derive(Default)]
pub struct Extras {
    checked: bool,
    pub picker_open: bool,
    pub vip_open: bool,
    code: String,
    pub(crate) staff: Option<collab::Staff>,
    invalid: bool,
    until: f64,
    pub gradient: blend::Gradient,
    pub smudge: blend::Smudge,
    pub chat: room_chat::Chat,
    pub fit:bool,
    pub tags: Option<frame_tags::Editor>,
    pub clip:Option<FrameData>,
    pub clipboard_label:Option<String>,
    pub joined:bool,
    pub next_sync:Option<std::time::Instant>,
    pub straight:bool,
}
impl AppConfig {
    pub fn vip(&self) -> bool {
        !self.vip_build.is_empty() && self.vip_build == updater::embedded_build_version()
    }
}
#[cfg(test)]
fn valid_code(code: &str) -> bool {
    collab::Staff::activate(code).is_some()
}
pub fn gold(style: &mut egui::Style) {
    let v = &mut style.visuals;
    v.panel_fill = C::from_rgb(37, 29, 19);
    v.window_fill = C::from_rgb(43, 33, 20);
    v.extreme_bg_color = C::from_rgb(22, 17, 13);
    v.window_stroke = egui::Stroke::new(1.2_f32, DIM);
    v.hyperlink_color = GOLD;
    v.selection.bg_fill = C::from_rgb(129, 80, 21);
    v.selection.stroke = egui::Stroke::new(1.4_f32, GOLD);
    v.widgets.inactive.bg_fill = C::from_rgb(68, 49, 27);
    v.widgets.inactive.weak_bg_fill = C::from_rgb(65, 47, 27);
    v.widgets.inactive.fg_stroke.color = C::from_rgb(255, 229, 182);
    for w in [&mut v.widgets.hovered, &mut v.widgets.active] {
        w.bg_fill = C::from_rgb(109, 71, 22);
        w.weak_bg_fill = w.bg_fill;
        w.bg_stroke = egui::Stroke::new(1_f32, GOLD);
        w.fg_stroke.color = GOLD;
    }
}
pub fn dock_cap(ctx: &egui::Context) -> f32 {
    (ctx.screen_rect().width() * 0.20).max(1.)
}
/// Keep content at its real width throughout the slide. Animating a separate
/// panel avoids writing a half-closed width back to the user's layout.
pub fn sliding_dock(ctx:&egui::Context,left:bool,open:bool,initial:f32,paint:impl FnOnce(&mut egui::Ui)) {
    let key=if left {"tools_panel"} else {"right_panel"};
    let id=egui::Id::new(key);
    let t=ctx.animate_bool_with_time(id.with("slide"),open,0.19);
    if t<=0. {return;}
    let cap=dock_cap(ctx);
    let min=if left {94f32} else {168f32};
    let min=min.min(cap);
    let panel=|id:egui::Id|if left {egui::SidePanel::left(id)}else{egui::SidePanel::right(id)};
    if t>=1. {
        let real=if left {egui::SidePanel::left(key)} else {egui::SidePanel::right(key)};
        real.resizable(true).width_range(min..=cap).default_width(initial.min(cap)).show(ctx,|ui|paint(&mut dock_contents(ui)));
        return;
    }
    let width=egui::containers::panel::PanelState::load(ctx,id).map_or(initial,|s|s.rect.width()).clamp(min,cap);
    panel(id.with("sliding")).resizable(false).exact_width((width*t).max(1.)).show(ctx,|ui|{
        let visible=ui.available_rect_before_wrap();
        ui.allocate_rect(visible,egui::Sense::hover());
        let mut full=visible;
        let hidden=width*(1.-t);
        if left {full.min.x-=hidden;} else {full.max.x+=hidden;}
        let mut child=ui.new_child(egui::UiBuilder::new().max_rect(full).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(visible.intersect(ui.clip_rect()));
        child.disable();
        child.set_opacity(t);
        paint(&mut child);
    });
}

// SidePanel grows to its children's minimum width. Isolate those measurements
// so a long translation or a stale saved width can't consume the stage.
pub fn dock_contents(ui: &mut egui::Ui) -> egui::Ui {
    let rect = ui.available_rect_before_wrap();
    ui.allocate_rect(rect, egui::Sense::hover());
    let mut bounded = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    bounded.set_clip_rect(rect.intersect(ui.clip_rect()));
    bounded
}
impl StickApp {
    pub fn startup_check(&mut self, ctx: &egui::Context) {
        if self.extras.checked {
            return;
        }
        self.extras.checked = true;
        if !self.config.vip_build.is_empty() && !self.config.vip() {
            self.config.vip_build.clear();
            self.config.save();
        }
        self.check_for_updates(ctx.clone());
        self.show_update_dialog = false;
    }
    pub fn update_button(&mut self, ui: &mut egui::Ui, lang: AppLang) -> bool {
        let state = self
            .update_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (tint, tip) = match &state {
            UpdateState::UpdateAvailable(_) | UpdateState::ReadyToRestart { .. } => (
                C::from_rgb(255, 88, 89),
                tr(lang, "Update available", "في تحديث جديد"),
            ),
            UpdateState::UpToDate => (
                C::from_rgb(72, 222, 140),
                tr(lang, "Latest version", "أنت على آخر إصدار"),
            ),
            UpdateState::Error(_) => (
                C::LIGHT_GRAY,
                tr(
                    lang,
                    "Check failed. Click to retry",
                    "تعذر التحقق، اضغط للمحاولة",
                ),
            ),
            _ => (
                studio_ui::SKY,
                tr(lang, "Checking for updates", "جاري التحقق من التحديثات"),
            ),
        };
        if matches!(
            state,
            UpdateState::Checking | UpdateState::Downloading { .. }
        ) {
            ui.add(egui::Spinner::new().size(14.));
        }
        let r = studio_ui::control(
            ui,
            studio_ui::Icon::Update,
            &tr(lang, "Check for Updates", "تحديث البرنامج"),
            tint,
            true,
            true,
        )
        .on_hover_text(tip);
        ui.painter()
            .rect_stroke(r.rect, 6., egui::Stroke::new(1_f32, tint));
        if r.clicked() {
            if matches!(
                state,
                UpdateState::UpdateAvailable(_)
                    | UpdateState::ReadyToRestart { .. }
                    | UpdateState::Downloading { .. }
            ) {
                self.show_update_dialog = true;
            } else {
                self.check_for_updates(ui.ctx().clone());
            }
            return true;
        }
        false
    }
    pub fn vip_star(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let (r, hit) = ui.allocate_exact_size(vec2(32., 29.), egui::Sense::click());
        let active = self.extras.staff.is_some() || hit.hovered();
        let p = ui.painter();
        p.rect_filled(r, 7., if active { DIM } else { C::from_rgb(53, 43, 31) });
        let at = |i: usize| {
            r.center()
                + egui::Vec2::angled(
                    i as f32 * std::f32::consts::TAU / 10. - std::f32::consts::FRAC_PI_2,
                ) * if i.is_multiple_of(2) { 10.5 } else { 4.9 }
        };
        // Connect each pair of inner corners to the outer tip.
        for i in (0..10).step_by(2) {
            p.add(egui::Shape::convex_polygon(
                vec![at(i + 9), at(i), at(i + 1), r.center()],
                GOLD,
                egui::Stroke::NONE,
            ));
        }
        if hit
            .on_hover_text(if self.extras.staff.is_some(){
                tr(lang,"Admin mode active","وضع الأدمن مفعّل")
            }else{
                tr(lang,"Activate admin code","تفعيل كود الأدمن")
            })
            .clicked()
        {
            self.extras.vip_open = true;
            self.extras.invalid = false;
        }
    }
    pub fn vip_dialog(&mut self, ctx: &egui::Context, lang: AppLang) {
        let now = ctx.input(|i| i.time);
        if self.extras.until > now {
            let left = self.extras.until - now;
            egui::Area::new("vip_reward".into())
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, [0., -16.])
                .show(ctx, |ui| {
                    ui.multiply_opacity((left * 4.).min(1.) as f32);
                    egui::Frame::none()
                        .fill(C::from_rgb(29, 22, 15))
                        .stroke(egui::Stroke::new(1.5_f32, GOLD))
                        .inner_margin(vec2(64., 22.))
                        .rounding(10.)
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.set_width(150.);
                                ui.colored_label(GOLD, "S Y S T E M");
                                ui.label(RichText::new("ADMIN").size(34.).strong().color(GOLD));
                            });
                        });
                });
            ctx.request_repaint_after(Duration::from_millis(32));
        }
        if !self.extras.vip_open {
            return;
        }
        let mut show = true;
        let mut close = false;
        egui::Window::new(tr(lang, "Admin code", "كود الأدمن"))
            .id("system_vip".into())
            .open(&mut show)
            .collapsible(true)
            .resizable(true)
            .movable(true)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(C::from_rgb(12, 24, 40))
                    .stroke(egui::Stroke::new(1.3_f32, studio_ui::SKY))
                    .inner_margin(18.),
            )
            .show(ctx, |ui| {
                ui.set_width(310.);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("S Y S T E M    /    A D M I N")
                            .color(GOLD)
                            .strong()
                            .size(18.),
                    );
                    ui.separator();
                    if self.extras.staff.is_some() {
                        ui.label(tr(lang, "Admin mode enabled", "وضع الأدمن مفعّل"));
                        ui.label(tr(lang,"Choose Join as admin in a managed room, then open Admin beside People.","في الروم المُدارة اختار «دخول كأدمن»، وبعدها افتح «الأدمن» جنب «الأعضاء»."));
                        if ui
                            .button(tr(lang, "Deactivate admin mode", "إلغاء وضع الأدمن"))
                            .clicked()
                        {
                            self.extras.staff=None;
                            self.config.vip_build.clear();
                            self.config.save();
                            close = true;
                        }
                    } else {
                        ui.label(tr(lang, "Enter admin code", "ادخل كود الأدمن"));
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut self.extras.code)
                                .password(true)
                                .char_limit(64)
                                .desired_width(230.),
                        );
                        if input.changed() {
                            self.extras.invalid = false;
                        }
                        if self.extras.invalid {
                            ui.colored_label(
                                studio_ui::ROSE,
                                tr(lang, "Incorrect code", "الكود غير صحيح"),
                            );
                        }
                        if ui
                            .button(RichText::new(tr(lang, "Activate", "تفعيل")).color(GOLD))
                            .clicked()
                            || (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            if let Some(staff)=collab::Staff::activate(self.extras.code.trim()) {
                                self.extras.staff=Some(staff);
                                self.config.vip_build = updater::embedded_build_version().into();
                                self.config.save();
                                self.extras.until = now + 3.;
                                close = true;
                            } else {
                                self.extras.invalid = true;
                            }
                            self.extras.code.clear();
                        }
                    }
                    ui.small(tr(
                        lang,
                        "The code stays the same. Activate each session.",
                        "الكود ثابت. فعّله مرة مع كل تشغيل.",
                    ));
                });
            });
        if close || !show || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.extras.vip_open = false;
            self.extras.code.clear();
            ctx.request_repaint();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vip_only_matches_the_current_build_and_is_not_portable() {
        let mut config = AppConfig::default();
        assert!(!config.vip());
        config.vip_build = updater::embedded_build_version().into();
        assert!(config.vip());
        let exported = config.portable_json().unwrap();
        assert!(!serde_json::from_str::<AppConfig>(&exported).unwrap().vip());
        assert!(AppConfig::import_portable_json(&exported, &config)
            .unwrap()
            .vip());
        config.vip_build.push_str(".other");
        assert!(!config.vip());
        assert!(!valid_code(""));
        assert!(!valid_code("Eslam"));
    }
    #[test]
    fn rails_slide_in_opposite_directions_and_return_to_saved_sizes(){
        let ctx=egui::Context::default();
        let run=|time:f64,open:bool|{
            let mut rects=Vec::new();
            let _=ctx.run(egui::RawInput{time:Some(time),screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(1500.,900.))),..Default::default()},|ctx|{
                for left in [true,false]{
                    sliding_dock(ctx,left,open,230.,|ui|rects.push(ui.max_rect()));
                }
            });
            rects
        };
        let full=run(0.,true);
        assert_eq!(full.len(),2);
        let _=run(0.05,false);
        let half=run(0.12,false);
        assert_eq!(half.len(),2);
        assert!(half[0].left()<full[0].left() && half[1].right()>full[1].right());
        assert!(run(0.6,false).is_empty());
        let _=run(0.7,true);
        assert_eq!(run(1.2,true),full);
    }
    #[test]
    fn dock_shrinks_after_resize_even_with_oversized_contents() {
        let ctx = egui::Context::default();
        for width in [4000., 1366., 820.] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(width, 700.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    let cap = dock_cap(ctx);
                    for panel in [egui::SidePanel::left("L"), egui::SidePanel::right("R")] {
                        let r = panel
                            .width_range(80.0..=cap)
                            .default_width(cap)
                            .show(ctx, |ui| {
                                let mut child = dock_contents(ui);
                                child.set_min_width(5000.);
                            });
                        assert!(
                            r.response.rect.width() <= cap + 1.,
                            "{:?} > {cap}",
                            r.response.rect
                        );
                    }
                },
            );
        }
    }
}
impl StickApp {
    pub fn loop_selection(&mut self) {
        let length = self.timeline_length.max(1);
        let mut frames = self
            .advanced_selected_cels
            .iter()
            .map(|a| a.frame)
            .filter(|f| (1..=length).contains(f));
        if let Some(first) = frames.next() {
            let (start, end) = frames.fold((first, first), |(lo, hi), f| (lo.min(f), hi.max(f)));
            self.loop_start_frame = start;
            self.loop_end_frame = end;
            self.loop_enabled = true;
            if !(start..=end).contains(&self.current_frame) {
                self.seek_timeline(self.active_layer_idx, start);
            }
        }
    }
}
#[test]
fn selection_loop_uses_bounds_across_tracks() {
    let mut app = StickApp::new(&egui::Context::default());
    app.timeline_length = 95;
    app.current_frame = 54;
    app.advanced_selected_cels = [(0, 7), (2, 18), (3, 2), (4, 1000)]
        .map(|(layer, frame)| advanced_timeline::CelAddress { layer, frame })
        .to_vec();
    app.loop_selection();
    assert_eq!(
        (app.loop_start_frame, app.loop_end_frame, app.current_frame),
        (2, 18, 2)
    );
}
