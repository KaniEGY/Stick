//! Document transitions and unattended saves share these checks in every workspace.
use crate::{egui, persistence, room_ui, studio_ui, tr, AppLang, ExportTaskState, StickApp, WorkspaceMode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

impl StickApp {
    pub(crate) fn export_running(&self)->bool {
        matches!(*self.export_task_state.lock().unwrap_or_else(|e|e.into_inner()),ExportTaskState::Running(_))
    }

    pub(crate) fn export_indicator(&mut self,ctx:&egui::Context,lang:AppLang) {
        use std::sync::atomic::Ordering::Relaxed;
        let state=self.export_task_state.lock().unwrap_or_else(|e|e.into_inner()).clone();
        if matches!(state,ExportTaskState::Idle){return;}
        let mut close=false;
        egui::Window::new("stick_export_status").title_bar(false).resizable(false)
            .anchor(egui::Align2::RIGHT_BOTTOM,[-14.,-16.]).default_width(265.).show(ctx,|ui|{
            match state {
                ExportTaskState::Running(total)=>{
                    let done=self.export_progress.frames.load(Relaxed).min(total);
                    let value=(done as f32/total.max(1) as f32).min(0.99);
                    ui.horizontal(|ui|{
                        let text=if self.export_progress.cancel.load(Relaxed){tr(lang,"Cancelling…","جاري الإلغاء")}
                            else{format!("{}   {:.0}%",tr(lang,"Export","تصدير"),value*100.)};
                        ui.add(egui::ProgressBar::new(value).text(text).desired_width(196.).fill(egui::Color32::from_rgb(147,85,36)))
                            .on_hover_text(format!("{done} / {total}"));
                        if ui.button(tr(lang,"Cancel","إلغاء")).clicked(){self.export_progress.cancel.store(true,Relaxed);}
                    });
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                ExportTaskState::Done(msg,path)=>{
                    ui.colored_label(studio_ui::MINT,crate::fix_ar(&msg));
                    ui.horizontal(|ui|{
                        if ui.button(tr(lang,"Open folder","فتح المجلد")).clicked(){
                            if let Err(e)=crate::open_export_folder(&path){self.status_message=e;}
                        }
                        close=ui.button(tr(lang,"Done","تم")).clicked();
                    });
                }
                ExportTaskState::Cancelled=>{
                    ui.label(tr(lang,"Export cancelled. Original file unchanged.","تم إلغاء التصدير. الملف الأصلي زي ما هو."));
                    close=ui.button(tr(lang,"Close","إغلاق")).clicked();
                }
                ExportTaskState::Failed(err)=>{
                    ui.colored_label(studio_ui::ROSE,crate::fix_ar(&err));
                    close=ui.button(tr(lang,"Close","إغلاق")).clicked();
                }
                ExportTaskState::Idle=>{}
            }
        });
        if close {
            if let Some(handle)=self.export_worker.take(){let _=handle.join();}
            *self.export_task_state.lock().unwrap_or_else(|e|e.into_inner())=ExportTaskState::Idle;
        }
    }

    pub(crate) fn stop_playback(&mut self) {
        self.is_playing=false;
        self.stop_audio_playback();
        self.stop_audio_scrub_preview();
    }

    fn play_bounds(&self)->(usize,usize){
        let length=self.timeline_length.max(1);
        if !self.loop_enabled {return (1,length);}
        let first=self.loop_start_frame.clamp(1,length);
        (first,self.loop_end_frame.clamp(first,length))
    }

    pub(crate) fn toggle_playback(&mut self,now:f64) {
        if self.is_playing {self.stop_playback();return;}
        let (first,last)=self.play_bounds();
        if !(first..=last).contains(&self.current_frame) {self.current_frame=first;}
        self.clear_cel_selection();
        self.advanced_selected_cels.clear();
        self.timeline_delete_focus=false;
        self.selected_audio_idx=None;
        self.last_frame_time=now;
        self.is_playing=true;
        self.start_audio_playback();
    }

    pub(crate) fn tick_playback(&mut self,ctx:&egui::Context,now:f64) {
        if !self.is_playing {return;}
        if self.workspace_mode!=WorkspaceMode::AnimationStudio {self.stop_playback();return;}
        let (first,last)=self.play_bounds();
        let fps=self.project.fps.max(1);
        let (next,wrapped)=crate::timeline_navigation::advance_clock(
            self.current_frame,first,last,fps,&mut self.last_frame_time,now);
        self.current_frame=next;
        if wrapped && !self.project.audio_tracks.is_empty() {self.start_audio_playback();}
        let until=(self.last_frame_time+1./fps as f64-now).clamp(0.,1.);
        ctx.request_repaint_after(Duration::from_secs_f64(until));
    }

    // Layer, cel and media indexes become invalid on replacement, undo or remote reordering.
    pub(crate) fn reset_edit_targets(&mut self) {
        self.erasing_cel=None;
        self.clear_cel_selection();
        self.timeline_delete_focus=false;
        self.advanced_selected_cels.clear();
        self.timeline_cel_drag=None;
        self.timeline_scrub_active=false;
        self.audio_drag_origin=None;
        self.audio_drag_pointer_x=None;
        self.audio_drag_undo_captured=false;
        self.image_drag_origin=None;
        self.image_drag_pointer_x=None;
        self.image_drag_undo_captured=false;
        self.video_drag_origin=None;
        self.video_drag_pointer_x=None;
        self.video_drag_undo_captured=false;
        self.selected_audio_idx=None;
        self.layer_rename_index=None;
        self.layer_settings_window=None;
        self.layer_effect_window=None;
        self.pending_delete_layer=None;
        self.pending_canvas_resize=None;
        self.perspective_drag=None;
        self.pose_drag_joint=None;
        self.canvas_primary_capture=false;
        self.current_stroke=None;
        self.stabilized_cursor=None;
        self.shape_drag_start=None;
        self.shape_drag_current=None;
        self.lasso_dragging_selection=false;
        self.show_text_dialog=false;
        self.show_symbol_dialog=false;
        self.canvas_quick_menu=None;
    }

    pub(crate) fn checkpoint_before_open(&mut self)->bool {
        let lang=self.config.lang;
        let result=if self.online_session.is_some() {
            Err(match lang {
                AppLang::Arabic=>"غادر الغرفة قبل فتح مشروع تاني عشان شغلك مايتبعتش للمشاركين.".to_owned(),
                AppLang::English=>"Leave the room before opening a different project.".to_owned(),
            })
        }else if self.current_stroke.is_some(){
            Err("Finish drawing first.\nخلّص الخط الحالي الأول.".into())
        }else if self.has_unsaved_changes {
            persistence::atomic_save::write_recovery_snapshot(&self.project,"before_open_project").map(|_|())
        }else{Ok(())};
        if let Err(e)=result {
            self.project_notice_title="Stick".into();
            self.project_notice_body=e;
            self.show_project_notice=true;
            return false;
        }
        true
    }

    pub(crate) fn periodic_recovery(&mut self,ctx:&egui::Context,now:f64) {
        use std::sync::mpsc::TryRecvError;
        if now>=self.next_recovery_check {
            self.next_recovery_check=now+60.;
            self.recovery_cache=None;
            persistence::atomic_save::cleanup_recovery();
        }
        ctx.request_repaint_after(Duration::from_secs_f64((self.next_recovery_check-now).clamp(0.,60.)));
        if let Some(job)=self.recovery_job.as_ref() {
            let result=match job.try_recv(){
                Ok(result)=>result,
                Err(TryRecvError::Empty)=>{ctx.request_repaint_after(Duration::from_secs(1));return;}
                Err(TryRecvError::Disconnected)=>Err("Recovery worker stopped.".into()),
            };
            self.recovery_job=None;
            match result {
                Err(reason)=>self.recovery_error(reason),
                Ok(stamp)=>{
                    self.recovery_cache=None;
                    if self.versions.manual {
                        self.versions.notice=tr(self.config.lang,"Saved for 10 hours.","اتحفظت لمدة ١٠ ساعات.");
                    } else {self.versions.last=Some(stamp);}
                }
            }
        }
        if !self.has_unsaved_changes {self.last_autosave_time=now;return;}
        if self.last_autosave_time<=0. {self.last_autosave_time=now;}
        let interval=(self.config.autosave_interval_minutes.clamp(1,60)*60) as f64;
        let remaining=interval-(now-self.last_autosave_time);
        if remaining>0. {
            ctx.request_repaint_after(Duration::from_secs_f64(remaining.min(interval)));
            return;
        }
        if self.current_stroke.is_some() || self.timeline_cel_drag.is_some(){
            ctx.request_repaint_after(Duration::from_millis(500));return;
        }
        self.last_autosave_time=now;
        let label=self.current_project_path.as_ref().and_then(|p|p.file_stem())
            .and_then(|n|n.to_str()).unwrap_or("unsaved_project").to_owned();
        self.queue_version(ctx,label,false);
    }

    pub(crate) fn recovery_error(&mut self,reason:String) {
        self.project_notice_title="Stick".into();
        self.project_notice_body=format!("Auto-save failed. Save a copy manually.\nالحفظ التلقائي فشل. احفظ نسخة يدويًا.\n{reason}");
        self.show_project_notice=true;
    }

    pub(crate) fn recovery_window(&mut self,ctx:&egui::Context,lang:AppLang) {
        if !self.show_recovery_dialog {self.recovery_cache=None;return;}
        self.versions.poll();
        let editor=matches!(self.workspace_mode,WorkspaceMode::AnimationStudio|WorkspaceMode::DrawingOnly);
        let import=editor && self.online_session.is_none();
        let mut restore=None;
        let mut inspect=None;
        let mut save=None;
        let mut take=None;
        let mut open=true;
        let mut close=ctx.input(|i|i.key_pressed(egui::Key::Escape));
        let entries=self.recovery_cache.get_or_insert_with(persistence::atomic_save::list_recovery_snapshots);
        let now=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        egui::Window::new(tr(lang,"Recover a project","استرجاع مشروع"))
            .open(&mut open).collapsible(false).default_width(480.)
            .anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{
                room_ui::paragraph(ui,lang,"Independent copies expire after 10 hours. Save restored work as a project.",
                    "نسخ الاسترجاع بتتحذف بعد ١٠ ساعات. احفظ النسخة اللي رجّعتها كمشروع مستقل.",studio_ui::MINT);
                save=crate::versions::version_controls(ui,&mut self.versions,lang,editor,self.recovery_job.is_some() || self.current_stroke.is_some() || self.shape_drag_start.is_some());
                let query=self.versions.query.trim().to_lowercase().replace(' ',"_");
                if entries.is_empty(){ui.label(tr(lang,"No recovery copies yet.","لسه مفيش نسخ استرجاع."));}
                egui::ScrollArea::vertical().id_salt("version_list").max_height((ctx.screen_rect().height()*0.29).clamp(90.,255.)).show(ui,|ui|{
                    let mut found=false;
                    for entry in entries.iter().filter(|e|e.file_name.to_lowercase().contains(&query)){
                        found=true;
                        let minutes=now.saturating_sub(entry.timestamp_secs)/60;
                        let age=match minutes {
                            0=>tr(lang,"Just now","دلوقتي"),
                            1..=59=>tr(lang,&format!("{minutes} min ago"),&format!("من {minutes} دقيقة")),
                            60..=1439=>tr(lang,&format!("{} h ago",minutes/60),&format!("من {} ساعة",minutes/60)),
                            _=>tr(lang,&format!("{} days ago",minutes/1440),&format!("من {} يوم",minutes/1440)),
                        };
                        ui.horizontal(|ui|{
                            if ui.button(tr(lang,"Restore","استرجاع")).clicked(){restore=Some(entry.path.clone());}
                            if import && ui.button(tr(lang,"Layers","الليرات")).clicked(){inspect=Some(entry.path.clone());}
                            ui.vertical(|ui|{
                                ui.label(egui::RichText::new(crate::fix_ar(&entry.file_name)).strong()).on_hover_text(entry.path.display().to_string());
                                ui.small(format!("{age}    •    {} KB",entry.size_bytes.div_ceil(1024)));
                            });
                        });
                        ui.separator();
                    }
                    if !found && !entries.is_empty(){ui.label(tr(lang,"No matches","مفيش نتيجة مطابقة"));}
                });
                if import {take=crate::versions::layers(ui,&self.versions,lang,(self.project.width,self.project.height));}
                close|=ui.button(tr(lang,"Close","إغلاق")).clicked();
            });
        if let Some(label)=save {self.queue_version(ctx,label,true);}
        if let Some(path)=inspect {self.versions.load(ctx,&path);}
        if let Some(index)=take {
            if let Some((path,doc))=self.versions.selected.take(){
                match self.import_version_layer(&doc,index){
                    Ok(())=>close=true,
                    Err(reason)=>{self.versions.notice=reason; self.versions.selected=Some((path,doc));}
                }
            }
        }
        if let Some(path)=restore {
            close=true;
            match persistence::open_project_safe(&path) {
                Ok(outcome) if self.checkpoint_before_open()=>{
                    self.replace_document(outcome.project);
                    self.pick_workspace_for_document();
                    self.has_unsaved_changes=true;
                    self.status_message=tr(lang,"Recovered as a new copy. Save with Ctrl+S.","فتحنا نسخة مستقلة. احفظها باسم جديد.");
                }
                Ok(_)=>{}
                Err(e)=>{self.project_notice_title="Stick".into();self.project_notice_body=e;self.show_project_notice=true;}
            }
        }
        if close || !open { self.show_recovery_dialog=false;self.recovery_cache=None;self.versions.close(); }
    }

    pub(crate) fn pick_workspace_for_document(&mut self) {
        if self.timeline_length>1 || !self.project.audio_tracks.is_empty(){
            self.workspace_mode=WorkspaceMode::AnimationStudio;
        }else if self.workspace_mode==WorkspaceMode::Launcher{self.workspace_mode=WorkspaceMode::DrawingOnly;}
    }

    pub(crate) fn handle_close(&mut self,ctx:&egui::Context,lang:AppLang){
        if self.allow_close {return;}
        if ctx.input(|i|i.viewport().close_requested()) {
            if self.export_running() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);

                self.project_notice_title="Stick".into();
                self.project_notice_body="Finish or cancel the export before exiting.\nاستنى التصدير يخلص أو الغيه قبل الخروج.".into();
                self.show_project_notice=true;
                return;
            }
            if self.current_stroke.is_some(){
                self.finish_freehand_stroke(None,ctx.input(|i|i.time));
                self.canvas_primary_capture=false;
            }
            if !self.has_unsaved_changes {
                self.leave_online_session();
                self.allow_close=true;
                return;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.stop_playback();
            self.show_exit_dialog=true;
        }
        if !self.show_exit_dialog {return;}
        let mut open=true;
        egui::Window::new(tr(lang,"Save before exiting?","تحب تحفظ قبل الخروج؟"))
            .open(&mut open).collapsible(false).resizable(false)
            .anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{
                ui.horizontal_wrapped(|ui|{
                    let save=ui.button(tr(lang,"Save and exit","احفظ واخرج")).clicked();
                    let discard=ui.button(tr(lang,"Exit without saving","اخرج من غير حفظ")).clicked();
                    if discard || (save && self.trigger_save()){
                        self.show_exit_dialog=false;
                        self.allow_close=true;
                        self.leave_online_session();
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button(tr(lang,"Cancel","إلغاء")).clicked(){self.show_exit_dialog=false;}
                });
            });
        if !open || ctx.input(|i|i.key_pressed(egui::Key::Escape)){self.show_exit_dialog=false;}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsaved_home_and_lobby_close_wait_for_user_choice() {
        for mode in [WorkspaceMode::Launcher,WorkspaceMode::OnlineLobby,WorkspaceMode::AnimationStudio] {
            let ctx=egui::Context::default();
            let mut app=StickApp::new(&ctx);
            app.workspace_mode=mode;
            app.has_unsaved_changes=true;
            let mut input=egui::RawInput::default();
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
            let out=ctx.run(input,|ctx|app.handle_close(ctx,AppLang::Arabic));
            assert!(app.show_exit_dialog && !app.allow_close);
            assert!(out.viewport_output[&egui::ViewportId::ROOT].commands.iter()
                .any(|c|matches!(c,egui::ViewportCommand::CancelClose)));
        }
    }

    #[test]
    fn open_failure_keeps_the_current_edit_and_history() {
        let ctx=egui::Context::default();
        let mut app=StickApp::new(&ctx);
        app.has_unsaved_changes=true;
        app.save_undo_state();
        app.project.layers[0].name="Uncommitted".into();
        let before=app.project.clone();
        assert!(!app.open_project_at_path(std::path::PathBuf::new()));
        assert_eq!(app.project,before);
        assert!(app.has_unsaved_changes && app.show_project_notice);
        assert_eq!(app.undo_stack.len(),1);
    }
}
