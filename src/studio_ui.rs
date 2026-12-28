//! Resolution-independent controls shared by the launcher and editor.
use egui::{vec2, Align2, Color32 as C, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui};

pub const SKY:C=C::from_rgb(255,198,107);
pub const MINT:C=C::from_rgb(91,223,183);
pub const LILAC:C=C::from_rgb(242,165,134);
pub const ROSE:C=C::from_rgb(255,139,151);
pub const LIGHT:C=C::from_rgb(255,242,216);
const MUTED:C=C::from_rgb(213,189,167);

pub fn chrome(style:&mut egui::Style) {
    let v=&mut style.visuals;
    v.window_rounding=12.0.into();
    v.menu_rounding=9.0.into();
    v.window_stroke=Stroke::new(1.0_f32,C::from_rgb(103,81,63));
    v.extreme_bg_color=C::from_rgb(24,20,22);
    v.faint_bg_color=C::from_white_alpha(8);
    v.widgets.noninteractive.fg_stroke.color=C::from_rgb(199,210,229);
    v.widgets.noninteractive.bg_stroke=Stroke::new(1.0_f32,C::from_white_alpha(29));
    let accent=v.selection.bg_fill;
    for (state,fill,edge) in [
        (&mut v.widgets.inactive,C::from_rgb(61,51,48),C::from_white_alpha(16)),
        (&mut v.widgets.hovered,C::from_rgb(93,67,47),SKY.gamma_multiply(0.65)),
        (&mut v.widgets.active,C::from_rgb(124,78,41),SKY),
        (&mut v.widgets.open,C::from_rgb(93,66,43),accent)
    ] {
        state.rounding=6.0.into();
        state.bg_fill=fill;
        state.weak_bg_fill=fill;
        state.bg_stroke=Stroke::new(1.0_f32,edge);
        state.fg_stroke.color=LIGHT;
        state.expansion=0.0;
    }
    v.selection.stroke=Stroke::new(1.4_f32,LIGHT);
    style.interaction.tooltip_delay=0.45;
}

#[derive(Clone,Copy,PartialEq)]
pub enum Icon {
    RoomCreate, RoomJoin, RoomList, Draw, Animate, Online, Open, Update, Help, Heart, Chat, Arrow, Settings,
    First, Back, Play, Pause, Next, Last, PreviousKey, NextKey, Delete, Extend,
    Key, Blank, Loop, Undo, Redo, Erase, Nib,
    YouTube, Instagram, ExtraFrames, Home, Mic, Speaker, Headphones, Mixer, Muted, AddLayer, Duplicate, Up, Down, Onion, Save, Export, Fit, Motion, Reference, Palette, Dropper,
}

