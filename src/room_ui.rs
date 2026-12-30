//! Keep Arabic paragraphs in logical order until each display line is known.
use crate::{AppLang,OnlineMode,OnlinePage,OnlineSession,StickApp,WorkspaceMode,Participant,collab,online_invite,fix_ar,tr};
use crate::studio_ui::{self,Icon,SKY,MINT,LILAC,ROSE};
use egui::{self,vec2,Color32 as C,RichText,Ui};

#[derive(Default)]
pub struct RoomView {
    tab:u8,
    host_only:bool,
    managed:bool,
    pub avatars:std::collections::HashMap<u64,egui::TextureHandle>,
    hide_avatar:bool,
    invite_only:bool,
    pub(crate) cover:String,
    covers:std::collections::HashMap<String,egui::TextureHandle>,
    query:String,
    selected:String,
    last_scan:Option<std::time::Instant>,
    public:Vec<collab::RoomListing>,
    search:Option<std::sync::mpsc::Receiver<Result<crate::room_directory::Search,String>>>,
    cache:crate::room_directory::Cache,
    partial:bool,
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
    // Position-independent cache: moving a window does not change line
    // breaks. Keep one size per widget, including across live resizing.
    type Wrapped = (egui::Id, std::sync::Arc<Vec<String>>);
    let slot=ui.next_auto_id().with("stick-paragraph");
    let body=if rtl {ar} else {en};
    let key=egui::Id::new((body,rtl,width.to_bits(),ui.ctx().pixels_per_point().to_bits()));
    let lines=ui.data(|d|d.get_temp::<Wrapped>(slot)).filter(|(k,_)|*k==key)
        .map(|(_,v)|v).unwrap_or_else(||{
            let logical=wrap(body,width,|s|ui.painter().layout_no_wrap(fix_ar(s),font.clone(),color).size().x);
            let v=std::sync::Arc::new(logical.iter().map(|s|fix_ar(s)).collect::<Vec<_>>());
            ui.data_mut(|d|d.insert_temp(slot,(key,v.clone())));
            v
        });
    let (r,_)=ui.allocate_exact_size(vec2(width,lines.len() as f32*23.),egui::Sense::hover());
    if !ui.is_rect_visible(r){return;}
    let painter=ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
    for (i,line) in lines.iter().enumerate(){
        let (anchor,align)=if rtl{(r.right_top(),egui::Align2::RIGHT_TOP)}else{(r.left_top(),egui::Align2::LEFT_TOP)};
        painter.text(anchor+vec2(0.,i as f32*23.),align,line,font.clone(),color);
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
        crate::menu_motion::pin(ui.ctx(),tex);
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
            crate::menu_motion::pin(ui.ctx(),tex);
            ui.add(egui::Image::new((tex.id(),vec2(34.,34.))).rounding(7.));
        } else {
            let (r,_)=ui.allocate_exact_size(vec2(34.,34.),egui::Sense::hover());
            studio_ui::icon(ui.painter(),r.center(),23.,Icon::Online,SKY);
        }
    }
    fn refresh_listings(&mut self) {
        self.public = self.cache.rooms();
        if !self.covers.is_empty() {
            let active: std::collections::HashSet<_> =
                self.public.iter().map(|r| r.cover.as_str()).collect();
            self.covers.retain(|cover, _| active.contains(cover.as_str()));
        }
    }
    fn accept_search(&mut self,search:Option<crate::room_directory::Search>){
        self.directory_failed=search.is_none();
        if let Some(result)=search{
            self.partial=result.responding<result.total;
            self.cache.accept(result,std::time::Instant::now());
            self.refresh_listings();
        }
        self.search=None;
    }
    fn expire_cache(&mut self,now:std::time::Instant){
        if self.cache.expire(now){self.refresh_listings();}
    }
    fn take_invite(&mut self)->Option<String>{
        online_invite::parse_invite(&self.query).ok()?;
        self.tab=0;
        self.selected.clear();
        Some(std::mem::take(&mut self.query))
    }
    fn scan(&mut self) {
        if self.search.is_some(){return;}
        let (tx,rx)=std::sync::mpsc::channel();
        self.last_scan=Some(std::time::Instant::now());
        self.search=Some(rx);
        std::thread::spawn(move||{let _=tx.send(crate::room_directory::discover());});
    }
}

