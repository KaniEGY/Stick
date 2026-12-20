//! Keep Arabic paragraphs in logical order until each display line is known.
use crate::{AppLang,OnlineMode,OnlinePage,OnlineSession,StickApp,WorkspaceMode,Participant,collab,online_invite,fix_ar,tr};
use crate::studio_ui::{self,Icon,SKY,MINT,LILAC,ROSE};
use egui::{self,vec2,Color32 as C,RichText,Ui};

#[derive(Default)]
pub struct RoomView {
    tab:u8,
    pub avatars:std::collections::HashMap<u64,egui::TextureHandle>,
    hide_avatar:bool,
    listed:bool,
    cover:String,
    covers:std::collections::HashMap<String,egui::TextureHandle>,
    query:String,
    selected:String,
    last_scan:Option<std::time::Instant>,
    public:Vec<collab::RoomListing>,
    search:Option<std::sync::mpsc::Receiver<Result<Vec<collab::RoomListing>,String>>>,
    directory_failed:bool,
}

pub(crate) fn wrap(logical:&str,width:f32,measure:impl Fn(&str)->f32)->Vec<String>{
    let mut lines=Vec::new();
    for paragraph in logical.lines(){
        let mut line=String::new();
        for word in paragraph.split_whitespace(){
            let candidate=if line.is_empty(){word.to_string()}else{format!("{line} {word}")};
            if !line.is_empty() && measure(&candidate)>width {
                lines.push(line);
                line=word.to_string();
            }else{line=candidate;}
        }
        if !line.is_empty(){lines.push(line);}
    }
    lines
}

pub fn paragraph(ui:&mut Ui,lang:AppLang,en:&str,ar:&str,color:C){
    let width=ui.available_width().max(80.);
    let rtl=lang==AppLang::Arabic;
    let font=egui::FontId::proportional(15.0);
    let lines=wrap(if rtl{ar}else{en},width,|s|ui.painter().layout_no_wrap(fix_ar(s),font.clone(),color).size().x);
    let (r,_)=ui.allocate_exact_size(vec2(width,lines.len() as f32*23.),egui::Sense::hover());
    let painter=ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
    for (i,line) in lines.iter().enumerate(){
        let (anchor,align)=if rtl{(r.right_top(),egui::Align2::RIGHT_TOP)}else{(r.left_top(),egui::Align2::LEFT_TOP)};
        painter.text(anchor+vec2(0.,i as f32*23.),align,fix_ar(line),font.clone(),color);
    }
}

pub fn guide_font(size:f32)->egui::FontId{
    egui::FontId::new(size,egui::FontFamily::Name("Stick Guide".into()))
}

fn heading(ui:&mut Ui,lang:AppLang,icon:Icon,en:&str,ar:&str,color:C){
    let layout=if lang==AppLang::Arabic {egui::Layout::right_to_left(egui::Align::Center)}
        else {egui::Layout::left_to_right(egui::Align::Center)};
    ui.allocate_ui_with_layout(vec2(ui.available_width(),32.),layout,|ui|{
        let (r,_)=ui.allocate_exact_size(vec2(30.,30.),egui::Sense::hover());
        ui.painter().rect_filled(r,8.,color.gamma_multiply(0.13));
        studio_ui::icon(ui.painter(),r.center(),19.,icon,color);
        ui.label(RichText::new(tr(lang,en,ar)).font(guide_font(18.)).strong().color(color));
    });
}
pub fn avatar(ui:&mut Ui,member:&Participant,textures:&std::collections::HashMap<u64,egui::TextureHandle>){
    let [r,g,b]=member.color;
    let c=C::from_rgb(r,g,b);
    if let Some(tex)=textures.get(&member.id){
        ui.add(egui::Image::new((tex.id(),vec2(30.,30.))).rounding(15.));
    }else{
        let (r,_)=ui.allocate_exact_size(vec2(30.,30.),egui::Sense::hover());
        ui.painter().circle_filled(r.center(),14.,c.gamma_multiply(0.22));
        ui.painter().circle_filled(r.center()-vec2(0.,4.),4.,c);
        ui.painter().rect_filled(egui::Rect::from_center_size(r.center()+vec2(0.,6.),vec2(15.,7.)),4.,c);
    }
}