pub fn icon(painter:&Painter,center:Pos2,size:f32,kind:Icon,ink:C) {
    use Icon::*;
    let s=size/24.0;
    let p=|x:f32,y:f32| center+vec2(x*s,y*s);
    let line=Stroke::new((1.85*s).max(1.2),ink);
    let path=|v:&[(f32,f32)]|{
        painter.add(Shape::line(v.iter().map(|&(x,y)|p(x,y)).collect(),line));
    };
    let triangle=|x:f32,d:f32|{
        painter.add(Shape::convex_polygon(vec![p(x-4.*d,-6.5),p(x+5.5*d,0.),p(x-4.*d,6.5)],ink,Stroke::NONE));
    };
    let diamond=|x:f32,r:f32,filled:bool|{
        painter.add(Shape::convex_polygon(vec![p(x,-r),p(x+r,0.),p(x,r),p(x-r,0.)],
            if filled {ink} else {C::TRANSPARENT},line));
    };
    match kind {
        RoomCreate=>{
            painter.rect_stroke(Rect::from_min_max(p(-10.,-9.),p(6.,7.)),3.*s,line);
            painter.circle_filled(p(6.,6.),7.3*s,C::from_rgb(32,45,45));
            painter.circle_stroke(p(6.,6.),6.*s,line);
            path(&[(3.,6.),(9.,6.)]);path(&[(6.,3.),(6.,9.)]);
        }
        RoomJoin=>{
            path(&[(-2.,-5.),(-2.,-10.),(9.,-10.),(9.,10.),(-2.,10.),(-2.,5.)]);
            path(&[(-11.,0.),(4.,0.)]);path(&[(-1.,-5.),(4.,0.),(-1.,5.)]);
        }
        RoomList=>{
            for y in [-7.,0.,7.]{
                painter.rect_filled(Rect::from_center_size(p(-8.,y),vec2(4.*s,4.*s)),1.*s,ink);
                path(&[(-2.,y),(10.,y)]);
            }
        }
        YouTube=>{
            painter.rect_filled(Rect::from_min_max(p(-12.,-8.5),p(12.,8.5)),4.8*s,ink);
            painter.add(Shape::convex_polygon(vec![p(-2.7,-4.2),p(4.8,0.),p(-2.7,4.2)],C::WHITE,Stroke::NONE));
        }
        Instagram=>{
            painter.rect_stroke(Rect::from_min_max(p(-10.,-10.),p(10.,10.)),5.8*s,line);
            painter.circle_stroke(center,4.7*s,line);
            painter.circle_filled(p(5.8,-5.8),1.35*s,ink);
        }
        ExtraFrames=>{
            path(&[(-6.,-8.),(-6.,-10.),(10.,-10.),(10.,3.),(8.,3.)]);
            painter.rect_stroke(Rect::from_min_max(p(-11.,-5.),p(5.,9.)),2.*s,line);
            path(&[(-6.5,2.),(0.5,2.)]);
            path(&[(-3.,-1.5),(-3.,5.5)]);
        }
        Home=>{
            painter.add(Shape::convex_polygon(vec![p(-8.,-1.),p(0.,-8.),p(8.,-1.),p(8.,8.),p(-8.,8.)],ink.gamma_multiply(0.17),Stroke::NONE));
            path(&[(-11.,0.),(-1.,-9.),(1.,-9.),(11.,0.)]);
            path(&[(-8.,-2.),(-8.,8.),(-7.,9.),(-2.6,9.),(-2.6,2.),(2.6,2.),(2.6,9.),(7.,9.),(8.,8.),(8.,-2.)]);
            painter.circle_filled(p(0.,-3.),1.65*s,ink);
        }
        Mic=>{
            painter.rect_stroke(Rect::from_min_max(p(-3.6,-10.),p(3.6,2.)),3.5*s,line);
            path(&[(-7.,-2.),(-7.,1.),(-5.,4.),(-2.,5.5),(2.,5.5),(5.,4.),(7.,1.),(7.,-2.)]);
            path(&[(0.,6.),(0.,10.)]);path(&[(-4.,10.),(4.,10.)]);
        }
        Headphones=>{
            path(&[(-9.,4.),(-9.,-2.),(-7.,-6.),(-4.,-8.),(0.,-9.),(4.,-8.),(7.,-6.),(9.,-2.),(9.,4.)]);
            for x in [-7.,7.]{painter.rect_filled(Rect::from_center_size(p(x,5.),vec2(5.,9.)*s),2.*s,ink);}
        }
        Speaker|Muted=>{
            path(&[(-10.,-3.),(-6.,-3.),(-1.,-8.),(-1.,8.),(-6.,3.),(-10.,3.),(-10.,-3.)]);
            if kind==Muted{path(&[(3.,-3.),(9.,3.)]);path(&[(3.,3.),(9.,-3.)]);}
            else{path(&[(3.,-4.),(5.,-2.),(5.,2.),(3.,4.)]);path(&[(6.,-7.),(9.,-4.),(10.,0.),(9.,4.),(6.,7.)]);}
        }
        Mixer=>for (x,y) in [(-7.,-4.),(0.,4.),(7.,-1.)]{
            path(&[(x,-9.),(x,y-2.)]);path(&[(x,y+2.),(x,9.)]);painter.circle_filled(p(x,y),2.6*s,ink);
        },
        AddLayer|Duplicate=>{
            painter.rect_stroke(Rect::from_min_max(p(-5.,-9.),p(9.,5.)),2.*s,line);
            path(&[(-9.,-5.),(-9.,9.),(5.,9.)]);
            if kind==AddLayer{path(&[(2.,-6.),(2.,2.)]);path(&[(-2.,-2.),(6.,-2.)]);}
        }
        Up|Down=>{let d=if kind==Down{-1.}else{1.};path(&[(-7.,-2.*d),(0.,-9.*d),(7.,-2.*d)]);path(&[(0.,-9.*d),(0.,9.*d)]);}
        Onion=>for (x,a) in [(-4.,0.5),(4.,1.)]{painter.circle_stroke(p(x,0.),6.3*s,Stroke::new(2.*s,ink.gamma_multiply(a)));},
        Save=>{path(&[(-9.,-9.),(5.,-9.),(9.,-5.),(9.,9.),(-9.,9.),(-9.,-9.)]);path(&[(-5.,-8.),(-5.,-2.),(4.,-2.),(4.,-8.)]);path(&[(-5.,9.),(-5.,3.),(5.,3.),(5.,9.)]);}
        Export=>{path(&[(-9.,3.),(-9.,9.),(9.,9.),(9.,3.)]);path(&[(0.,4.),(0.,-10.)]);path(&[(-6.,-4.),(0.,-10.),(6.,-4.)]);}
        Fit=>for dx in [-1.,1.]{for dy in [-1.,1.]{path(&[(4.*dx,8.*dy),(10.*dx,8.*dy),(10.*dx,2.*dy)]);}},
        Dropper=>{
            path(&[(-8.,4.),(1.,-5.),(5.,-1.),(-4.,8.),(-8.,8.),(-8.,4.)]);
            path(&[(-1.,-7.),(7.,1.)]);
            path(&[(2.,-5.),(6.,-9.),(9.,-9.),(9.,-6.),(5.,-2.)]);
            painter.circle_filled(p(-9.,10.),1.4*s,ink);
        }
        Motion=>{path(&[(-8.,6.),(-6.,0.),(-2.,-3.),(3.,0.),(8.,-6.)]);for (x,y) in [(-8.,6.),(8.,-6.)]{painter.circle_filled(p(x,y),3.*s,ink);}}
        Reference=>{
            painter.rect_stroke(Rect::from_min_max(p(-10.,-8.),p(10.,8.)),2.4*s,line);
            painter.circle_filled(p(4.5,-3.3),1.95*s,ink);
            path(&[(-9.5,4.5),(-3.,-2.5),(2.,3.),(5.,0.),(9.5,5.)]);
        }
        Palette=>{for (x,y) in [(-5.,-5.),(5.,-5.),(5.,5.),(-5.,5.)]{painter.circle_stroke(p(x,y),3.5*s,line);}}
        Draw=>{
            path(&[(-8.,3.),(4.,-9.),(6.,-9.),(9.,-6.),(9.,-4.),(-3.,8.),(-10.,10.),(-8.,3.),(-3.,8.)]);
            path(&[(2.,-7.),(7.,-2.)]);
            path(&[(1.,9.),(10.,9.)]);
        }
        Nib=>{
            path(&[(-9.,9.),(-6.,-3.),(2.,-7.),(7.,-2.),(3.,6.),(-9.,9.),(-2.,2.)]);
            painter.circle_stroke(p(-1.,1.),2.*s,line);
            path(&[(2.,-10.),(10.,-2.)]);
        }
        Erase=>{
            path(&[(-10.,3.),(2.,-9.),(10.,-1.),(0.,9.),(-4.,9.),(-10.,3.)]);
            path(&[(-5.,-2.),(3.,6.)]);
            path(&[(-3.,9.),(10.,9.)]);
        }
        Animate=>{
            painter.rect_stroke(Rect::from_min_max(p(-10.,-8.),p(10.,8.)),3.*s,line);
            painter.add(Shape::convex_polygon(vec![p(-2.5,-4.),p(4.,0.),p(-2.5,4.)],ink,Stroke::NONE));
        }
        Online=>{
            painter.circle_stroke(center,9.5*s,line);
            path(&[(-9.,0.),(9.,0.)]);
            for d in [-1.,1.] {path(&[(0.,-9.),(3.*d,-5.),(4.*d,0.),(3.*d,5.),(0.,9.)]);}
        }
        Open=>path(&[(-10.,7.),(-10.,-8.),(-3.,-8.),(0.,-5.),(9.,-5.),(9.,-2.),(-7.,-2.),(-10.,7.),(8.,7.),(11.,-2.),(8.,-2.)]),
        Update=>{
            path(&[(0.,-10.),(0.,4.)]); path(&[(-5.,-1.),(0.,4.),(5.,-1.)]);
            path(&[(-9.,3.),(-9.,9.),(9.,9.),(9.,3.)]);
        }
        Help=>{
            painter.circle_stroke(center,9.5*s,line);
            path(&[(-3.,-3.),(-2.,-5.),(2.,-5.),(3.,-2.),(0.,1.),(0.,2.)]);
            painter.circle_filled(p(0.,5.5),1.2*s,ink);
        }
        Heart=>path(&[(0.,9.),(-9.,0.),(-10.,-4.),(-7.,-8.),(-3.,-8.),(0.,-5.),(3.,-8.),(7.,-8.),(10.,-4.),(9.,0.),(0.,9.)]),
        Chat=>{
            path(&[(-9.,-8.),(9.,-8.),(9.,5.),(-2.,5.),(-8.,10.),(-8.,5.),(-9.,5.),(-9.,-8.)]);
            for x in [-4.,0.,4.] {painter.circle_filled(p(x,-1.),1.2*s,ink);}
        }
        Arrow=>{path(&[(-6.,6.),(6.,-6.)]);path(&[(-4.,-6.),(6.,-6.),(6.,4.)]);}
        Settings=>{
            for (y,x) in [(-6.,-3.),(0.,4.),(6.,-2.)] {
                path(&[(-10.,y),(x-2.,y)]);path(&[(x+2.,y),(10.,y)]);
                painter.circle_stroke(p(x,y),2.*s,line);
            }
        }
        Play=>triangle(0.,1.),
        Pause=>for x in [-4.,4.] {painter.rect_filled(Rect::from_min_max(p(x-1.8,-7.),p(x+1.8,7.)),1.,ink);},
        First|Last|Back|Next=>{
            let d=if matches!(kind,First|Back){-1.}else{1.};
            if matches!(kind,First|Last) {path(&[(7.*d,-7.),(7.*d,7.)]);triangle(-2.*d,d);}
            else {path(&[(-3.*d,-6.),(3.*d,0.),(-3.*d,6.)]);}
        }
        PreviousKey|NextKey=>{
            let d=if kind==PreviousKey {-1.}else{1.};
            diamond(-3.*d,5.5,true);
            path(&[(5.*d,-5.),(10.*d,0.),(5.*d,5.)]);
        }
        Delete=>{
            path(&[(-9.,-6.),(9.,-6.)]);path(&[(-3.,-6.),(-3.,-9.),(3.,-9.),(3.,-6.)]);
            path(&[(-7.,-5.),(-6.,9.),(6.,9.),(7.,-5.)]);
            for x in [-2.,2.] {path(&[(x,-2.),(x,5.)]);}
        }
        Extend=>{
            path(&[(-9.,0.),(9.,0.)]);
            for d in [-1.,1.] {path(&[(4.*d,-5.),(9.*d,0.),(4.*d,5.)]);}
        }
        Key|Blank=>diamond(0.,7.5,kind==Key),
        Loop=>for d in [-1.,1.] {
            path(&[(-9.*d,2.*d),(-9.*d,-4.*d),(-7.*d,-6.*d),(6.*d,-6.*d)]);
            path(&[(3.*d,-10.*d),(7.*d,-6.*d),(3.*d,-2.*d)]);
        }
        Undo|Redo=>{
            let d=if kind==Undo {1.}else{-1.};
            path(&[(-9.*d,-3.),(3.*d,-3.),(7.*d,-1.),(9.*d,3.),(8.*d,7.)]);
            path(&[(-3.*d,-9.),(-9.*d,-3.),(-3.*d,3.)]);
        }
    }
}