fn public_notice(ui:&mut Ui,lang:AppLang){
    paragraph(ui,lang,"Public relays may retain the title, picture, invitation and occupancy. Anyone can join without a password.",
        "الاسم والصورة والدعوة وعدد المشاركين هيظهروا للكل، وخوادم الدليل ممكن تحتفظ بيهم. لو سيبت كلمة السر فاضية أي حد يقدر يدخل.",ROSE);
}

pub fn listing_controls(ui:&mut Ui,lang:AppLang,session:&OnlineSession){
    use crate::room_directory::Status::*;
    let label=|en:&str,ar:&str|tr(lang,en,ar);
    let status=session.listing_status();
    if ui.button(format!("#{}",session.room_code)).on_hover_text(label("Copy room ID","نسخ رقم الغرفة")).clicked(){
        ui.output_mut(|out|out.copied_text=session.room_code.clone());
    }
    if status==Private{
        ui.menu_button(label("Invite only · List room","بالدعوة فقط • إظهار الغرفة"),|ui|{
            ui.set_width(325.);
            public_notice(ui,lang);
            if ui.button(label("List in available rooms","إظهار في الغرف الموجودة")).clicked(){
                session.set_listed(true);
                ui.close_menu();
            }
        });
        return;
    }
    match status{
        Publishing=>{ui.spinner();ui.label(label("Publishing room…","جاري نشر الغرفة…"));},
        Listed=>{ui.colored_label(MINT,label("Listed in available rooms","ظاهرة في الغرف الموجودة"));},
        Unconfirmed=>{
            ui.colored_label(ROSE,label("Listing unconfirmed · Share the invite","النشر ما اتأكدش • ابعت الدعوة"));
            if ui.button(label("Retry","إعادة المحاولة")).clicked(){session.set_listed(true);}
        },
        Private=>{}
    }
    if ui.button(label("Stop listing","إيقاف الظهور")).on_hover_text(label(
        "Stops advertising. Cached listings may last up to 105 seconds and existing links still work.",
        "الإعلان ممكن يفضل لحد ١٠٥ ثواني. الدعوات اللي اتبعتت هتفضل شغالة.")).clicked(){session.set_listed(false);}
}