impl RoomView {
    fn thumbnail(&mut self,ui:&mut Ui,cover:&str) {
        if !self.covers.contains_key(cover){
            if let Some(bytes)=collab::avatar_bytes(cover){
                let n=collab::AVATAR_SIZE;
                let image=egui::ColorImage::from_rgba_unmultiplied([n,n],&bytes);
                self.covers.insert(cover.to_string(),ui.ctx().load_texture("room cover",image,egui::TextureOptions::LINEAR));
            }
        }
        if let Some(tex)=self.covers.get(cover){
            ui.add(egui::Image::new((tex.id(),vec2(34.,34.))).rounding(7.));
        } else {
            let (r,_)=ui.allocate_exact_size(vec2(34.,34.),egui::Sense::hover());
            studio_ui::icon(ui.painter(),r.center(),23.,Icon::Online,SKY);
        }
    }
    fn scan(&mut self) {
        if self.search.is_some(){return;}
        let (tx,rx)=std::sync::mpsc::channel();
        self.covers.clear();
        self.last_scan=Some(std::time::Instant::now());
        self.search=Some(rx);
        std::thread::spawn(move||{let _=tx.send(crate::room_directory::discover());});
    }
}

impl StickApp {
    fn browse_rooms(&mut self,ui:&mut Ui,lang:AppLang){
        use std::time::Duration;
        let label=|en:&str,ar:&str|tr(lang,en,ar);
        if let Some(rx)=&self.room_view.search{
            match rx.try_recv(){
                Err(std::sync::mpsc::TryRecvError::Empty)=>{ui.ctx().request_repaint_after(Duration::from_millis(200));}
                result=>{
                    self.room_view.directory_failed = !matches!(result,Ok(Ok(_)));
                    self.room_view.public=result.ok().and_then(Result::ok).unwrap_or_default();
                    self.room_view.search=None;
                }
            }
        }
        let due=self.room_view.last_scan.is_none_or(|t|t.elapsed()>=Duration::from_secs(30));
        ui.horizontal_wrapped(|ui|{
            ui.add(egui::TextEdit::singleline(&mut self.room_view.query).hint_text(label("Room name or ID","اسم الغرفة أو رقمها")).char_limit(48));
            let busy=self.online_discovery.is_some() || self.room_view.search.is_some();
            if ui.add_enabled(!busy,egui::Button::new(label("Refresh","تحديث"))).clicked() || due {
                self.refresh_online_rooms();
                self.room_view.scan();
            }
            if busy{ui.spinner();}
        });
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        if self.room_view.directory_failed{
            ui.colored_label(ROSE,label("Public search unavailable. Try LAN or an invitation.","البحث العام غير متاح. جرّب الشبكة المحلية أو الدعوة."));
        }
        let rooms:Vec<_>=self.online_rooms.iter().chain(&self.room_view.public)
            .filter(|r|r.matches(&self.room_view.query)).cloned().collect();
        if !rooms.iter().any(|r|r.address==self.room_view.selected && r.room_code==self.online_code_input){
            self.room_view.selected.clear();
            self.online_password.clear();
        }
        egui::ScrollArea::vertical().id_salt("rooms").max_height(198.).show(ui,|ui|{
            if rooms.is_empty() && self.online_discovery.is_none() && self.room_view.search.is_none(){
                ui.label(label("No matching rooms","مفيش غرف مطابقة دلوقتي"));
            }
            for room in rooms {
                ui.horizontal(|ui|{
                    self.room_view.thumbnail(ui,&room.cover);
                    let kind=if room.address.starts_with("iroh-"){"Internet"}else{"LAN"};
                    let access=if room.members>=room.limit {label("Full","كاملة")}else if room.locked{label("Locked","مقفولة")}else{label("Open","مفتوحة")};
                    let caption=format!("{}   #{}    {}/{}   {}   {}",fix_ar(&room.title),room.room_code,room.members,room.limit,access,kind);
                    let selected=self.room_view.selected==room.address;
                    if ui.add_enabled(room.members<room.limit || self.config.vip(),egui::SelectableLabel::new(selected,caption)).clicked(){
                        self.room_view.selected=room.address;
                        self.online_code_input=room.room_code;
                        self.online_password.clear();
                    }
                });
            }
        });
    }