pub fn action(ui:&mut Ui,kind:Icon,description:String,tint:C,enabled:bool,active:bool)->Response{
    let response=control(ui,kind,"",tint,enabled,active);
    response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,description.clone()));
    response.on_hover_text(description)
}

pub fn control(ui:&mut Ui,kind:Icon,label:&str,tint:C,enabled:bool,active:bool)->Response {
    let text=ui.painter().layout_no_wrap(label.to_owned(),FontId::proportional(12.5),LIGHT);
    let w=if label.is_empty(){29.0}else{text.size().x+39.0};
    let (r,res)=ui.allocate_exact_size(vec2(w,28.0),if enabled{Sense::click()}else{Sense::hover()});
    let painter=ui.painter();
    let hot=enabled && res.hovered();
    let anim=ui.ctx().animate_bool_with_time(res.id.with("hover"),hot,0.105);
    let fill=if active {tint.gamma_multiply(0.24+0.09*anim)} else {C::from_rgb(48+(29.*anim) as u8,40+(21.*anim) as u8,39+(10.*anim) as u8)};
    painter.rect_filled(r,6.,fill);
    if hot || active {painter.rect_stroke(r.shrink(0.5),6.,Stroke::new(1_f32,tint.gamma_multiply(0.8)));}
    let x=if label.is_empty(){r.center()}else{r.left_center()+vec2(15.,0.)};
    icon(painter,x,18.+anim*1.8,kind,if enabled{tint}else{C::from_gray(105)});
    if !label.is_empty(){
        painter.galley(r.left_center()+vec2(29.,-text.size().y/2.),text,LIGHT);
    }
    res.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,label));
    if enabled {res.on_hover_cursor(egui::CursorIcon::PointingHand)} else {res}
}

