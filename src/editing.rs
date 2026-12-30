//! In-app clipboard for ink, lasso pixels, text and media. Frame commands
//! keep their own clipboard and are used when no artwork is selected.
use crate::{egui, online_ink, raster_patch, tr, FrameData, StickApp, StrokePoint};

pub fn fit(size: egui::Vec2, w: u32, h: u32) -> f32 {
    ((size.x - 32.).max(1.) / w.max(1) as f32)
        .min((size.y - 32.).max(1.) / h.max(1) as f32)
        .min(6.)
}

impl StickApp {
    pub fn reset_view(&mut self) {
        self.pan_offset = egui::Vec2::ZERO;
        self.canvas_rotation_deg = 0.;
        self.canvas_flip_h = false;
        self.canvas_flip_v = false;
        self.extras.fit = true;
    }

    pub fn constrain_line(&mut self, end: egui::Pos2, pressure: f32) {
        let Some(s) = self.current_stroke.as_mut() else {
            return;
        };
        s.points.truncate(1);
        if s.points
            .first()
            .is_some_and(|a| (a.x - end.x).hypot(a.y - end.y) > 0.01)
        {
            s.points.push(StrokePoint {
                x: end.x,
                y: end.y,
                pressure,
            });
        }
        self.stabilized_cursor = Some(end);
    }