    pub(crate) fn room_artist(&self)->(String,u32){
        let name=self.user_profile.username.trim();
        (if name.is_empty(){"Artist".into()}else{name.chars().take(40).collect()},self.user_profile.get_level_progress().0)
    }

    pub(crate) fn publish_avatar(&self){
        use base64::Engine;
        let Some(session)=&self.online_session else{return};
        let mut data=String::new();
        if !self.room_view.hide_avatar {
            if let Some(image)=self.user_profile.avatar_path.as_deref().and_then(crate::decode_bounded_avatar){
                let n=collab::AVATAR_SIZE as u32;
                let pixels=image.resize_to_fill(n,n,image::imageops::FilterType::Triangle).to_rgba8();
                data=base64::engine::general_purpose::STANDARD.encode(pixels.as_raw());
            }
        }
        session.share_avatar(data);
    }

    pub(crate) fn room_roster(&mut self,ctx:&egui::Context,roster:Vec<Participant>){
        self.room_view.avatars.retain(|id,_|roster.iter().any(|m|m.id==*id));
        for m in &roster{
            if self.online_participants.iter().any(|old|old.id==m.id&&old.avatar==m.avatar)
                && self.room_view.avatars.contains_key(&m.id){continue;}
            self.room_view.avatars.remove(&m.id);
            if let Some(bytes)=collab::avatar_bytes(&m.avatar){
                let image=egui::ColorImage::from_rgba_unmultiplied([collab::AVATAR_SIZE;2],&bytes);
                self.room_view.avatars.insert(m.id,ctx.load_texture(format!("room-avatar-{}",m.id),image,egui::TextureOptions::LINEAR));
            }
        }
        self.online_members=roster.len();
        self.online_participants=roster;
    }

    fn room_action(&mut self,creating:bool,visit:bool)->Result<(),String>{
        let (name,level)=self.room_artist();
        let lang=self.config.lang;
        let pass=if visit {String::new()}else{self.online_password.clone()};
        if creating {
            let title=self.online_room_name.trim().to_owned();
            if title.is_empty()||title.chars().count()>48{return Err(tr(lang,"Use a room name of 1–48 characters.","اكتب اسم غرفة من حرف واحد لحد ٤٨ حرف."));}
            if !pass.is_empty() && pass.trim().chars().count()<4 {
                return Err(tr(lang,"Enter at least four characters.","اكتب ٤ حروف أو أرقام على الأقل."));
            }
            let mut project=self.project.clone();
            project.total_frames=self.timeline_length.max(1);
            let start=if self.online_internet {OnlineSession::host_internet}else{OnlineSession::host_room};
            let session=start(title,pass,self.online_capacity,self.online_mode,project,name,level)?;
            session.configure_listing(self.room_view.cover.clone(),self.room_view.listed);
            self.room_view.listed=false;
            self.room_view.cover.clear();
            self.online_code_input=session.room_code.clone();
            self.online_members=1;
            self.online_session=Some(session);
            self.publish_avatar();
            self.workspace_mode=if self.online_mode==OnlineMode::Animation{WorkspaceMode::AnimationStudio}else{WorkspaceMode::DrawingOnly};
        }else{
            let address=match self.room_view.tab {
                0=>{
                    let invite=online_invite::parse_invite(&self.online_invite_input)
                        .map_err(|_|tr(lang,"Paste the complete Stick invitation.","الصق رابط الدعوة بالكامل."))?;
                    self.online_mode=if invite.animation{OnlineMode::Animation}else{OnlineMode::Drawing};
                    self.online_code_input=invite.code;
                    invite.address
                }
                1=>{
                    let room=self.online_rooms.iter().chain(&self.room_view.public)
                        .find(|r|r.address==self.room_view.selected && r.room_code==self.online_code_input)
                        .ok_or_else(||tr(lang,"Select a room first.","اختار غرفة الأول."))?;
                    if !visit && room.locked && pass.trim().chars().count()<4 {return Err(tr(lang,"Enter the room password","اكتب كلمة سر الغرفة"));}
                    self.online_mode=room.mode;
                    room.address.clone()
                }
                _=>self.online_address.trim().to_owned()
            };
            if !pass.is_empty() && pass.trim().chars().count()<4 {
                return Err(tr(lang,"Enter the room password.","اكتب كلمة سر الغرفة، ٤ حروف أو أرقام على الأقل."));
            }
            self.online_session=Some(if visit{
                OnlineSession::request_visit(address,name,level,self.online_mode)?
            }else{OnlineSession::join_room(address,pass,name,level,self.online_mode)?});
            self.extras.chat.requesting=visit;
        }
        self.online_password.clear();
        self.online_message.clear();
        Ok(())
    }

