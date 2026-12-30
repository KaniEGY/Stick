use crate::{egui, fix_ar, launcher_app_icon_texture, tr, AppLang, OnlinePage, SfxType, StickApp, WorkspaceMode};
use crate::studio_ui::{control, mode_card, Icon, LILAC, MINT, ROSE, SKY};
use egui::{vec2, Color32 as C, RichText};
use std::path::Path;

impl StickApp {
    pub(crate) fn home(&mut self,ctx:&egui::Context) {
        let lang=self.config.lang;
        let rtl=lang==AppLang::Arabic;
        if self.discard_pending && self.has_unsaved_changes {
            egui::Window::new(tr(lang,"Discard changes?","حذف التعديلات؟")).resizable(true).collapsible(true)
                .movable(true).show(ctx,|ui|{
                ui.label(tr(lang,"Only unsaved changes will be discarded. Saved files stay on disk.","هتحذف التعديلات غير المحفوظة بس. الملف المحفوظ هيفضل زي ما هو."));
                ui.horizontal(|ui|{
                    if ui.button(tr(lang,"Cancel","إلغاء")).clicked() || ui.input(|i|i.key_pressed(egui::Key::Escape)){self.discard_pending=false;}
                    if ui.add(egui::Button::new(tr(lang,"Discard changes","حذف التعديلات")).fill(C::from_rgb(164,40,43))).clicked(){
                        self.replace_document(crate::AniProject::default());
                        self.has_unsaved_changes=false;
                        self.discard_pending=false;
                    }
                });
            });
        }
        egui::CentralPanel::default().frame(egui::Frame::none().fill(if self.config.vip(){C::from_rgb(32,25,14)}else{C::from_rgb(27,23,25)}))
            .show(ctx,|ui|{
            if self.extras.vip_open || (self.discard_pending && self.has_unsaved_changes) { ui.disable(); }
            egui::ScrollArea::vertical().id_salt("stick_home").auto_shrink([false,false]).show(ui,|ui|{
                let width=(ui.available_width()-36.).clamp(220.,900.);
                let compact=width<670.;
                let top=((ui.available_height()-520.)*0.29).clamp(20.,110.);
                ui.add_space(top);
                ui.horizontal_top(|ui|{
                    ui.spacing_mut().item_spacing.x=0.;
                    ui.add_space(((ui.available_width()-width)*0.5).max(0.));
                    ui.vertical(|ui|{
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing=vec2(10.,10.);
                        ui.horizontal_wrapped(|ui|{
                            let logo=launcher_app_icon_texture(ctx);
                            ui.image((logo.id(),vec2(46.,46.)));
                            ui.label(RichText::new("Stick").size(32.).strong().color(C::WHITE));
                            if width>450. {ui.monospace(&self.installed_version);}
                            let open=tr(lang,"Open project","فتح مشروع");
                            let reserve=ui.painter().layout_no_wrap(open.clone(),egui::FontId::proportional(12.5),SKY).size().x+41.;
                            ui.add_space((ui.available_width()-reserve-ui.spacing().item_spacing.x).max(0.));
                            if control(ui,Icon::Open,&open,SKY,true,true).clicked() {
                                if let Some(path)=crate::responsiveness::dialog(|| rfd::FileDialog::new().add_filter("Stick",&["stick","ah2d"]).pick_file()){
                                    self.open_project_at_path(path);
                                }
                            }
                        });
                        ui.horizontal_wrapped(|ui|{
                            ui.spacing_mut().item_spacing.x=7.;
                            ui.label(RichText::new(tr(lang,"Created by Hady","من صنع هادي"))
                                .size(13.).color(C::from_rgb(244,211,165)));
                            ui.label(RichText::new("•").color(C::from_rgb(172,138,102)));
                            for (icon,caption,color,url) in [
                                (Icon::YouTube,tr(lang,"Ablikash Animation on YouTube","ابلكاش انميشن على يوتيوب"),C::from_rgb(244,48,57),crate::creator::CHANNEL_URL),
                                (Icon::Instagram,"Instagram · @ablikash".to_string(),C::from_rgb(251,120,178),crate::INSTAGRAM_URL),
                            ]{
                                if crate::studio_ui::action(ui,icon,caption,color,true,false).clicked(){
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                            }
                        });
                        ui.separator();
                        ui.add_space(5.);
                        ui.label(RichText::new(tr(lang,"Start","ابدأ مشروعك"))
                            .size(21.).strong().color(C::from_rgb(228,235,250)));
                        let mut modes=[
                            (Icon::Draw,tr(lang,"Drawing","رسم"),tr(lang,"Brushes, color and layers","فرش وألوان وليرات"),SKY),
                            (Icon::Animate,tr(lang,"Animation","أنيميشن"),tr(lang,"Frames, timing and sound","فريمات وتوقيت وصوت"),LILAC),
                            (Icon::Online,tr(lang,"Online","أونلاين"),tr(lang,"Create or join a room","الغرف والدعوات"),MINT),
                        ];
                        if self.config.vip() {
                            for (item,color) in modes.iter_mut().zip([C::from_rgb(255,201,77),C::from_rgb(255,229,161),C::from_rgb(226,162,74)]){item.3=color;}
                        }
                        if rtl && !compact {modes.reverse();}
                        let draw_cards=|ui:&mut egui::Ui|{
                            let w=if compact {width}else{(width-20.)/3.};
                            for (kind,title,detail,accent) in modes {
                                if mode_card(ui,w,compact,kind,&title,&detail,accent,rtl).clicked(){
                                    self.play_sfx(SfxType::UiClick);
                                    self.workspace_mode=match kind {
                                        Icon::Draw=>WorkspaceMode::DrawingOnly,
                                        Icon::Animate=>WorkspaceMode::AnimationStudio,
                                        _=>{
                                            self.online_enabled=true;
                                            self.online_page=OnlinePage::ChooseMode;
                                            self.online_message.clear();
                                            WorkspaceMode::OnlineLobby
                                        }
                                    };
                                }
                            }
                        };
                        if compact {ui.vertical(draw_cards);}else{ui.horizontal(draw_cards);}
                        ui.add_space(3.);
                        ui.horizontal_wrapped(|ui|{
                            self.update_button(ui,lang);
                            self.vip_star(ui,lang);
                            if control(ui,Icon::Undo,&tr(lang,"Recover project","استرجاع"),MINT,true,false).clicked(){
                                self.show_recovery_dialog=true;
                            }
                            if control(ui,Icon::Help,&tr(lang,"Feature guide","الدليل"),LILAC,true,false).clicked(){
                                self.show_features_guide=true;
                            }
                            if control(ui,Icon::Chat,&tr(lang,"Feedback","ملاحظات"),MINT,true,false).clicked(){
                                self.show_feedback_dialog=true;
                            }
                            if control(ui,Icon::Heart,&tr(lang,"Supporters","الداعمين"),ROSE,true,false).clicked(){
                                self.show_support_dialog=true;
                            }
                            ui.menu_button(if rtl{"AR"}else{"EN"},|ui|{
                                for (language,label) in [(AppLang::Arabic,fix_ar("العربية")),(AppLang::English,"English".into())]{
                                    if ui.selectable_value(&mut self.config.lang,language,label).clicked(){
                                        self.config.save();
                                        ui.close_menu();
                                        ui.ctx().request_repaint();
                                    }
                                }
                            }).response.on_hover_text(tr(lang,"Language","اللغة"));
                        });
                        if self.has_unsaved_changes {
                            ui.horizontal_wrapped(|ui|{
                                ui.colored_label(ROSE,tr(lang,"Unsaved project","عندك شغل لسه ما اتحفظش"));
                                if ui.button(tr(lang,"Resume","كمّل شغلك")).clicked(){self.pick_workspace_for_document();}
                                if ui.button(tr(lang,"Save","حفظ")).clicked(){self.discard_pending=false;self.trigger_save();}
                                ui.scope(|ui|{
                                    let hover=&mut ui.visuals_mut().widgets.hovered;
                                    hover.bg_fill=C::from_rgb(185,45,45);
                                    hover.weak_bg_fill=hover.bg_fill;
                                    hover.fg_stroke.color=C::WHITE;
                                    if ui.button(tr(lang,"Discard","حذف")).clicked(){self.discard_pending=true;}
                                });
                            });
                        }
                        if !self.config.recent_projects.is_empty() {
                            ui.add_space(10.);
                            ui.separator();
                            ui.horizontal_wrapped(|ui|{
                                ui.heading(tr(lang,"Recent projects","مشاريعك الأخيرة"));
                                if ui.small_button(tr(lang,"Clear list","مسح القائمة")).clicked(){
                                    self.config.recent_projects.clear();
                                    self.config.save();
                                }
                            });
                            for recent in self.config.recent_projects.clone().iter().take(8) {
                                let path=Path::new(recent);
                                let filename=path.file_name().and_then(|f|f.to_str()).unwrap_or(recent);
                                let row=egui::Button::new(RichText::new(fix_ar(filename)).size(14.))
                                    .min_size(vec2(width,37.)).truncate().rounding(8.);
                                if ui.add(row).on_hover_text(recent.as_str()).clicked() {
                                    self.open_project_at_path(path.to_owned());
                                }
                            }
                        }
                        ui.add_space(24.);
                    });
                });
            });
        });
    }

    pub(crate) fn project_notice(&mut self,ctx:&egui::Context) {
        if self.show_project_notice {
            egui::Window::new(fix_ar(&self.project_notice_title))
                .collapsible(true).resizable(true).default_width(470.)
                .movable(true).show(ctx,|ui|{
                    egui::ScrollArea::vertical().max_height(285.).show(ui,|ui|{
                        let ink=ui.visuals().text_color();
                        for line in self.project_notice_body.lines() {
                            if line.contains('\\') || line.starts_with('/') {
                                ui.label(egui::RichText::new(line).monospace());
                            }else{
                                crate::room_ui::paragraph(ui,self.config.lang,line,line,ink);
                            }
                        }
                    });
                    ui.add_space(10.);
                    if ui.button(tr(self.config.lang,"OK","حسناً")).clicked() {self.show_project_notice=false;}
                });
        }
    }
}

#[cfg(test)]
#[path = "creator_tests.rs"]
mod creator_tests;
