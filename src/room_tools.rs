//! Session controls: opening the panel never starts audio.
use crate::{
    collab::{control::Action, OnlineMode, OnlineSession, Participant},
    fix_ar, studio_ui, tr, AppLang, StickApp, WorkspaceMode,
};
use egui::{Context, Ui};
use studio_ui::{action,Icon,SKY,MINT,ROSE};
type DeviceNames=Result<Vec<(String,usize)>,String>;
#[derive(Default)]
struct Picker{
    open:bool, devices:[Vec<(String,usize)>;2],
    loading:Option<std::sync::mpsc::Receiver<[DeviceNames;2]>>,
}
impl Picker{
    fn scan(&mut self,ctx:&Context){
        if self.loading.is_some(){return}
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        self.loading=Some(rx);
        let ctx=ctx.clone();
        let _=std::thread::Builder::new().name("Audio devices".into()).spawn(move||{
            let _=tx.send([OnlineSession::audio_choices(true),OnlineSession::audio_choices(false)]);
            ctx.request_repaint();
        });
    }
    fn view(&mut self,ui:&mut Ui,s:&OnlineSession,lang:AppLang,error:&mut String){
        let t=|en:&str,ar:&str|tr(lang,en,ar);
        if let Some(rx)=&self.loading{
            match rx.try_recv(){
                Ok(list)=>{
                    self.loading=None;
                    for(i,names)in list.into_iter().enumerate(){match names{Ok(names)=>self.devices[i]=names,Err(e)=>*error=e}}
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>{self.loading=None;*error=t("Device scan failed","تعذّر فحص الصوت");}
                _=>{ui.spinner();ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));}
            }
        }
        for (i,kind) in [Icon::Mic,Icon::Headphones].into_iter().enumerate(){
            let input=i==0;
            let current=s.audio_choice(input);
            let label=|choice:&Option<(String,usize)>|match choice{
                None=>t("System default","افتراضي الجهاز"),
                Some((name,k))=>fix_ar(&if *k>1{format!("{name} ({k})")}else{name.clone()})
            };
            ui.horizontal(|ui|{
                let (rect,resp)=ui.allocate_exact_size(egui::vec2(26.,25.),egui::Sense::hover());
                studio_ui::icon(ui.painter(),rect.center(),18.,kind,SKY);
                resp.on_hover_text(if input{t("Input","المايك")}else{t("Output","السماعة")});
                let mut selected=current.clone();
                egui::ComboBox::from_id_salt(("devices",i)).width(ui.available_width().min(305.)).selected_text(label(&current)).show_ui(ui,|ui|{
                    ui.set_max_width(303.);
                    ui.selectable_value(&mut selected,None,label(&None));
                    for key in &self.devices[i]{
                        let v=Some(key.clone());
                        ui.selectable_value(&mut selected,v.clone(),label(&v));
                    }
                });
                if selected!=current{s.choose_audio(input,selected);}
            });
        }
    }
}