    fn room_form(&mut self,ui:&mut Ui,lang:AppLang){
        use OnlinePage::*;
        let muted=C::from_rgb(186,199,222);
        let label=|en:&str,ar:&str|tr(lang,en,ar);
        ui.spacing_mut().item_spacing=vec2(8.,9.);
        ui.spacing_mut().button_padding=vec2(10.,7.);
        ui.horizontal_wrapped(|ui|{
            if studio_ui::control(ui,Icon::Back,&label("Home","الرئيسية"),SKY,true,false).clicked(){
                self.leave_online_session();self.online_password.clear();self.online_message.clear();
                self.online_enabled=false;self.online_discovery=None;self.online_rooms.clear();
                self.workspace_mode=WorkspaceMode::Launcher;
            }
            if studio_ui::control(ui,Icon::Help,&label("Room guide","دليل الغرف"),LILAC,true,false).clicked(){
                self.show_online_guide=true;
            }
        });
        if matches!(self.online_page,ChooseMode) {
            self.online_page=CreateRoom;
            self.room_view.tab=0;
            self.online_password.clear();
            self.online_share_address.clear();
        }
        if self.online_session.is_some(){
            ui.spinner();
            if self.extras.chat.requesting {paragraph(ui,lang,"Waiting for host approval…","مستني موافقة صاحب الغرفة…",SKY);}
            else{paragraph(ui,lang,"Connecting to the host…","جاري الاتصال بصاحب الغرفة…",SKY);}
            if ui.button(label("Cancel connection","إلغاء الاتصال")).clicked(){self.leave_online_session();}
            return;
        }
        let previous=self.online_page;
        ui.horizontal_wrapped(|ui|{
            ui.selectable_value(&mut self.online_page,CreateRoom,RichText::new(label("Create room","إنشاء غرفة")).size(18.).strong());
            if ui.selectable_label(self.online_page==JoinRoom && self.room_view.tab!=1,RichText::new(label("Join room","انضمام لغرفة")).size(18.).strong()).clicked(){
                self.online_page=JoinRoom;
                self.room_view.tab=0;
                self.online_password.clear();
            }
            if ui.selectable_label(self.online_page==JoinRoom && self.room_view.tab==1,RichText::new(label("Available rooms","الغرف الموجودة")).size(18.).strong()).clicked(){
                self.online_page=JoinRoom;
                self.room_view.tab=1;
                self.room_view.last_scan=None;
                self.room_view.public.clear();
                self.online_rooms.clear();
                self.room_view.selected.clear();
                self.online_password.clear();
            }
        });
        if previous!=self.online_page {self.online_password.clear();self.online_message.clear();}
        ui.separator();
        let creating=self.online_page==CreateRoom;
        let mut route_changed=false;
        if creating {
            heading(ui,lang,Icon::Online,"Your computer is the room server","جهازك هو سيرفر الغرفة",MINT);
            paragraph(ui,lang,"Stick has no dedicated room server. You share the current project. When you leave normally, the earliest connected guest takes over.",
                "مفيش سيرفر غرف خاص بالبرنامج. هتشارك المشروع الحالي. لو خرجت بشكل عادي، أول ضيف لسه متصل هيستلم الاستضافة.",muted);
            ui.horizontal_wrapped(|ui|{
                route_changed|=ui.selectable_value(&mut self.online_internet,true,label("Internet","إنترنت")).changed();
                route_changed|=ui.selectable_value(&mut self.online_internet,false,"LAN / Tailscale").changed();
            });
            paragraph(ui,lang,"Room name","اسم الغرفة",SKY);
            ui.add(egui::TextEdit::singleline(&mut self.online_room_name).char_limit(48).desired_width(f32::INFINITY));
            ui.horizontal(|ui|{
                use base64::Engine;
                self.room_view.thumbnail(ui,&self.room_view.cover.clone());
                if ui.button(label("Room picture","صورة الغرفة")).clicked(){
                    if let Some(path)=rfd::FileDialog::new().add_filter("Image",&["png","webp","jpg","jpeg"]).pick_file(){
                        if let Some(img)=path.to_str().and_then(crate::decode_bounded_avatar){
                            let n=collab::AVATAR_SIZE as u32;
                            let bytes=img.resize_to_fill(n,n,image::imageops::FilterType::Triangle).to_rgba8();
                            self.room_view.cover=base64::engine::general_purpose::STANDARD.encode(bytes.as_raw());
                        }else{self.online_message=label("Invalid image","الصورة غير صالحة");}
                    }
                }
                if !self.room_view.cover.is_empty() && ui.button(label("Remove","إزالة")).clicked(){self.room_view.cover.clear();}
            });
            if self.online_internet{
                ui.checkbox(&mut self.room_view.listed,label("List in available rooms","إظهار في الغرف الموجودة"));
                if self.room_view.listed {
                    paragraph(ui,lang,"Public Nostr relays can retain the room name, picture, invite and occupancy. Anyone can find it. Set a password to limit entry.",
                        "الاسم والصورة والدعوة وعدد المشاركين هيظهروا للكل، وخوادم نوستر العامة ممكن تحتفظ بيهم. حط كلمة سر لو عايز تقيّد الدخول.",ROSE);
                }
            }
        }else if self.room_view.tab==1{
            self.browse_rooms(ui,lang);
        }else{
            heading(ui,lang,Icon::Open,"How do you want to join?","هتدخل الغرفة إزاي؟",SKY);
            ui.horizontal_wrapped(|ui|{
                for (tab,en,ar) in [(0,"Invitation","رابط دعوة"),(2,"Direct address","عنوان مباشر")]{
                    route_changed|=ui.selectable_value(&mut self.room_view.tab,tab,label(en,ar)).changed();
                }
            });
            match self.room_view.tab {
                0=>{
                    paragraph(ui,lang,"Paste the invitation from your host. The drawing mode is selected automatically.",
                        "الصق الدعوة اللي بعتها صاحب الغرفة. وضع الرسم أو الأنيميشن هيتحدد تلقائي.",muted);
                    ui.add(egui::TextEdit::singleline(&mut self.online_invite_input).hint_text("stick://join?…").char_limit(512).desired_width(f32::INFINITY));
                }
                _=>{ui.add(egui::TextEdit::singleline(&mut self.online_address).hint_text("192.168.1.4:47554").char_limit(253).desired_width(f32::INFINITY));}
            }
            paragraph(ui,lang,"Save your work first. Your computer may become the next host.",
                "احفظ شغلك قبل الدخول. جهازك ممكن يبقى سيرفر الغرفة لما الهوست يخرج.",MINT);
        }
        if route_changed {self.online_password.clear();self.online_message.clear();}
        if creating||self.room_view.tab==2 {
            ui.horizontal_wrapped(|ui|{
                ui.selectable_value(&mut self.online_mode,OnlineMode::Drawing,label("Drawing","رسم"));
                ui.selectable_value(&mut self.online_mode,OnlineMode::Animation,label("Animation","أنيميشن"));
            });
        }
        if creating {
            ui.add(egui::Slider::new(&mut self.online_capacity,2..=12).integer().text(label("People including you","العدد معاك")));
        }
        let selected=self.online_rooms.iter().chain(&self.room_view.public).find(|r|r.address==self.room_view.selected);
        let online=if creating {self.online_internet}else if self.room_view.tab==1{selected.is_some_and(|r|r.address.starts_with("iroh-"))}else{self.room_view.tab==0 &&
            online_invite::parse_invite(&self.online_invite_input).map_or(true,|v|v.address.starts_with("iroh-"))};
        if creating || self.room_view.tab!=1 || selected.is_some_and(|r|r.locked) {
            paragraph(ui,lang,"Password · leave blank for open rooms, otherwise 4+ characters",
                "كلمة السر اختيارية • سيبها فاضية للغرفة المفتوحة، أو اكتب ٤ حروف أو أرقام على الأقل",SKY);
            ui.add(egui::TextEdit::singleline(&mut self.online_password).password(true).char_limit(128).desired_width(f32::INFINITY));
        }
        if online {
            paragraph(ui,lang,"Encrypted Iroh connection via n0 relays. Peers may see your IP. Use a unique password and send it separately.",
                "الاتصال مشفّر عبر خوادم ربط خارجية. المشاركين ممكن يشوفوا عنوان جهازك. اختار كلمة سر خاصة بالغرفة وابعتها لوحدها.",muted);
        }else{
            paragraph(ui,lang,"Direct TCP is unencrypted. Use a trusted network.","الاتصال المباشر غير مشفّر. استخدم شبكة موثوقة.",muted);
        }
        if self.user_profile.avatar_path.is_some(){
            ui.checkbox(&mut self.room_view.hide_avatar,label("Hide my artist photo in this room","إخفاء صورة الفنان داخل الغرفة"));
        }
        let allow_request=!creating && self.config.vip() && self.room_view.tab==1 && selected.is_some_and(|r|r.locked || r.members>=r.limit);
        if allow_request && ui.button(egui::RichText::new(label("VIP • Ask host for a visitor seat","VIP • طلب دخول كضيف من صاحب الغرفة")).color(C::from_rgb(255,204,95))).clicked(){
            if let Err(e)=self.room_action(false,true){self.online_message=e;}
            return;
        }
        let action=if creating {label("Create and start","إنشاء وبدء الغرفة")}else{label("Join room","دخول الغرفة")};
        if ui.add_sized([ui.available_width(),42.],egui::Button::new(RichText::new(action).size(17.).strong().color(C::WHITE))
            .fill(C::from_rgb(26,119,107)).rounding(9.)).clicked(){
            if let Err(e)=self.room_action(creating,false){self.online_message=e;}
        }
        if !self.online_message.is_empty(){
            let msg=match self.online_message.as_str() {
                "Incorrect room password"=>label("Incorrect room password","كلمة السر مش صحيحة"),
                "Internet relay unavailable. Try LAN."|"No supported relay available"=>label("Cannot reach the relay. Retry or choose LAN.","خادم الربط مش متاح. جرّب تاني أو اختار الشبكة المحلية."),
                "Internet room unreachable. Ask for a fresh invitation or try LAN."=>label("Ask for a fresh invitation or try LAN.","اطلب دعوة جديدة من المضيف أو جرّب الشبكة المحلية."),
                "Visit not approved"=>label("Request declined, expired or visitor seat in use","الطلب اترفض أو انتهى وقته أو مقعد الضيف مشغول"),
                "Room is full"=>label("Room is full","الغرفة كاملة"),
                "Invalid name or client protocol"=>label("Update both copies of Stick.","حدّث البرنامج على الجهازين."),
                _=>self.online_message.clone(),
            };
            ui.colored_label(ROSE,msg);
        }
    }