/// Reserve an exact-width label slot. Widgets may exceed a suggested size in
/// allocate_ui, which used to push the cel row out from under the ruler.
pub fn track_label(ui:&mut Ui,size:egui::Vec2,contents:impl FnOnce(&mut Ui)){
    let (rect,_)=ui.allocate_exact_size(size,Sense::hover());
    let mut child=ui.new_child(egui::UiBuilder::new().max_rect(rect)
        .layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.style_mut().wrap_mode=Some(egui::TextWrapMode::Truncate);
    child.spacing_mut().item_spacing.x=4.0;
    child.spacing_mut().button_padding.x=4.0;
    contents(&mut child);
}

/// Horizontal on desktop, stacked with the same actions on smaller windows.
pub fn mode_card(ui:&mut Ui,width:f32,compact:bool,kind:Icon,
                 title:&str,subtitle:&str,accent:C,rtl:bool)->Response {
    let (r,res)=ui.allocate_exact_size(vec2(width,if compact{78.}else{171.}),Sense::click());
    let p=ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    let hover=res.hovered();
    let glow=ui.ctx().animate_bool_with_time(res.id.with("card"),hover,0.16);
    p.rect_filled(r,15.,C::from_rgb(41,33,34));
    p.rect_filled(r,15.,accent.gamma_multiply(0.05+0.08*glow));
    p.rect_stroke(r.shrink(0.7),15.,Stroke::new(1.1_f32,if hover{accent}else{accent.gamma_multiply(0.32)}));
    let dir=if rtl{-1.0}else{1.0};
    let side=if rtl{r.right()}else{r.left()};
    let center=egui::pos2(side+dir*39.,r.top()+39.);
    p.rect_filled(Rect::from_center_size(center,vec2(42.,42.)),12.,accent.gamma_multiply(0.14));
    icon(&p,center,25.+2.*glow,kind,accent);
    let arrow=egui::pos2(side+dir*(width-23.),r.top()+if compact{38.}else{25.});
    icon(&p,arrow,18.,Icon::Arrow,if hover{accent}else{MUTED});
    if !compact {
        // Sparse, related motifs — ink sweep, onion-skin frames, connected peers.
        let origin=egui::pos2(side+dir*(width-81.),r.top()+59.);
        let faint=accent.gamma_multiply(0.32);
        match kind {
            Icon::Draw=>for i in 0..48 {
                let sample=|n:i32|{let t=n as f32/48.;origin+vec2(dir*(t-0.5)*106.,(t*std::f32::consts::TAU).sin()*11.-t*9.)};
                p.line_segment([sample(i),sample(i+1)],Stroke::new(1.+4.*(i as f32*std::f32::consts::PI/48.).sin(),faint));
            },
            Icon::Animate=>for i in 0..3 {
                let c=origin+vec2(dir*(i as f32-1.)*18.,-5.*i as f32);
                p.rect_stroke(Rect::from_center_size(c,vec2(45.,32.)),6.,Stroke::new(1.7_f32,faint));
            },
            _=>{
                let pts=[origin+vec2(-39.,8.),origin+vec2(-12.,-14.),origin+vec2(13.,6.),origin+vec2(36.,-11.)];
                p.add(Shape::line(pts.to_vec(),Stroke::new(1.5_f32,faint)));
                for pt in pts {p.circle_filled(pt,4.,accent.gamma_multiply(0.6));}
            }
        }
    }
    let anchor=if rtl{Align2::RIGHT_CENTER}else{Align2::LEFT_CENTER};
    let x=side+dir*if compact {75.} else {20.};
    let y=r.top()+if compact {26.}else{105.};
    p.text(egui::pos2(x,y),anchor,title,FontId::proportional(22.),LIGHT);
    p.text(egui::pos2(x,y+28.),anchor,subtitle,FontId::proportional(13.),MUTED);
    res.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,title));
    res.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ruler_cels_and_media_share_an_origin_with_long_labels_at_fractional_zoom() {
        let ctx=egui::Context::default();
        for zoom in [0.60f32,0.61,1.,1.23,1.80] {
            let _=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(1366.,650.))),..Default::default()},|ctx|{
                egui::CentralPanel::default().show(ctx,|ui|{
                    let gutter=(218.*zoom).round().max(144.);
                    let w=(64.*zoom).round();
                    let mut centers=Vec::new();
                    for row in 0..5 {
                        ui.horizontal(|ui|{
                            let h=if row==0 {26.}else{50.};
                            track_label(ui,vec2(gutter,h),|ui|{
                                if row==1 {
                                    ui.horizontal(|ui|{
                                        ui.allocate_space(vec2(25.,26.));
                                        ui.allocate_space(vec2(25.,26.));
                                        let _=ui.selectable_label(true,"Layer 1 — very long name that cannot fit in this label slot");
                                    });
                                }else if row==0 {ui.strong("الطبقات / الفريمات");}
                                else {ui.label("Extremely long video, audio or image filename.mov");}
                            });
                            ui.spacing_mut().item_spacing.x=0.;
                            if row<2 {
                                ui.allocate_space(vec2(w*17.,h));
                                let (rect,_)=ui.allocate_exact_size(vec2(w,h),Sense::click_and_drag());
                                centers.push(rect.center().x);
                            } else {
                                let (rect,_)=ui.allocate_exact_size(vec2(30.*w,h),Sense::click_and_drag());
                                centers.push(rect.left()+17.5*w);
                            }
                        });
                    }
                    assert!(centers.iter().all(|&x|(x-centers[0]).abs()<0.01),"{zoom} {centers:?}");
                });
            });
        }
    }

    #[test]
    fn home_cards_stay_inside_desktop_and_compact_windows() {
        let ctx=egui::Context::default();
        for w in [360.,1366.] {
            let result=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(w,720.))),..Default::default()},|ctx|{
                egui::CentralPanel::default().show(ctx,|ui|{
                    let width=ui.available_width().min(900.);
                    let compact=w<670.;
                    let card_width=if compact {width}else{(width-20.)/3.};
                    ui.spacing_mut().item_spacing.x=10.;
                    let cards=|ui:&mut Ui|{
                        for kind in [Icon::Draw,Icon::Animate,Icon::Online] {
                            let row=mode_card(ui,card_width,compact,kind,"Animation","Frames and audio",SKY,compact);
                            assert!(row.rect.right()<=w && row.rect.left()>=0.);
                        }
                    };
                    if compact {ui.vertical(cards);} else {ui.horizontal(cards);}
                });
            });
            assert!(result.shapes.len()>20);
        }
    }
}