impl StickApp {
    fn browse_rooms(&mut self,ui:&mut Ui,lang:AppLang){
        use std::time::Duration;
        let label=|en:&str,ar:&str|tr(lang,en,ar);
        if let Some(rx)=&self.room_view.search{
            match rx.try_recv(){
                Err(std::sync::mpsc::TryRecvError::Empty)=>{ui.ctx().request_repaint_after(Duration::from_millis(200));}
                result=>self.room_view.accept_search(result.ok().and_then(Result::ok)),
            }
        }
        self.room_view.expire_cache(std::time::Instant::now());
        let interval=if self.room_view.directory_failed || self.room_view.partial || self.room_view.public.is_empty(){12}else{19};
        let due=self.room_view.last_scan.is_none_or(|t|t.elapsed()>=Duration::from_secs(interval));
        ui.horizontal_wrapped(|ui|{
            ui.add(egui::TextEdit::singleline(&mut self.room_view.query)
                .hint_text(label("Room name, ID or full invitation","اسم الغرفة أو رقمها أو رابط الدعوة"))
                .desired_width((ui.available_width()-125.).max(120.)).char_limit(512));
            let busy=self.online_discovery.is_some() || self.room_view.search.is_some();
            if ui.add_enabled(!busy,egui::Button::new(label("Refresh","تحديث"))).clicked() || (due && !busy) {
                self.refresh_online_rooms();
                self.room_view.scan();
            }
            if self.online_discovery.is_some() || self.room_view.search.is_some(){ui.spinner();}
        });
        if let Some(invite)=self.room_view.take_invite(){
            self.online_invite_input=invite;
            self.online_password.clear();
            self.online_message.clear();
            ui.ctx().request_repaint();
            return;
        }
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        if self.room_view.directory_failed{
            paragraph(ui,lang,"Internet search failed. Retrying automatically. Showing local rooms and recent results.",
                "تعذّر البحث على الإنترنت. هنعيد المحاولة تلقائي. المعروض غرف الشبكة وآخر نتائج وصلتنا.",ROSE);
        }else if self.room_view.partial{
            paragraph(ui,lang,"Some directories did not respond. Results may be incomplete.",
                "بعض خوادم الغرف ما ردّتش. ممكن تكون فيه غرف مش ظاهرة.",SKY);
        }
        let mut seen=std::collections::HashSet::new();
        let rooms:Vec<_>=self.online_rooms.iter().chain(&self.room_view.public)
            .filter(|r|r.matches(&self.room_view.query) && seen.insert(r.address.as_str())).cloned().collect();
        if !rooms.iter().any(|r|r.protocol==collab::PROTOCOL && r.address==self.room_view.selected && r.room_code==self.online_code_input){
            self.room_view.selected.clear();
            self.online_password.clear();
        }
        if rooms.is_empty() && self.online_discovery.is_none() && self.room_view.search.is_none(){
            if !self.room_view.directory_failed{
                ui.label(if self.room_view.query.trim().is_empty(){label("No rooms found yet","ملقيناش غرف لحد دلوقتي")}
                    else{label("No match. Check the name or ID.","مفيش تطابق. راجع الاسم أو الرقم.")});
            }
            paragraph(ui,lang,"Ask the host to list the room above the canvas or paste their full invite here. LAN rooms require the same network or Tailscale.",
                "خلّي صاحبك يختار إظهار الغرفة من فوق اللوحة، أو الصق رابط الدعوة كامل هنا. الغرف المحلية بتحتاج نفس الشبكة أو تايل سكيل.",MINT);
        }
        egui::ScrollArea::vertical().id_salt("rooms").max_height(198.).show(ui,|ui|{
            for room in rooms {
                ui.horizontal(|ui|{
                    self.room_view.thumbnail(ui,&room.cover);
                    let kind=if room.address.starts_with("iroh-"){"Internet"}else{"LAN"};
                    let access=if room.protocol!=collab::PROTOCOL{label("Host needs update","المضيف محتاج يحدّث")}else if room.members>=room.limit {label("Full","كاملة")}else if room.locked{label("Locked","مقفولة")}else{label("Open","مفتوحة")};
                    let access=if room.managed{format!("{} • {}",access,label("Managed","بإدارة Stick"))}else{access};
                    let caption=format!("{}   #{}    {}/{}   {}   {}",fix_ar(&room.title),room.room_code,room.members,room.limit,access,kind);
                    if room.protocol==collab::PROTOCOL {
                        if let Ok(url)=online_invite::make_invite(&room.address,&room.room_code,room.mode==OnlineMode::Animation){
                            self.pin_invite(ui,lang,&url,&room.title);
                        }
                    }
                    let selected=self.room_view.selected==room.address;
                    if ui.add_enabled(room.protocol==collab::PROTOCOL && (room.members<room.limit || self.extras.staff.is_some()),egui::SelectableLabel::new(selected,caption)).clicked(){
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
        let Some(session)=&self.online_session else{return};
        let data=if self.room_view.hide_avatar {String::new()}else{self.pictures.thumb.clone()};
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

    fn room_action(&mut self,creating:bool,visit:bool,admin:bool)->Result<(),String>{
        let (name,level)=self.room_artist();
        let lang=self.config.lang;
        if self.pictures.busy() || self.departure.busy(){return Err(tr(lang,"Please wait a moment.","استنى لحظة لحد ما نخلّص."));}
        let pass=if visit || admin {String::new()}else{self.online_password.clone()};
        if creating {
            let title=self.online_room_name.trim().to_owned();
            if title.is_empty()||title.chars().count()>48{return Err(tr(lang,"Use a room name of 1–48 characters.","اكتب اسم غرفة من حرف واحد لحد ٤٨ حرف."));}
            if !pass.is_empty() && pass.trim().chars().count()<4 {
                return Err(tr(lang,"Enter at least four characters.","اكتب ٤ حروف أو أرقام على الأقل."));
            }
            let mut project=self.project.clone();
            project.total_frames=self.timeline_length.max(1);
            crate::owned_layers::start(&mut project);
            let start=if self.online_internet && self.room_view.managed {OnlineSession::host_managed}
                else if self.online_internet {OnlineSession::host_internet}else{OnlineSession::host_room};
            let session=start(title,pass,collab::MAX_MEMBERS,self.online_mode,project.clone(),name,level)?;
            self.room_view.managed=false;
            self.project=project;self.undo_stack.clear();self.redo_stack.clear();
            session.configure_listing(self.room_view.cover.clone(),!self.room_view.invite_only);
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
                        .find(|r|r.protocol==collab::PROTOCOL && r.address==self.room_view.selected && r.room_code==self.online_code_input)
                        .ok_or_else(||tr(lang,"Select a room first.","اختار غرفة الأول."))?;
                    if !visit && !admin && room.locked && pass.trim().chars().count()<4 {return Err(tr(lang,"Enter the room password","اكتب كلمة سر الغرفة"));}
                    self.online_mode=room.mode;
                    room.address.clone()
                }
                _=>self.online_address.trim().to_owned()
            };
            if !admin && !visit && !pass.is_empty() && pass.trim().chars().count()<4 {
                return Err(tr(lang,"Enter the room password.","اكتب كلمة سر الغرفة، ٤ حروف أو أرقام على الأقل."));
            }
            self.online_session=Some(if admin{
                let staff=self.extras.staff.clone().ok_or_else(||tr(lang,"Activate admin mode first.","فعّل كود الأدمن الأول."))?;
                let cap=if self.room_view.host_only{0}else{collab::mesh::AUTO_CAP};
                OnlineSession::join_managed(address,name,level,self.online_mode,staff,cap)?
            }else if visit{
                OnlineSession::request_visit(address,name,level,self.online_mode)?
            }else if address.starts_with("iroh-")&&!self.room_view.host_only{
                OnlineSession::join_assisted(address,pass,name,level,self.online_mode,collab::mesh::AUTO_CAP)?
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
                self.room_view.managed=false;
                self.leave_online_session();self.online_password.clear();self.online_message.clear();
                self.online_enabled=false;self.online_discovery=None;self.online_rooms.clear();
                self.workspace_mode=WorkspaceMode::Launcher;
            }
            if studio_ui::control(ui,Icon::Help,&label("Room guide","دليل الغرف"),LILAC,true,false).clicked(){
                self.show_online_guide=true;
            }
            self.vip_star(ui,lang);
            if self.extras.staff.is_some() {ui.colored_label(C::GOLD,label("Admin enabled","الأدمن مفعّل"));}
        });
        if matches!(self.online_page,ChooseMode) {
            self.online_page=CreateRoom;
            self.room_view.managed=false;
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
        ui.horizontal_wrapped(|ui| {
            let page=if self.online_page==CreateRoom {0} else if self.room_view.tab==1 {2} else {1};
            for (index,(kind,tint,en,ar)) in [
                (Icon::RoomCreate,MINT,"Create room","إنشاء غرفة"),
                (Icon::RoomJoin,SKY,"Join room","انضمام لغرفة"),
                (Icon::RoomList,LILAC,"Available rooms","الغرف الموجودة")
            ].into_iter().enumerate() {
                let selected=page==index;
                let (rect,hit)=ui.allocate_exact_size(vec2(56.,41.),egui::Sense::click());
                let glow=ui.ctx().animate_bool_with_time(hit.id.with("over"),hit.hovered()||selected,0.12);
                let ink=if selected || hit.hovered(){tint}else{C::from_rgb(204,201,205)};
                ui.painter().rect_filled(rect,9.,C::from_rgb(47,41,43));
                ui.painter().rect_filled(rect,9.,tint.gamma_multiply(0.14*glow));
                ui.painter().rect_stroke(rect.shrink(0.5),9.,egui::Stroke::new(1_f32,tint.gamma_multiply(0.18+0.62*glow)));
                studio_ui::icon(ui.painter(),rect.center(),21.+glow*2.,kind,ink);
                let desc=label(en,ar);
                hit.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,desc.clone()));
                if hit.on_hover_text(desc).clicked() && !selected {
                    self.online_password.clear();
                    self.online_message.clear();
                    self.online_page=if index==0 {CreateRoom}else{JoinRoom};
                    self.room_view.tab=usize::from(index==2) as u8;
                    if index==2 {
                        self.room_view.last_scan=None;
                        self.room_view.query.clear();
                        self.room_view.selected.clear();
                    }
                }
            }
        });
        if previous!=self.online_page {self.room_view.managed=false;self.online_password.clear();self.online_message.clear();}
        ui.separator();
        let creating=self.online_page==CreateRoom;
        let mut route_changed=false;
        if creating {
            heading(ui,lang,Icon::Online,"Your computer is the room server","جهازك هو سيرفر الغرفة",MINT);
            paragraph(ui,lang,"Up to 16 people. The first eligible member takes over automatically.",
                "لحد ١٦ شخص. أول عضو مؤهّل بيستلم الاستضافة تلقائيًا.",muted);
            ui.horizontal_wrapped(|ui|{
                route_changed|=ui.selectable_value(&mut self.online_internet,true,label("Internet","إنترنت")).changed();
                route_changed|=ui.selectable_value(&mut self.online_internet,false,"LAN / Tailscale").changed();
            });
            paragraph(ui,lang,"Room name","اسم الغرفة",SKY);
            ui.add(egui::TextEdit::singleline(&mut self.online_room_name).char_limit(48).desired_width(f32::INFINITY));
            ui.horizontal(|ui|{
                self.room_view.thumbnail(ui,&self.room_view.cover.clone());
                if self.pictures.busy(){ui.spinner();}else{
                    if ui.button(label("Room picture","صورة الغرفة")).clicked(){
                        self.choose_picture(ui.ctx(),crate::portrait::Kind::Cover);
                    }
                    if !self.room_view.cover.is_empty() && ui.button(label("Remove","إزالة")).clicked(){self.room_view.cover.clear();}
                }
            });
            if self.online_internet{
                ui.horizontal_wrapped(|ui|{
                    ui.selectable_value(&mut self.room_view.invite_only,false,label("Show in available rooms","ظاهرة في الغرف الموجودة"));
                    ui.selectable_value(&mut self.room_view.invite_only,true,label("Invite only","بالدعوة فقط"));
                });
                if self.room_view.invite_only{
                    paragraph(ui,lang,"Share the full invite. This room will not appear in search.",
                        "الغرفة مش هتظهر في البحث. ابعت رابط الدعوة كامل لأصحابك.",MINT);
                }else{public_notice(ui,lang);}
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
                    if ui.add(egui::TextEdit::singleline(&mut self.online_invite_input).hint_text("stick://join?…").char_limit(512).desired_width(f32::INFINITY)).changed(){
                        self.online_password.clear();
                        self.online_message.clear();
                    }
                    self.saved_invites(ui,lang);
                }
                _=>{ui.add(egui::TextEdit::singleline(&mut self.online_address).hint_text("192.168.1.4:47554").char_limit(253).desired_width(f32::INFINITY));}
            }
            paragraph(ui,lang,"Save your work first. Your computer may become the next host.",
                "احفظ شغلك قبل الدخول. جهازك ممكن يبقى سيرفر الغرفة لما الهوست يخرج.",MINT);
        }
        if route_changed {self.room_view.managed=false;self.online_password.clear();self.online_message.clear();}
        if creating||self.room_view.tab==2 {
            ui.horizontal_wrapped(|ui|{
                ui.selectable_value(&mut self.online_mode,OnlineMode::Drawing,label("Drawing","رسم"));
                ui.selectable_value(&mut self.online_mode,OnlineMode::Animation,label("Animation","أنيميشن"));
            });
        }
        let selected=self.online_rooms.iter().chain(&self.room_view.public).find(|r|r.address==self.room_view.selected);
        if !creating && self.room_view.tab==1 && selected.is_none(){
            if !self.online_message.is_empty(){ui.colored_label(ROSE,&self.online_message);}
            return;
        }
        let online=if creating {self.online_internet}else if self.room_view.tab==1{selected.is_some_and(|r|r.address.starts_with("iroh-"))}else{self.room_view.tab==0 &&
            online_invite::parse_invite(&self.online_invite_input).map_or(true,|v|v.address.starts_with("iroh-"))};
        if creating || self.room_view.tab!=1 || selected.is_some_and(|r|r.locked) {
            paragraph(ui,lang,"Password · leave blank for open rooms, otherwise 4+ characters",
                "كلمة السر • اختياري للمضيف، ٤ رموز أو أكتر",SKY);
            ui.add(egui::TextEdit::singleline(&mut self.online_password).password(true).char_limit(128).desired_width(f32::INFINITY));
        }
        if online {
            paragraph(ui,lang,"Encrypted · peers may see your IP. Send passwords separately.","اتصال مشفّر • عنوان IP ممكن يظهر للأعضاء. ابعت كلمة السر لوحدها.",muted);
            if creating{
                ui.checkbox(&mut self.room_view.managed,label("Allow Stick admin access","السماح بإدارة Stick"));
                if self.room_view.managed {
                    paragraph(ui,lang,"Anyone with the shared admin code can join without the room password and take over. Use only for supervised sessions.",
                        "أي حد معاه كود الأدمن المشترك يقدر يدخل من غير باسورد الغرفة ويستلم إدارتها بالكامل. فعّلها بس للغرف المخصّصة للإشراف.",ROSE);
                }
            }else{
                if self.extras.staff.is_some() && self.room_view.tab==1 && selected.is_some_and(|r|!r.managed) {
                    paragraph(ui,lang,"Private room. Admin entry is disabled. For supervised rooms the creator must enable Allow Stick admin access when creating the room.",
                        "الروم دي من غير إدارة Stick. الدخول العادي بشروطها. للروم المُدارة، المضيف يفعّل «السماح بإدارة Stick» وقت الإنشاء.",C::GOLD);
                }
                if self.room_view.tab==1 && selected.is_some_and(|r|r.managed) {
                    paragraph(ui,lang,"Managed room · a code holder can join and take over, even if locked.",
                        "غرفة مُدارة • حامل كود الأدمن يقدر يدخل ويستلمها حتى لو مقفولة.",SKY);
                }
                paragraph(ui,lang,"Auto P2P · this room only · up to 150 ms and 256 KiB/s. You can become backup host.","مشاركة تلقائية للغرفة بس • لحد ١٥٠ مللي ثانية و٢٥٦ كيلوبايت/ث. ممكن تستلم الاستضافة لو المضيف فصل.",muted);
                ui.checkbox(&mut self.room_view.host_only,label("Host only · save data","توفير البيانات • المضيف بس"))
                    .on_hover_text(label("Skip sharing and sudden-loss recovery. A departing host can still pass you the room.","يوقف المشاركة والتعافي من الانقطاع المفاجئ. ممكن تستلم لو المضيف خرج عادي."));
            }
        }else{
            paragraph(ui,lang,"Direct TCP is unencrypted. Use a trusted network.","الاتصال المباشر غير مشفّر. استخدم شبكة موثوقة.",muted);
        }
        if self.user_profile.avatar_path.is_some(){
            ui.checkbox(&mut self.room_view.hide_avatar,label("Hide my artist photo in this room","إخفاء صورة الفنان داخل الغرفة"));
        }
        let managed=online && !creating && self.extras.staff.is_some() && match self.room_view.tab {
            0=>online_invite::parse_invite(&self.online_invite_input).is_ok(),
            1=>selected.is_some_and(|r|r.managed),
            _=>false,
        };
        let allow_request=!creating && !managed && self.extras.staff.is_some() && match self.room_view.tab {
            0=>online_invite::parse_invite(&self.online_invite_input).is_ok(),
            1=>selected.is_some_and(|r|r.locked || r.members>=r.limit),
            _=>false,
        };
        if managed && self.room_view.tab==0 {
            paragraph(ui,lang,"Admin entry requires a managed room. The invite alone cannot tell you the room policy.",
                "دخول الأدمن متاح في الروم المُدارة بس. رابط الدعوة لوحده ما بيحددش نوع الروم.",C::GOLD);
        }
        if managed && ui.add_sized([ui.available_width(),35.],egui::Button::new(RichText::new(label("Join as admin","دخول كأدمن")).color(C::GOLD))).clicked() {
            if let Err(e)=self.room_action(false,false,true){self.online_message=e;}
            return;
        }
        if allow_request && ui.button(egui::RichText::new(label("Visit as guest • host approval","ضيف فقط • بموافقة المضيف")).color(C::from_rgb(255,204,95))).clicked(){
            if let Err(e)=self.room_action(false,true,false){self.online_message=e;}
            return;
        }
        let action=if !creating {label("Join room","دخول الغرفة")}
            else if !self.online_internet {label("Create a LAN room","إنشاء غرفة محلية")}
            else if self.room_view.invite_only {label("Create invite-only room","إنشاء غرفة بالدعوة فقط")}
            else {label("Create and list publicly","إنشاء وإظهار الغرفة للجميع")};
        if ui.add_sized([ui.available_width(),42.],egui::Button::new(RichText::new(action).size(17.).strong().color(C::WHITE))
            .fill(C::from_rgb(26,119,107)).rounding(9.)).clicked(){
            if let Err(e)=self.room_action(creating,false,false){self.online_message=e;}
        }
        if !self.online_message.is_empty(){
            let msg=match self.online_message.as_str() {
                "No authorized admin seat"=>label("Stick management is off or another admin is active.","إدارة Stick مقفولة أو في أدمن تاني جوه الروم."),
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
const ROOM_STEPS:[Step;8]=[
    (Icon::Online,"Find a room","العثور على غرفة","Choose Internet and Show in available rooms. Check the listing status above the canvas. To join, search by name or eight-digit ID, or paste a full invite. After a transfer the new host can list the room again.",
    "اختار إنترنت وظهور الغرفة للجميع. راقب حالة النشر فوق اللوحة. ابحث بالاسم أو رقم الغرفة أو الصق الدعوة كاملة. لو الاستضافة اتنقلت، المضيف الجديد يقدر يظهر الغرفة من فوق اللوحة."),
    (Icon::Online,"01   Host","١   إنشاء غرفة","Update both devices. Choose drawing or animation and enter a name. An optional password needs at least four characters.",
    "حدّث البرنامج على الجهازين. اختار إنشاء غرفة وحدّد رسم أو أنيميشن. اكتب اسم الغرفة. كلمة السر اختيارية، ٤ حروف أو أرقام على الأقل."),
    (Icon::Open,"02   Invite","٢   إرسال الدعوة","Copy the invitation above the canvas. Send the password separately to trusted people. External files stay local. Compressed messages are limited to 8 MiB.",
    "انسخ الدعوة من فوق اللوحة وابعت كلمة السر لوحدها لناس بتثق فيهم. ملفات الميديا والفرش الخارجية مش بتتنقل. الحد للرسالة بعد الضغط ٨ ميبيبايت."),
    (Icon::Arrow,"03   Join","٣   دخول الغرفة","Save your work. Choose Join room, paste the entire link and enter a password if required. Internet connections use Iroh and n0 relays. Peers may see your IP.",
    "احفظ شغلك. اختار انضمام لغرفة والصق الرابط كامل واكتب كلمة السر لو الغرفة مقفولة. اتصال الإنترنت بيستخدم خوادم ربط خارجية، والمشاركين ممكن يشوفوا عنوان جهازك."),
    (Icon::Settings,"04   Permissions","٤   صلاحيات الأعضاء","Open People to mute, disable chat, restrict drawing or remove members. Delegate hosting lets one trusted member take over and return you to a regular seat.",
    "افتح الأعضاء للكتم أو منع الشات والرسم أو الطرد. «تفويض الاستلام» يسمح لعضو موثوق يستلم الروم وترجع عضو عادي."),
    (Icon::RoomJoin,"Managed rooms","الغرف المُدارة","Only enable Stick admin access for supervised rooms. Anyone with the shared code can enter without a password. Activate from the star. Open Admin beside People to take control without another approval. Select a member to send a system message or change their room level. Only they can save it to their artist profile.",
    "فعّل إدارة Stick للغرف المخصّصة للإشراف بس. أي حد معاه الكود يقدر يدخل من غير باسورد. فعّل الكود من النجمة، ومن «الأدمن» جنب «الأعضاء» استلم الروم من غير طلب موافقة. اختار عضو عشان تبعت له رسالة نظام أو تغيّر مستواه في الروم. حفظ المستوى في ملفه باختياره."),
    (Icon::Loop,"05   Leave","٥   نقل الاستضافة","The first eligible member takes over. Automatic recovery after a sudden loss needs all peers connected and sharing, and a backup at 150 ms or less. Copy a new invite after a transfer.",
    "أول عضو مؤهّل بيستلم الاستضافة. لو المضيف فصل فجأة، لازم كل الأجهزة تكون مشاركة ومتصلة ببعض وبنج البديل ١٥٠ مللي ثانية أو أقل. انسخ دعوة جديدة بعد النقل."),
    (Icon::Help,"Local network","الشبكة المحلية","Use room search, the 8-digit code or a direct address on a trusted network. LAN uses TCP 47554 and UDP 47553. Keep the firewall enabled. Tailscale is optional.",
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
    fn pasted_invitation_is_local_and_requires_a_separate_join_action(){
        let mut view=RoomView{tab:1,selected:"prior".into(),query:"stick://join?bad".into(),..Default::default()};
        assert!(view.take_invite().is_none());
        let url=online_invite::make_invite("127.0.0.1:47554","12345678",true).unwrap();
        view.query=url.clone();
        assert_eq!(view.take_invite(),Some(url));
        assert!(view.selected.is_empty() && view.query.is_empty() && view.tab==0);
    }
    #[test]
    fn stale_results_are_temporary_and_successful_empty_scans_clear_them(){
        let mut view=RoomView::default();
        let now=std::time::Instant::now();
        let scan=||crate::room_directory::test_search(vec![
            collab::RoomListing{managed:false,title:"Room".into(),room_code:"12345678".into(),address:"test".into(),
                port:0,protocol:collab::PROTOCOL,mode:OnlineMode::Drawing,members:2,limit:2,locked:true,cover:String::new()}],1,now);
        view.accept_search(Some(scan()));
        assert!(view.partial);
        view.accept_search(Some(crate::room_directory::test_search(vec![],1,now)));
        assert!(view.partial && view.public.len()==1);
        view.accept_search(None);
        view.expire_cache(now);
        assert!(view.directory_failed && view.public.len()==1);
        view.expire_cache(now+std::time::Duration::from_secs(41));
        assert_eq!(view.public.len(),1, "allow a renewal and its relay acknowledgement");
        view.expire_cache(now+std::time::Duration::from_secs(65));
        assert!(view.public.is_empty());
        view.accept_search(Some(scan()));
        view.accept_search(Some(crate::room_directory::test_search(vec![],2,now)));
        assert!(view.public.is_empty() && !view.partial && !view.directory_failed);
    }
    #[test]
    fn replacing_a_live_avatar_does_not_leave_a_dangling_texture_or_modify_the_project(){
        use base64::Engine;
        let ctx=egui::Context::default();
        let mut app=StickApp::new(&ctx);
        let doc=app.project.clone();
        let mut live=std::collections::HashSet::new();
        for index in 0..60{
            let photo=if index%3==2 {String::new()}else{
                base64::engine::general_purpose::STANDARD.encode([index;collab::AVATAR_SIZE*collab::AVATAR_SIZE*4])
            };
            let p=Participant{id:7,name:"فنان".into(),level:1,color:[50,90,180],can_draw:true,can_reorder:true,avatar:photo};
            let frame=ctx.run(Default::default(),|ctx|{
                app.room_roster(ctx,vec![p.clone()]);
                egui::CentralPanel::default().show(ctx,|ui|avatar(ui,&p,&app.room_view.avatars));
            });
            for (id,_) in frame.textures_delta.set{live.insert(id);}
            for primitive in ctx.tessellate(frame.shapes,frame.pixels_per_point){
                if let egui::epaint::Primitive::Mesh(mesh)=primitive.primitive{
                    assert!(live.contains(&mesh.texture_id));
                }
            }
            for id in frame.textures_delta.free{live.remove(&id);}
            assert!(live.len()<=2);
            assert_eq!(app.room_view.avatars.len(),usize::from(index%3!=2));
        }
        assert_eq!(app.project,doc);
        assert!(!app.allow_close);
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
                    app.room_view.last_scan=Some(std::time::Instant::now());
                    let out=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(410.,735.))),..Default::default()},|ctx|app.render_online_lobby(ctx));
                    assert!(!out.shapes.is_empty());
                    assert!(app.online_session.is_none());
                }
            }
        }
    }
}