    pub(crate) fn render_online_lobby(&mut self,ctx:&egui::Context){
        let lang=self.config.lang;
        egui::CentralPanel::default().frame(egui::Frame::none().fill(C::from_rgb(27,23,25))).show(ctx,|ui|{
            egui::ScrollArea::vertical().id_salt("room_wizard").auto_shrink([false,false]).show(ui,|ui|{
                let width=(ui.available_width()-60.).clamp(225.,540.);
                ui.add_space(18.);
                ui.vertical_centered(|ui|{
                    ui.heading(RichText::new("Stick Online").size(29.).color(SKY).strong());
                });
                ui.add_space(12.);
                ui.horizontal_top(|ui|{
                    ui.add_space(((ui.available_width()-width-46.)*0.5).max(0.));
                    egui::Frame::none().inner_margin(19.).rounding(15.).fill(C::from_rgb(45,37,36))
                        .stroke(egui::Stroke::new(1_f32,C::from_rgb(92,70,54))).show(ui,|ui|{
                        ui.vertical(|ui|{ui.set_width(width);self.room_form(ui,lang);});
                    });
                });
                ui.add_space(18.);
            });
        });
    }

    pub(crate) fn render_guides(&mut self,ctx:&egui::Context,lang:AppLang){
        let online=self.show_online_guide;
        if !online&&!self.show_features_guide{return;}
        let mut open=true;
        let mut close=ctx.input(|i|i.key_pressed(egui::Key::Escape));
        let title=if online {tr(lang,"Online guide","دليل الغرف")}else{tr(lang,"Stick guide","دليل استخدام ستيك")};
        let steps=if online {&ROOM_STEPS[..]}else{&TOOL_STEPS[..]};
        egui::Window::new(title).open(&mut open).resizable(true).collapsible(false)
            .default_width(515.).min_width(260.).show(ctx,|ui|{
                egui::ScrollArea::vertical().max_height((ctx.screen_rect().height()*0.62).clamp(170.,540.)).show(ui,|ui|{
                    for (i,&(kind,en,ar,body,arabic)) in steps.iter().enumerate(){
                        let c=[SKY,LILAC,MINT][i%3];
                        egui::Frame::none().fill(C::from_rgb(28,36,50)).rounding(9.).inner_margin(11.).show(ui,|ui|{
                            heading(ui,lang,kind,en,ar,c);
                            paragraph(ui,lang,body,arabic,C::from_rgb(218,227,243));
                        });
                        ui.add_space(5.);
                    }
                });
                ui.horizontal_wrapped(|ui|{
                    if ui.button(tr(lang,"Close","إغلاق")).clicked(){close=true;}
                    if online {ui.hyperlink_to(tr(lang,"Full guide","الدليل الكامل"),"https://github.com/KaniEGY/Stick/blob/main/STICK_ONLINE_GUIDE.md");}
                });
            });
        if close||!open {self.show_features_guide=false;self.show_online_guide=false;}
    }
}
type Step=(Icon,&'static str,&'static str,&'static str,&'static str);
const ROOM_STEPS:[Step;6]=[
    (Icon::Online,"01   Host","١   إنشاء غرفة","Update both devices. Choose drawing or animation and enter a name. An optional password needs at least four characters.",
    "حدّث البرنامج على الجهازين. اختار إنشاء غرفة وحدّد رسم أو أنيميشن. اكتب اسم الغرفة. كلمة السر اختيارية، ٤ حروف أو أرقام على الأقل."),
    (Icon::Open,"02   Invite","٢   إرسال الدعوة","Copy the invitation above the canvas. Send the password separately to trusted people. External files stay local. Project messages are limited to 8 MiB.",
    "انسخ الدعوة من فوق اللوحة وابعت كلمة السر لوحدها لناس بتثق فيهم. ملفات الميديا والفرش الخارجية مش بتتنقل. الحد للرسالة الواحدة ٨ ميبيبايت."),
    (Icon::Arrow,"03   Join","٣   دخول الغرفة","Save your work. Choose Join room, paste the entire link and enter a password if required. Internet connections use Iroh and n0 relays. Peers may see your IP.",
    "احفظ شغلك. اختار انضمام لغرفة والصق الرابط كامل واكتب كلمة السر لو الغرفة مقفولة. اتصال الإنترنت بيستخدم خوادم ربط خارجية، والمشاركين ممكن يشوفوا عنوان جهازك."),
    (Icon::Settings,"04   Permissions","٤   صلاحيات الأعضاء","In Host controls change room names, switch guests to view only, change colors or remove a guest. Photos are small profile thumbnails.",
    "افتح إدارة الغرفة لتغيير اسم العضو في الجلسة أو منعه من الرسم. كليك يمين لتغيير اللون أو الطرد. تقدر تخفي صورة الفنان قبل الدخول."),
    (Icon::Loop,"05   Leave","٥   نقل الاستضافة","Your device hosts the project. Use Leave room to pass hosting to the earliest remaining guest. Copy a new invite after a transfer. Sudden power or network loss can interrupt the room.",
    "جهازك بيستضيف المشروع. استخدم مغادرة الغرفة عشان أول ضيف متصل يستلم الاستضافة. انسخ دعوة جديدة بعد النقل. انقطاع الكهرباء أو الشبكة فجأة ممكن يوقف الغرفة."),
    (Icon::Help,"Local network","الشبكة المحلية","Use local search, the 8-digit code or a direct address on a trusted network. LAN uses TCP 47554 and UDP 47553. Keep the firewall enabled. Tailscale is optional.",
    "ابحث عن الغرفة على شبكة موثوقة أو استخدم عنوان الجهاز. كود الـ٨ أرقام للغرف المكتشفة بس. الاتصال المحلي غير مشفّر. سيب جدار الحماية شغّال."),
];
const TOOL_STEPS:[Step;6]=[
    (Icon::Draw,"Drawing","الرسم","Choose a brush and set its size and pressure. Drag the divider left for icons and shortcuts. Hover over an icon for its name.",
    "اختار فرشة واضبط حجمها وضغطها. اسحب حافة شريط الأدوات للشمال للاختصار. وقّف المؤشر فوق أيقونة عشان تشوف اسمها."),
    (Icon::Loop,"Wiggle","الفرشة المتحرّكة","Set cycles per second and travel as a percentage of the longest side of the stroke. Only new strokes change. Extend the timeline to export motion.",
    "اضبط عدد الهزّات في الثانية ونسبة الحركة من أكبر بُعد للخط. التعديل للخطوط الجديدة بس. مدّ التايم لاين لأكتر من فريم عشان تصدّر الحركة."),
    (Icon::Animate,"Animation","الأنيميشن","Extend a hold, add a key or create a blank frame. Use onion skin to compare poses. Export motion as GIF or video.",
    "مدّ مدة الفريم أو ضيف مفتاح جديد أو فريم فاضي. فعّل عرض الفريمات المجاورة للمقارنة. صدّر الحركة فيديو أو صورة متحركة."),
    (Icon::Delete,"Perspective","المنظور","Use the grid to add a guide. Remove it from the layer list with the × button. Undo restores it.",
    "اضغط الشبكة لإضافة طبقة المنظور. اضغط علامة الحذف جنبها في الطبقات وأكّد الحذف. التراجع بيرجّعها."),
    (Icon::Online,"Online","الرسم سوا","Create a room or paste an invite. See the room guide for hosting, permissions and private connections.",
    "أنشئ غرفة أو استعمل رابط دعوة. دليل الغرف فيه خطوات الاتصال ونقل الاستضافة والتحكم في صلاحيات المشاركين."),
    (Icon::Update,"Projects and shortcuts","المشاريع والاختصارات","Save local projects, check for updates and use optional Drive backups. Press F1 in the editor for shortcuts.",
    "احفظ مشروعك على الجهاز. تقدر تحدّث البرنامج من الرئيسية وتستخدم النسخ الاحتياطي الاختياري. اضغط F1 داخل المحرر للاختصارات."),
];

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn arabic_wraps_before_bidi_reordering(){
        let text="افتح الغرفة ثم انسخ الرابط وابعته لصاحبك";
        let lines=wrap(text,14.,|s|s.chars().count() as f32);
        assert!(lines.len()>1);
        assert_eq!(lines.join(" "),text);
    }
    #[test]
    fn forms_render_in_both_languages(){
        let ctx=egui::Context::default();
        let mut app=StickApp::new(&ctx);
        for lang in [AppLang::English,AppLang::Arabic]{
            app.config.lang=lang;
            for page in [OnlinePage::JoinRoom,OnlinePage::CreateRoom]{
                app.online_page=page;
                for tab in 0..3{
                    app.room_view.tab=tab;
                    let out=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(410.,735.))),..Default::default()},|ctx|app.render_online_lobby(ctx));
                    assert!(!out.shapes.is_empty());
                    assert!(app.online_session.is_none());
                }
            }
        }
    }
}