#[derive(Default)]
pub(crate) struct Tools {
    pub offline: bool,
    picker:Picker,
    requests: std::collections::VecDeque<u64>,
    delegate_confirm: Option<(u64, String)>,
    give_confirm: Option<(u64, String)>,
    pub(crate) announced: Option<u64>,
    pub(crate) giving: bool,
    pub(crate) takeover_since: Option<std::time::Instant>,
    block: Option<(u64, String)>,
    reason: String,
    amount: u32,
    unit: usize,
    pub notice: Option<String>,
    error: String,
}
fn slash(ui:&Ui,r:egui::Rect){
    ui.painter().line_segment([r.center()+egui::vec2(-9.,-9.),r.center()+egui::vec2(9.,9.)],egui::Stroke::new(2_f32,ROSE));
}
impl Tools {
    pub fn request(&mut self, id: u64) {
        if id != 0 && self.requests.len() < 64 && !self.requests.contains(&id) {
            self.requests.push_back(id);
        }
    }
    pub fn decision(&mut self, lang: AppLang, yes: bool) {
        self.error.clear();
        self.notice = Some(if yes {
            crate::tr_notice(
                lang,
                "You can now moderate this room from People.",
                "بقيت مشرف في الغرفة. افتح الأعضاء عشان تستخدم أدوات الإشراف.",
            )
        } else {
            crate::tr_notice(
                lang,
                "The host declined or revoked moderation access.",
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
        staff: Option<&crate::collab::Staff>,
    ) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        let id = s.member_id();
        let admin = s.rules.moderators.contains(&id);
        let muted = s.rules.muted.contains(&id);
        let label = if s.mic() {
            t("● People", "● الأعضاء")
        } else {
            t("People", "الأعضاء")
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
                ui.horizontal_wrapped(|ui|{
                    let mic=s.mic();let hear=s.hearing();
                    let a=action(ui,Icon::Mic,if mic{t("Turn off microphone","اقفل المايك")}else{t("Turn on microphone","افتح المايك")},if mic{MINT}else{SKY},!muted,mic);
                    if !mic{slash(ui,a.rect);}
                    if a.clicked(){s.set_mic(!mic);}
                    let b=action(ui,Icon::Headphones,if hear{t("Deafen","اقفل السماعة")}else{t("Listen","افتح السماعة")},if hear{MINT}else{SKY},true,hear);
                    if !hear{slash(ui,b.rect);}
                    if b.clicked(){s.set_hearing(!hear);}
                    if action(ui,Icon::Mixer,t("Audio devices","أجهزة الصوت"),SKY,true,self.picker.open).clicked(){
                        self.picker.open = !self.picker.open;
                        if self.picker.open{self.picker.scan(ui.ctx());}
                    }
                    if self.picker.open&&action(ui,Icon::Update,t("Refresh devices","تحديث الأجهزة"),MINT,self.picker.loading.is_none(),false).clicked(){self.picker.scan(ui.ctx());}
                    if muted{ui.colored_label(ROSE,t("Muted by room","مكتوم في الغرفة"));}
                    if s.internet{
                        let (cap,count,up,down)=s.sharing();
                        if cap!=0{
                            ui.colored_label(MINT,format!("P2P · {count}")).on_hover_text(format!("{} · {cap} KiB/s   ↑ {} KiB   ↓ {} KiB",t("Peer links","روابط مباشرة"),up/1024,down/1024));
                        }
                    }
                });
                if self.picker.open{
                    self.picker.view(ui,s,lang,&mut self.error);
                    let mut clean=s.denoise();
                    if ui.checkbox(&mut clean,t("Reduce mic noise","تقليل ضوضاء المايك")).changed(){s.set_denoise(clean);}
                }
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
                if s.mic(){ui.small(t("Mic audible to room","المايك مفتوح للغرفة"));}
                if admin {
                    ui.colored_label(
                        studio_ui::MINT,
                        if s.rules.active_admin==Some(id) {t("Admin • active", "صلاحيات الأدمن مفعّلة")}
                        else {t("Moderator • active", "صلاحيات الإشراف مفعّلة")},
                    );
                }
                // Keep handback reachable on small screens and in long rosters.
                if s.is_host {
                    if let Some(previous)=people.iter().find(|p| p.id!=0 &&
                        Some(p.id)==s.rules.former_host && Some(p.id)!=s.rules.visitor) {
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(egui::RichText::new(t("Return hosting","رجّع الاستضافة"))
                                .strong().color(egui::Color32::GOLD)).clicked() {
                                self.give_confirm=Some((previous.id,previous.name.clone()));
                                ui.close_menu();
                            }
                            ui.label(fix_ar(&previous.name));
                        });
                    }
                }
                let activate=staff.is_some() && s.can_activate_here();
                if !s.is_host && ((admin && s.rules.delegate==Some(id)) || activate) {
                    let caption=if s.rules.active_admin==Some(id) || activate {
                        t("Admin • Take control","أدمن • استلام الروم")
                    } else {t("Accept hosting","استلام الاستضافة")};
                    let pending=self.takeover_since.is_some_and(|at|at.elapsed()<std::time::Duration::from_secs(10));
                    let title=if pending {t("Transferring…","جاري الاستلام…")}else{caption};
                    if ui.add_enabled(!pending,egui::Button::new(egui::RichText::new(title).strong().color(egui::Color32::GOLD)))
                        .on_hover_text(t("Take over and notify everyone. No approval needed.","هتستلم الروم فورًا ويظهر تنبيه للكل من غير طلب موافقة.")).clicked() {
                        match s.take_control(staff) {
                            Ok(())=>{self.error.clear();self.takeover_since=Some(std::time::Instant::now());ui.close_menu();}
                            Err(e)=>self.error=e,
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
                                if let Some(ms)=s.peer_ping(who){
                                    let slow=ms>crate::collab::mesh::MAX_RTT;
                                    ui.colored_label(if slow{ROSE}else{MINT},format!("P2P {ms} ms")).on_hover_text(if slow{t("Direct sharing paused","المشاركة المباشرة متوقفة")}else{t("Peer round trip","الزمن بين الجهازين")});
                                }
                                if s.backup_id()==Some(who){ui.colored_label(SKY,t("Backup","بديل"));}
                                if !silent && s.speaking(who) {
                                    ui.colored_label(studio_ui::MINT,t("Speaking","بيتكلم"));
                                }
                                if who == 0 {
                                    ui.small(t("Host", "مضيف"));
                                }
                                if moderator && s.rules.active_admin!=Some(who) {
                                    ui.colored_label(studio_ui::MINT, t("Moderator", "مشرف"));
                                }
                                if silent {
                                    ui.colored_label(studio_ui::ROSE, t("Muted", "مكتوم"));
                                }
                                if s.rules.active_admin==Some(who) {
                                    ui.colored_label(egui::Color32::GOLD,t("Admin","أدمن"));
                                } else if s.rules.delegate==Some(who) {
                                    ui.colored_label(SKY,t("Hosting delegate","مفوّض بالاستضافة"));
                                }
                                if s.rules.visitor==Some(who) {
                                    ui.small(t("Temporary visitor","ضيف مؤقت"));
                                }
                                if s.rules.read_only_chat.contains(&who) {
                                    ui.small(t("Chat off","الشات مقفول"));
                                }
                                if !p.can_draw {
                                    ui.small(t("Viewer", "مشاهد"));
                                }
                            });
                            if who!=id{
                                ui.push_id(("mix",who),|ui|ui.horizontal(|ui|{
                                    let (mut gain,mute)=s.mix_for(who);
                                    let local=studio_ui::action(ui,if mute||gain==0{Icon::Muted}else{Icon::Speaker},if mute{t("Unmute for me","اسمعه عندي")}else{t("Mute for me","كتم عندي بس")},if mute{ROSE}else{MINT},true,mute);
                                    if local.clicked(){s.set_mix(who,if mute&&gain==0{100}else{gain},!mute);}
                                    ui.spacing_mut().slider_width=136.;
                                    if ui.add(egui::Slider::new(&mut gain,0..=200).suffix("%")).on_hover_text(t("Your mix only","مستوى الصوت عندك بس")).changed(){s.set_mix(who,gain,false);}
                                    if ui.small_button("100%").on_hover_text(t("Reset","افتراضي")).clicked(){s.set_mix(who,100,false);}
                                }));
                            }
                            ui.horizontal_wrapped(|ui| {
                                if s.is_host
                                    && who != 0 && s.rules.active_admin!=Some(who)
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
                                if s.is_host && who!=0 && s.rules.visitor!=Some(who) {
                                    if s.rules.former_host!=Some(who)
                                        && ui.small_button(t("Make host","تعيين مضيف")).clicked(){
                                        self.give_confirm=Some((who,p.name.clone()));
                                        ui.close_menu();
                                    }
                                    if !s.rules.managed && s.rules.delegate==Some(who){
                                        if ui.small_button(t("Revoke takeover","سحب التفويض")).clicked(){
                                            action=Some((who,Action::Delegate(false)));
                                        }
                                    }else if !s.rules.managed && ui.small_button(t("Delegate hosting…","تفويض الاستلام…")).clicked(){
                                        self.delegate_confirm=Some((who,p.name.clone()));
                                        ui.close_menu();
                                    }
                                }
                                if (s.is_host || (admin && (s.rules.active_admin!=Some(who) || who==id)))
                                    && (who != id || silent)
                                    && ui
                                        .small_button(if silent {
                                            t("Unmute for room", "فك الكتم للجميع")
                                        } else {
                                            t("Mute for room", "كتم للجميع")
                                        })
                                        .clicked()
                                {
                                    action = Some((who, Action::Mute(!silent)));
                                }
                                if who != 0 && who != id && (s.is_host || (admin && !moderator)) {
                                    if s.rules.enhanced {
                                        let locked=s.rules.read_only_chat.contains(&who);
                                        if ui.small_button(if locked{t("Allow chat","فتح الشات")}else{t("Stop chat","منع الشات")}).clicked(){
                                            action=Some((who,Action::Chat(locked)));
                                        }
                                    }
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
                .collapsible(true)
                .resizable(true)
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
            if let Some((id,name))=self.room_tools.give_confirm.clone(){
                let mut close=!self.online_participants.iter().any(|p|p.id==id && p.name==name);
                if !close {
                    egui::Window::new(t("Change host","نقل الاستضافة")).id("stick-give-host".into())
                        .collapsible(false).show(ctx,|ui|{
                            ui.set_width(325.);
                            ui.strong(format!("#{}  {}",id,fix_ar(&name)));
                            ui.label(if s.rules.active_admin==Some(0) {
                                t("This member will host. You will keep admin access.","العضو ده هيستلم الاستضافة وهتفضل معاك صلاحيات الأدمن.")
                            }else{
                                t("This member will control the room. You will rejoin as a member.","العضو ده هيستلم إدارة الغرفة وهترجع عضو عادي.")
                            });
                            ui.horizontal(|ui|{
                                if ui.button(t("Cancel","إلغاء")).clicked(){close=true;}
                                if ui.button(t("Transfer","نقل الاستضافة")).clicked(){
                                    match s.give_host(id,&self.project){
                                        Ok(())=>self.room_tools.giving=true,
                                        Err(e)=>self.room_tools.notice=Some(e),
                                    }
                                    close=true;
                                }
                            });
                        });
                }
                if close{self.room_tools.give_confirm=None;}
            }
            if let Some((id,name))=self.room_tools.delegate_confirm.clone(){
                let mut close=!self.online_participants.iter().any(|p|p.id==id && p.name==name);
                if !close {
                    egui::Window::new(t("Delegate hosting","تفويض استلام الروم")).id("stick-delegate-host".into())
                        .collapsible(false).show(ctx,|ui|{
                            ui.set_width(350.);
                            ui.strong(format!("#{}  {}",id,fix_ar(&name)));
                            crate::room_ui::paragraph(ui,lang,
                                "This member becomes a moderator and may take over immediately. You will rejoin as a regular member. The new host can remove you or close the room.",
                                "العضو ده هيبقى مشرف ويقدر يستلم الروم فورًا. هترجع عضو عادي وهيقدر يطردك أو يقفل الروم.",
                                egui::Color32::GOLD);
                            ui.horizontal(|ui|{
                                if ui.button(t("Cancel","إلغاء")).clicked(){close=true;}
                                if ui.button(t("Delegate","تفويض")).clicked(){
                                    self.room_tools.notice=s.moderate(id,Action::Delegate(true)).err();
                                    close=true;
                                }
                            });
                        });
                }
                if close{self.room_tools.delegate_confirm=None;}
            }
            self.room_tools.requests.retain(|&id| {
                !s.rules.moderators.contains(&id)
                    && self.online_participants.iter().any(|p| p.id == id)
            });
            if let Some(&id) = self.room_tools.requests.front() {
                if let Some(p) = self.online_participants.iter().find(|p| p.id == id) {
                    let mut choice = None;
                    egui::Window::new(t("Moderator request","طلب صلاحيات الإشراف")).id("room_role".into()).collapsible(true).resizable(true).movable(true).show(ctx,|ui|{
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
            egui::Window::new(t("End this room?","إنهاء الغرفة؟")).id("room_end".into()).collapsible(true).resizable(true).movable(true).show(ctx,|ui|{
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
                .collapsible(true)
                .resizable(true)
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