    pub fn copy_art(&mut self, cut: bool) {
        if cut && self.is_active_layer_locked() {
            return;
        }
        let idx = self.active_layer_idx;
        let n = self.current_frame;
        let Some(l) = self.project.layers.get(idx) else {
            return;
        };
        if self.frames_focused() || (self.pixel_selection.is_none()
            && self.selected_stroke_indices.is_empty()
            && self.selected_text_item_index.is_none()
            && self.selected_media_idx.is_none())
        {
            self.capture_frames(idx, n, cut, self.frames_focused());
            return;
        }
        let mut rest = self.project.evaluate_layer_at_frame(l, n);
        let mut clip = FrameData::default();
        let (w, h) = (self.project.width, self.project.height);
        let selected=(self.selected_stroke_indices.len()>32).then(||
            self.selected_stroke_indices.iter().copied().collect::<std::collections::HashSet<_>>());
        for (i, s) in std::mem::take(&mut rest.strokes).into_iter().enumerate() {
            if let Some(mask) = &self.pixel_selection {
                let Some((mut selected, origin)) = raster_patch::rasterize(&s, w, h) else {
                    rest.strokes.push(s);
                    continue;
                };
                let mut outside = selected.clone();
                let size = (selected.width(), selected.height());
                mask.clip_crop(selected.data_mut(), origin, size, false);
                if !selected.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0) {
                    rest.strokes.push(s);
                    continue;
                }
                mask.clip_crop(outside.data_mut(), origin, size, true);
                let clipped = s
                    .points
                    .iter()
                    .any(|p| p.x < 0. || p.y < 0. || p.x >= w as f32 || p.y >= h as f32);
                if clipped && cut {
                    self.status_message = tr(
                        self.config.lang,
                        "Cut cancelled. Stroke extends off canvas.",
                        "الخط خارج حدود اللوحة، القص اتلغى لحماية الرسم.",
                    );
                    return;
                }
                if !clipped && !outside.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0) {
                    clip.strokes.push(s);
                } else {
                    let Some(part) = raster_patch::from_pixmap(&selected, origin) else {
                        return;
                    };
                    clip.strokes.push(part);
                    if cut {
                        let Some(part) = raster_patch::from_pixmap(&outside, origin) else {
                            return;
                        };
                        rest.strokes.push(part);
                    }
                }
            } else if selected.as_ref().map_or_else(||self.selected_stroke_indices.contains(&i),|set|set.contains(&i)) {
                clip.strokes.push(s);
            } else {
                rest.strokes.push(s);
            }
        }
        if let Some(i) = self
            .selected_text_item_index
            .filter(|i| *i < rest.text_items.len())
        {
            clip.text_items.push(rest.text_items.remove(i));
        }
        if let Some(i) = self
            .selected_media_idx
            .filter(|i| *i < rest.media_items.len())
        {
            clip.media_items.push(rest.media_items.remove(i));
        }
        if clip.strokes.is_empty() && clip.text_items.is_empty() && clip.media_items.is_empty() {
            return;
        }
        self.extras.clipboard_label=Some("Stick · selection".into());
        self.extras.clip = Some(clip);
        if cut {
            self.save_undo_state();
            self.ensure_editable_keyframe();
            self.project.layers[idx].keyframes.insert(n, rest);
            self.clear_cel_selection();
            self.has_unsaved_changes = true;
        }
        self.status_message = if cut {
            tr(self.config.lang, "Selection cut", "تم قص التحديد")
        } else {
            tr(self.config.lang, "Selection copied", "تم نسخ التحديد")
        };
    }
    fn has_objects(&self) -> bool {
        !self.selected_stroke_indices.is_empty() || self.selected_text_item_index.is_some()
            || self.selected_media_idx.is_some()
    }

    pub(super) fn duplicate_art(&mut self) {
        if self.is_active_layer_locked() || self.frames_focused() || self.drawing_layer_hidden()
            || (!self.has_objects() && self.pixel_selection.is_none()) {return;}
        let previous=self.extras.clip.take();
        let label=self.extras.clipboard_label.take();
        self.copy_art(false);
        if self.extras.clip.is_some() {
            self.paste_art();
            self.advanced_selected_cels.clear();
            self.active_tool_ui=crate::ActiveToolUI::FreeTransform;
        }
        self.extras.clip=previous;
        self.extras.clipboard_label=label;
    }

    pub(super) fn nudge_art(&mut self,ctx:&egui::Context) {
        if self.frames_focused() || !self.has_objects() || self.is_active_layer_locked()
            || self.active_tool_ui!=crate::ActiveToolUI::FreeTransform || self.drawing_layer_hidden()
            || self.pixel_selection.is_some() || self.advanced_selected_cels.len()>1 {return;}
        let delta=ctx.input(|i|{
            if i.modifiers.alt || i.modifiers.command || i.modifiers.ctrl {return egui::Vec2::ZERO;}
            let axis=|a,b| (i.key_pressed(a) as i8-i.key_pressed(b) as i8) as f32;
            egui::vec2(axis(egui::Key::ArrowRight,egui::Key::ArrowLeft),axis(egui::Key::ArrowDown,egui::Key::ArrowUp))
                * if i.modifiers.shift {10.}else{1.}
        });
        if delta!=egui::Vec2::ZERO{
            self.save_undo_state();
            self.move_selected_items(delta);
        }
    }
    pub fn paste_art(&mut self) {
        if self.is_active_layer_locked() {
            return;
        }
        let Some(mut clip) = self.extras.clip.clone() else {
            self.paste_frame(self.active_layer_idx, self.current_frame);
            return;
        };
        self.save_undo_state();
        self.ensure_editable_keyframe();
        self.clear_cel_selection();
        let data = self.project.layers[self.active_layer_idx]
            .keyframes
            .get_mut(&self.current_frame)
            .unwrap();
        online_ink::identify(&data.strokes, &mut clip.strokes);
        self.selected_stroke_indices =
            (data.strokes.len()..data.strokes.len() + clip.strokes.len()).collect();
        data.strokes.append(&mut clip.strokes);
        if !clip.text_items.is_empty() {
            self.selected_text_item_index = Some(data.text_items.len());
            data.text_items.append(&mut clip.text_items);
        }
        if !clip.media_items.is_empty() {
            self.selected_media_idx = Some(data.media_items.len());
            data.media_items.append(&mut clip.media_items);
        }
        self.has_unsaved_changes = true;
        self.status_message = tr(
            self.config.lang,
            "Pasted in place. Move the selection to position it.",
            "اتلصق في مكانه. حرّك التحديد للمكان اللي عايزه.",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advanced_timeline::CelAddress;
    fn editor() -> StickApp {
        let mut app = StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app
    }
    #[test]
    fn fit_handles_landscape_portrait_and_very_large_stages() {
        for (w, h) in [(1920, 1080), (1080, 1920), (8192, 8192)] {
            let factor = fit(egui::vec2(850., 580.), w, h);
            assert!(factor * w as f32 <= 819. && factor * h as f32 <= 549.);
        }
    }
    #[test]
    fn straight_line_selection_clipboard_and_undo() {
        let mut app = editor();
        app.append_freehand_sample(egui::pos2(18., 15.), None, 1., 0.);
        app.extras.straight = true;
        app.constrain_line(egui::pos2(30., 88.), 1.);
        app.constrain_line(egui::pos2(99., 14.), 1.);
        app.finish_freehand_stroke(Some(egui::pos2(100., 15.)), 3.);
        let s = &app.project.layers[0].keyframes[&1].strokes[0];
        assert_eq!(s.points.len(), 2);
        assert_eq!(
            (s.points[0].y, s.points[1].x, s.points[1].y),
            (15., 100., 15.)
        );
        app.selected_stroke_indices = vec![0];
        app.copy_art(false);
        app.paste_art();
        assert_eq!(app.project.layers[0].keyframes[&1].strokes.len(), 2);
        app.copy_art(true);
        assert_eq!(app.project.layers[0].keyframes[&1].strokes.len(), 1);
        app.undo();
        assert_eq!(app.project.layers[0].keyframes[&1].strokes.len(), 2);
    }
    #[test]
    fn select_duplicate_and_nudge_do_not_replace_clipboard_or_source() {
        let ctx=egui::Context::default();
        let mut a=editor();
        a.append_freehand_sample(egui::pos2(20.,25.),None,1.,0.);
        a.finish_freehand_stroke(Some(egui::pos2(90.,25.)),1.);
        a.select_all_in_focus();
        let first=a.project.layers[0].keyframes[&1].strokes[0].clone();
        a.extras.clip=Some(FrameData{label:"before".into(),..Default::default()});
        a.duplicate_art();
        assert_eq!(a.extras.clip.as_ref().unwrap().label,"before");
        assert_eq!(a.selected_stroke_indices,[1]);
        for (key,modifiers) in [(egui::Key::ArrowRight,egui::Modifiers::SHIFT),(egui::Key::ArrowDown,egui::Modifiers::NONE)] {
            let event=egui::Event::Key{key,physical_key:None,pressed:true,repeat:false,modifiers};
            let _=ctx.run(egui::RawInput{events:vec![event],modifiers,..Default::default()},|ctx|a.nudge_art(ctx));
        }
        let ink=&a.project.layers[0].keyframes[&1].strokes;
        assert_eq!(ink[0],first);
        assert_eq!(ink[1].points[0].x,first.points[0].x+10.);
        assert_eq!(ink[1].points[0].y,first.points[0].y+1.);
        a.undo();a.undo();a.undo();
        assert_eq!(a.project.layers[0].keyframes[&1].strokes,[first]);
    }
    #[test]
    fn mark_held_exposures_without_changing_another_layer() {
        let mut app = editor();
        app.project.total_frames = 8;
        app.project.layers[0].exposure_end = 8;
        app.timeline_length = 8;
        app.project.layers.push(app.project.layers[0].clone());
        let other = app.project.layers[1].clone();
        app.advanced_selected_cels = vec![
            CelAddress { layer: 0, frame: 2 },
            CelAddress { layer: 0, frame: 5 },
        ];
        let mark = crate::frame_tags::Mark {
            shape: 2,
            rgb: [25, 90, 140],
            label: "مراجعة".into(),
        };
        app.mark_frames(Some(mark.clone()));
        assert_eq!(app.project.layers[0].annotations.len(), 2);
        assert_eq!(app.project.layers[0].keyframes.len(), 1);
        app.current_frame = 2;
        assert!(app.extend_current_frame());
        assert_eq!(app.project.layers[0].annotations[&6], mark);
        assert_eq!(app.project.layers[1], other);
        app.undo();
        app.undo();
        assert!(app.project.layers[0].annotations.is_empty());
    }
    #[test]
    fn hundred_step_local_history() {
        let mut app = editor();
        for i in 1..=110 {
            app.save_undo_state();
            app.project.layers[0].name = i.to_string();
        }
        assert_eq!(app.undo_stack.len(), 100);
        for _ in 0..100 {
            app.undo();
        }
        assert_eq!(app.project.layers[0].name, "10");
        for _ in 0..100 {
            app.redo();
        }
        assert_eq!(app.project.layers[0].name, "110");
    }
}
