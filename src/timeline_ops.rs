//! Timeline editing logic shared by both timeline styles and keyboard shortcuts.
//! Frame numbers are 1-based. A missing key holds the preceding exposure (or
//! evaluates its tween). A blank key explicitly stops the preceding exposure.
use crate::project::{AniProject, FrameData, FrameMarkerKind, TweenMode};

pub const MAX_TIMELINE_FRAMES: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAction {
    Copy,
    Cut,
    Paste,
    DeleteKeyframe,
    DeleteFrame,
    DeleteLayerFrame,
    Keyframe,
    BlankKeyframe,
    Duplicate,
    ExtendHold,
    EndHoldHere,
    InsertEmpty,
}

/// Remove one unit of time across all layers. A key can be removed only if
/// its exposure ends here; otherwise retain the pose needed by the next cel.
fn delete_time(project: &mut AniProject, frame: usize) {
    for index in 0..project.layers.len() {
        let layer = &project.layers[index];
        if layer.is_perspective_guide() {continue;}
        let end = layer.end_frame();
        if frame > end { continue; }
        let continued = (frame < end
            && layer.keyframes.contains_key(&frame)
            && !layer.keyframes.contains_key(&(frame + 1)))
        .then(|| project.evaluate_layer_at_frame(layer, frame + 1));

        project.layers[index].exposure_end = end.saturating_sub(1).max(1);
        let tags=&mut project.layers[index].annotations;
        *tags=std::mem::take(tags).into_iter().filter(|(k,_)|*k!=frame).map(|(k,v)|(if k>frame{k-1}else{k},v)).collect();
        let keys = &mut project.layers[index].keyframes;
        keys.reindex(|key| (key != frame).then_some(if key > frame { key - 1 } else { key }));
        if let Some(data) = continued {
            keys.insert(frame, data);
        }
        if !keys.contains_key(&1) { keys.insert(1, FrameData::default()); }
    }
    // A one-frame sound that lies entirely in the deleted time disappears.
    project.audio_tracks.retain(|t|t.start_frame!=frame || t.end_frame!=frame);
    for track in &mut project.audio_tracks {
        if track.start_frame > frame
            || (track.start_frame == frame && frame == project.total_frames)
        {
            track.start_frame -= 1;
        }
        if track.end_frame >= frame {
            track.end_frame = track.end_frame.saturating_sub(1).max(track.start_frame);
        }
    }
    project.xp_credited_frames.retain_mut(|key| {
        if *key == frame {
            return false;
        }
        if *key > frame {
            *key -= 1;
        }
        true
    });
    project.total_frames -= 1;
}

/// Only a single drawing track without audio owns the entire duration.
/// Multi-track projects retain independent cel deletion (including the
/// existing explicit deletion exception for locked drawing layers).
pub fn owns_time(project:&AniProject) -> bool {
    project.audio_tracks.is_empty() &&
        project.layers.iter().filter(|l|!l.is_perspective_guide()).count()==1
}

/// Validate all targets before mutation and rebuild each affected map once.
/// A held cell is implicit. Re-evaluating its pose after removing an authored
/// key would put that same drawing right back into the deleted slot.
pub fn delete_cells(project:&mut AniProject, cells:&[crate::advanced_timeline::CelAddress])
    -> Result<Vec<usize>, &'static str> {
    let duration=project.total_frames;
    let single=owns_time(project);
    let mut groups=std::collections::BTreeMap::<usize,Vec<usize>>::new();
    for cell in cells {
        if !(1..=duration).contains(&cell.frame) {return Err("Frame is outside the timeline.");}
        let layer=project.layers.get(cell.layer).ok_or("Layer is missing.")?;
        if layer.is_perspective_guide() {return Err("Use the perspective guide controls.");}
        if cell.frame <= layer.end_frame() {
            groups.entry(cell.layer).or_default().push(cell.frame);
        }
    }
    if groups.is_empty(){return Err("Select a frame first.");}
    let mut removed_time=Vec::new();
    for (index,mut removed) in groups {
        removed.sort_unstable();
        removed.dedup();
        let old_end=project.layers[index].end_frame();
        let remaining=old_end-removed.len();
        project.layers[index].exposure_end=remaining.max(1);
        let shift=|key:usize| match removed.binary_search(&key) {
            Ok(_)=>None,
            Err(count)=>Some(key-count),
        };
        let tags=&mut project.layers[index].annotations;
        *tags=std::mem::take(tags).into_iter().filter_map(|(k,v)|shift(k).map(|n|(n,v))).collect();
        let keys=&mut project.layers[index].keyframes;
        keys.reindex(|key| {
            if key > old_end && remaining == 0 { None } else { shift(key) }
        });
        if single {
            project.total_frames=remaining.max(1);
            project.xp_credited_frames=project.xp_credited_frames.iter()
                .filter_map(|&f|shift(f)).collect();
            removed_time=removed;
        }
        if !keys.contains_key(&1) { keys.insert(1, FrameData::default()); }
    }
    project.total_frames=project.content_end();
    Ok(removed_time)
}

/// Duplicate inserts after the selected cel. InsertEmpty inserts before it.
/// Only the selected layer's keys move; audio and other layers stay in sync
/// with their original absolute frame numbers.
fn insert_cel(project: &mut AniProject, index: usize, frame: usize, action: FrameAction) {
    let duplicate = action == FrameAction::Duplicate;
    let at = if duplicate { frame + 1 } else { frame };
    let layer = &project.layers[index];
    let end=layer.end_frame();
    let inserted = if duplicate {
        let mut data = project.evaluate_layer_at_frame(layer, frame);
        data.timeline_marker = FrameMarkerKind::CopiedPose;
        data
    } else {
        FrameData { timeline_marker: FrameMarkerKind::InsertedEmpty, ..Default::default() }
    };
    // A blank cel in a hold must occupy exactly one frame. If there is an
    // explicit key here already it will move intact and resume the exposure.
    let resume = (!duplicate && at<=end && !layer.keyframes.contains_key(&at))
        .then(|| project.evaluate_layer_at_frame(layer, frame));

    // Keep the preceding visible tween pose when the inserted key becomes the
    // new endpoint. Authored keys remain editable and the tween is subdivided.
    let prior = at - 1;
    let tween_at_prior = layer
        .keyframes
        .iter()
        .filter(|(key, _)| **key <= prior)
        .max_by_key(|(key, _)| **key)
        .is_some_and(|(&key, data)| {
            key < prior && (data.motion_tween || data.tween_mode != TweenMode::None)
        });
    let previous_pose = (tween_at_prior && layer.keyframes.keys().any(|&key| key > prior))
        .then(|| project.evaluate_layer_at_frame(layer, prior));

    if at>end {project.layers[index].start_cell(at);}
    let tags=&mut project.layers[index].annotations;
    *tags=std::mem::take(tags).into_iter().map(|(k,v)|(if k>=at{k+1}else{k},v)).collect();
    let keys = &mut project.layers[index].keyframes;
    keys.reindex(|key| Some(if key >= at { key + 1 } else { key }));
    keys.insert(at, inserted);
    if let Some(data) = resume {
        keys.insert(at + 1, data);
    }
    if let Some(data) = previous_pose {
        keys.insert(prior, data);
    }
    let new_end=(end+1).max(at);
    project.layers[index].exposure_end=new_end;
    project.total_frames = project.total_frames.max(new_end);
}

pub fn apply_frame_edit(
    project: &mut AniProject,
    layer_index: usize,
    frame: usize,
    action: FrameAction,
) -> Result<(), &'static str> {
    if frame == 0 || (frame > project.total_frames && action != FrameAction::ExtendHold) {
        return Err("Frame is outside the timeline.");
    }
    let layer = project.layers.get(layer_index).ok_or("Layer is missing.")?;
    if layer.is_perspective_guide() {return Err("Use the perspective guide controls.");}
    if action == FrameAction::DeleteLayerFrame {
        delete_cells(project,&[crate::advanced_timeline::CelAddress{layer:layer_index,frame}])?;
        return Ok(());
    }
    if action == FrameAction::DeleteFrame {
        if project.total_frames <= 1 {
            return Err("Cannot delete the last frame.");
        }
        if project.layers.iter().any(|layer| layer.locked && !layer.is_perspective_guide()) {
            return Err("Unlock all layers before deleting time across the timeline.");
        }
        delete_time(project, frame);
        return Ok(());
    }
    let end=layer.end_frame();
    if layer.locked && action != FrameAction::DeleteKeyframe {
        return Err("This layer is locked.");
    }
    match action {
        FrameAction::EndHoldHere => {
            if !layer.can_end_hold_at(frame) {
                return Err("Choose a frame in the final hold, after all keys and marks.");
            }
            project.layers[layer_index].exposure_end=frame;
            project.total_frames=project.content_end();
        }
        FrameAction::ExtendHold => {
            // A hold is time, not a cloned FrameData. The preceding authored key
            // remains the only source for all newly exposed cells.
            if end >= MAX_TIMELINE_FRAMES
                || layer.annotations.range(MAX_TIMELINE_FRAMES..).next().is_some()
                || frame >= MAX_TIMELINE_FRAMES
                || layer.keyframes.keys().any(|&key| key >= MAX_TIMELINE_FRAMES)
            {
                return Err("The timeline has reached its frame limit.");
            }
            let tags=&mut project.layers[layer_index].annotations;
            *tags=std::mem::take(tags).into_iter().map(|(k,v)|(if k>frame{k+1}else{k},v)).collect();
            let keys = &mut project.layers[layer_index].keyframes;
            if keys.keys().next_back().is_some_and(|&key| key > frame) {
                keys.reindex(|key| Some(if key > frame { key + 1 } else { key }));
            }
            let new_end=end.max(frame)+1;
            project.layers[layer_index].exposure_end=new_end;
            project.total_frames=project.total_frames.max(new_end);
        }
        FrameAction::Duplicate | FrameAction::InsertEmpty => {
            if end >= MAX_TIMELINE_FRAMES
                || layer.annotations.range(MAX_TIMELINE_FRAMES..).next().is_some()
                || (action==FrameAction::Duplicate && frame>=MAX_TIMELINE_FRAMES)
                || layer
                    .keyframes
                    .keys()
                    .any(|&key| key >= MAX_TIMELINE_FRAMES)
            {
                return Err("The timeline has reached its frame limit.");
            }
            insert_cel(project, layer_index, frame, action);
        }
        FrameAction::BlankKeyframe => {
            project.layers[layer_index].start_cell(frame);
            project.layers[layer_index]
                .keyframes
                .insert(frame, FrameData { timeline_marker: FrameMarkerKind::Blank, ..Default::default() });
        }
        FrameAction::Keyframe => {
            let mut data = project.evaluate_layer_at_frame(layer, frame);
            data.timeline_marker = FrameMarkerKind::CopiedPose;
            project.layers[layer_index].start_cell(frame);
            project.layers[layer_index].keyframes.insert(frame, data);
        }
        FrameAction::DeleteKeyframe => {
            let keys = &mut project.layers[layer_index].keyframes;
            if keys.remove(&frame).is_none() {
                return Err("There is no keyframe to delete here.");
            }
            if !keys.contains_key(&1) { keys.insert(1, FrameData::default()); }
            project.layers[layer_index].exposure_end=end;
            project.layers[layer_index].annotations.remove(&frame);
        }
        FrameAction::DeleteFrame | FrameAction::DeleteLayerFrame => unreachable!(),
        FrameAction::Copy | FrameAction::Cut | FrameAction::Paste => {
            return Err("Clipboard operations need the editor clipboard.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{KritaBrushPreset, Stroke, StrokePoint};

    #[test]
    fn deleting_on_the_longest_layer_clamps_playback_before_the_next_repaint() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.project.layers.push(app.project.layers[0].clone());
        app.project.layers[1].exposure_end = 10;
        app.project.layers[0].exposure_end = 24;
        app.timeline_length = 24;
        app.project.total_frames = 24;
        app.loop_start_frame = 23;
        app.loop_end_frame = 24;
        let untouched = app.project.layers[1].clone();
        for f in (22..=24).rev() {
            assert!(app.edit_timeline_frame(0, f, FrameAction::DeleteLayerFrame));
            assert_eq!(app.loop_end_frame, f - 1);
            assert!(app.loop_start_frame <= app.loop_end_frame);
            assert_eq!(app.project.layers[1], untouched);
        }
        app.undo();
        assert_eq!((app.loop_start_frame, app.loop_end_frame), (22, 22));
    }

    #[test]
    fn last_mark_cannot_be_shifted_out_of_the_project() {
        let mut p = AniProject::default();
        p.total_frames = MAX_TIMELINE_FRAMES;
        p.layers[0].annotations.insert(MAX_TIMELINE_FRAMES, crate::frame_tags::Palette::default().motion_mark(true));
        for action in [FrameAction::ExtendHold, FrameAction::Duplicate, FrameAction::InsertEmpty] {
            assert!(apply_frame_edit(&mut p, 0, 1, action).is_err());
            assert!(p.layers[0].annotations.contains_key(&MAX_TIMELINE_FRAMES));
        }
    }

    #[test]
    fn timeline_insertions_round_trip_through_editor_history() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.project.total_frames = 3;
        app.project.layers[0].exposure_end = 3;
        app.timeline_length = 3;
        app.current_frame = 2;
        app.project.layers[0].keyframes.get_mut(&1).unwrap().label = "held".into();
        for action in [FrameAction::Duplicate, FrameAction::InsertEmpty, FrameAction::ExtendHold] {
            let before = serde_json::to_value(&app.project).unwrap();
            assert!(app.edit_timeline_frame(0, 2, action));
            let after = serde_json::to_value(&app.project).unwrap();
            let inserted_frame = app.current_frame;
            assert_eq!(app.timeline_length, 4);
            assert_eq!(app.undo_stack.len(), 1);
            app.undo();
            assert_eq!(serde_json::to_value(&app.project).unwrap(), before);
            assert_eq!((app.current_frame, app.timeline_length), (2, 3));
            assert!(!app.edit_timeline_frame(0, 0, action));
            app.redo();
            assert_eq!(serde_json::to_value(&app.project).unwrap(), after);
            assert_eq!(
                (app.current_frame, app.timeline_length),
                (inserted_frame, 4)
            );
            app.undo();
        }
    }

    #[test]
    fn clipboard_paste_respects_locks_limits_and_commits_preview_duration() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.project.layers[0].keyframes.get_mut(&1).unwrap().label = "copied".into();
        app.copy_frame(0, 1);
        app.project.layers[0].keyframes.get_mut(&1).unwrap().label = "destination".into();
        app.project.layers[0].locked = true;
        app.paste_frame(0, 1);
        app.project.layers[0].locked = false;
        app.paste_frame(0, MAX_TIMELINE_FRAMES + 1);
        assert_eq!(app.project.layers[0].keyframes[&1].label, "destination");
        assert_eq!(app.project.layers[0].keyframes.len(), 1);
        assert!(app.undo_stack.is_empty());

        app.paste_frame(0, 11);
        assert_eq!(app.project.total_frames, 11);
        assert_eq!(app.project.layers[0].keyframes[&11].label, "copied");
        assert_eq!(app.project.layers[0].keyframes.len(), 2);
        app.undo();
        assert_eq!(app.project.total_frames, 1);
        assert_eq!(app.project.layers[0].keyframes.len(), 1);
        app.paste_frame(0, 1);
        assert_eq!(app.project.layers[0].keyframes[&1].label, "copied");
        app.undo();
        assert_eq!(app.project.layers[0].keyframes[&1].label, "destination");
    }

    fn dab() -> Stroke {
        Stroke { ink_id: 0,
            points: vec![StrokePoint {
                x: 15.0,
                y: 20.0,
                pressure: 1.0,
            }],
            color: [0, 0, 0, 255],
            fill_color: None,
            base_width: 5.0,
            is_vector: false,
            brush_preset: KritaBrushPreset::GPenInk,
            opacity: 1.0,
            brush_texture_id: None,
            tip_shape: crate::project::BrushTipShape::Round,
        }
    }

    #[test]
    fn keyframe_copies_current_visible_content_without_removing_original() {
        let mut p = AniProject::default();
        p.total_frames = 12;
        p.layers[0].exposure_end = 12;
        p.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .strokes
            .push(dab());
        apply_frame_edit(&mut p, 0, 6, FrameAction::Keyframe).unwrap();
        assert_eq!(p.layers[0].keyframes[&1].strokes.len(), 1);
        assert_eq!(p.layers[0].keyframes[&6].strokes.len(), 1);
        assert_eq!(p.layers[0].keyframes[&6].timeline_marker, FrameMarkerKind::CopiedPose);
        apply_frame_edit(&mut p, 0, 7, FrameAction::BlankKeyframe).unwrap();
        assert!(p.layers[0].keyframes[&7].strokes.is_empty());
        assert_eq!(p.layers[0].keyframes[&7].timeline_marker, FrameMarkerKind::Blank);
    }

    #[test]
    fn clearing_a_frame_creates_an_empty_keyframe_here_only() {
        let mut p = AniProject::default();
        p.total_frames = 10;
        p.layers[0].exposure_end = 10;
        p.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .strokes
            .push(dab());
        apply_frame_edit(&mut p, 0, 5, FrameAction::BlankKeyframe).unwrap();
        assert_eq!(p.layers[0].keyframes[&1].strokes.len(), 1);
        assert!(p.layers[0].keyframes[&5].strokes.is_empty());
    }

    #[test]
    fn local_delete_on_locked_layer_preserves_other_layers_and_duration() {
        let mut p = AniProject::default();
        p.total_frames = 5;
        p.layers[0].exposure_end = 5;
        p.layers[0].locked = true;
        p.layers[0].keyframes.insert(3, FrameData { label: "move".into(), ..Default::default() });
        p.layers.push(p.layers[0].clone());
        let other = p.layers[1].clone();
        apply_frame_edit(&mut p, 0, 2, FrameAction::DeleteLayerFrame).unwrap();
        assert_eq!(p.total_frames, 5);
        assert_eq!(p.layers[1], other);
        assert!(p.layers[0].locked);
        assert_eq!(p.layers[0].keyframes[&2].label, "move");
        assert_eq!(p.layers[0].end_frame(),4);
        assert!(p.layers[0].exposure_at(5).is_none());
        assert!(!p.layers[0].keyframes.contains_key(&5));
    }

    #[test]
    fn deleting_time_shifts_all_layers_and_preserves_alignment() {
        let mut p = AniProject::default();
        p.total_frames = 10;
        p.layers[0].exposure_end = 10;
        let mut another = p.layers[0].clone();
        another.keyframes.clear();
        another.keyframes.insert(5, FrameData::default());
        p.layers[0].keyframes.insert(5, FrameData::default());
        p.layers.push(another);
        apply_frame_edit(&mut p, 0, 3, FrameAction::DeleteFrame).unwrap();
        assert_eq!(p.total_frames, 9);
        assert!(p.layers.iter().all(|l| l.keyframes.contains_key(&4)));
        assert!(p.layers.iter().all(|l| !l.keyframes.contains_key(&5)));
    }

    #[test]
    fn deleting_first_frame_preserves_the_second_frames_held_drawing() {
        let mut p = AniProject::default();
        p.total_frames = 4;
        p.layers[0].exposure_end = 4;
        p.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .strokes
            .push(dab());
        apply_frame_edit(&mut p, 0, 1, FrameAction::DeleteFrame).unwrap();
        assert_eq!(p.total_frames, 3);
        assert_eq!(
            p.layers[0].keyframes[&1].strokes.len(),
            1,
            "deleting frame 1 should not erase artwork held on old frame 2"
        );
    }

    #[test]
    fn locked_layer_rejects_changes_and_global_deletion() {
        let mut p = AniProject::default();
        p.total_frames = 10;
        p.layers[0].exposure_end = 10;
        p.layers[0].locked = true;
        assert!(apply_frame_edit(&mut p, 0, 5, FrameAction::BlankKeyframe).is_err());
        assert!(apply_frame_edit(&mut p, 0, 5, FrameAction::DeleteFrame).is_err());
        assert_eq!(p.total_frames, 10);
        assert_eq!(p.layers[0].keyframes.len(), 1);
    }

    #[test]
    fn a_keyframe_can_be_deleted_without_removing_timeline_time() {
        let mut p = AniProject::default();
        p.total_frames = 10;
        p.layers[0].exposure_end = 10;
        p.layers[0].keyframes.insert(5, FrameData::default());
        apply_frame_edit(&mut p, 0, 5, FrameAction::DeleteKeyframe).unwrap();
        assert_eq!(p.total_frames, 10);
        assert!(!p.layers[0].keyframes.contains_key(&5));
    }

    #[test]
    fn duplicate_held_cel_preserves_all_content_and_moves_the_next_key() {
        let mut p = AniProject::default();
        p.total_frames = 4;
        p.layers[0].exposure_end = 4;
        let mut content: FrameData = serde_json::from_value(serde_json::json!({
            "text_items": [{"content":"held"}], "media_items": [{"path":"sample.png"}],
            "symbol_instances": [{"symbol_name":"bird"}], "label":"original"
        }))
        .unwrap();
        content.strokes.push(dab());
        p.layers[0].keyframes.insert(1, content.clone());
        p.layers[0].keyframes.insert(
            3,
            FrameData {
                label: "next".into(),
                ..Default::default()
            },
        );
        let mut background = p.layers[0].clone();
        background.locked = true;
        p.layers.push(background);
        let unchanged = serde_json::to_value(&p.layers[1]).unwrap();
        apply_frame_edit(&mut p, 0, 2, FrameAction::Duplicate).unwrap();
        assert_eq!(p.total_frames, 5);
        let copied = &p.layers[0].keyframes[&3];
        let mut expected = content.clone();
        expected.timeline_marker = FrameMarkerKind::CopiedPose;
        assert_eq!(copied, &expected);
        assert_eq!(p.layers[0].keyframes[&4].label, "next");
        p.layers[0].keyframes.get_mut(&3).unwrap().strokes.clear();
        assert_eq!(p.layers[0].keyframes[&1].strokes.len(), 1);
        assert_eq!(serde_json::to_value(&p.layers[1]).unwrap(), unchanged);
    }

    #[test]
    fn extend_hold_does_not_clone_and_preserves_other_layers() {
        let mut p = AniProject::default();
        p.total_frames = 4;
        p.layers[0].exposure_end = 4;
        p.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(dab());
        p.layers[0].keyframes.insert(3, FrameData { label: "next".into(), ..Default::default() });
        p.layers.push(p.layers[0].clone());
        let other = serde_json::to_value(&p.layers[1]).unwrap();
        for at in [1, 2, 3] {
            apply_frame_edit(&mut p, 0, at, FrameAction::ExtendHold).unwrap();
        }
        assert_eq!(p.total_frames, 7);
        assert_eq!(p.layers[0].keyframes.len(), 2);
        assert_eq!(p.layers[0].keyframes[&6].label, "next");
        p.layers[0].keyframes.get_mut(&1).unwrap().strokes.clear();
        for at in 1..6 {
            assert!(p.evaluate_layer_at_frame(&p.layers[0], at).strokes.is_empty());
            assert_eq!(p.layers[0].keyframes.contains_key(&at), at == 1);
        }
        assert_eq!(serde_json::to_value(&p.layers[1]).unwrap(), other);
    }

    #[test]
    fn extend_hold_from_preview_and_limits_are_safe() {
        let mut p = AniProject::default();
        apply_frame_edit(&mut p, 0, 11, FrameAction::ExtendHold).unwrap();
        assert_eq!(p.total_frames, 12);
        assert_eq!(p.layers[0].keyframes.len(), 1);
        let before = serde_json::to_value(&p).unwrap();
        assert!(apply_frame_edit(&mut p, 0, 0, FrameAction::ExtendHold).is_err());
        assert!(apply_frame_edit(&mut p, 0, MAX_TIMELINE_FRAMES, FrameAction::ExtendHold).is_err());
        assert_eq!(serde_json::to_value(&p).unwrap(), before);
        p.layers[0].locked = true;
        assert!(apply_frame_edit(&mut p, 0, 1, FrameAction::ExtendHold).is_err());
        assert_eq!(p.total_frames, 12);
    }

    #[test]
    fn inserted_blank_interrupts_a_hold_for_exactly_one_frame() {
        for at in [1, 3, 5] {
            let mut p = AniProject::default();
            p.total_frames = 5;
            p.layers[0].exposure_end = 5;
            p.layers[0]
                .keyframes
                .get_mut(&1)
                .unwrap()
                .strokes
                .push(dab());
            apply_frame_edit(&mut p, 0, at, FrameAction::InsertEmpty).unwrap();
            assert_eq!(p.total_frames, 6);
            for frame in 1..=6 {
                let visible = p.evaluate_layer_at_frame(&p.layers[0], frame);
                assert_eq!(visible.strokes.len(), usize::from(frame != at));
            }
        }
    }

    #[test]
    fn inserted_empty_and_duplicate_have_distinct_persistent_markers() {
        let mut p = AniProject::default();
        p.total_frames = 3;
        p.layers[0].exposure_end = 3;
        apply_frame_edit(&mut p, 0, 2, FrameAction::InsertEmpty).unwrap();
        assert_eq!(p.layers[0].keyframes[&2].timeline_marker, FrameMarkerKind::InsertedEmpty);
        apply_frame_edit(&mut p, 0, 2, FrameAction::Duplicate).unwrap();
        assert_eq!(p.layers[0].keyframes[&3].timeline_marker, FrameMarkerKind::CopiedPose);
    }
    #[test]
    fn duplicate_can_append_and_insertion_failures_are_atomic() {
        let mut p = AniProject::default();
        apply_frame_edit(&mut p, 0, 1, FrameAction::Duplicate).unwrap();
        assert_eq!(p.total_frames, 2);
        assert!(p.layers[0].keyframes.contains_key(&2));
        for action in [FrameAction::Duplicate, FrameAction::InsertEmpty] {
            assert!(apply_frame_edit(&mut p, 0, 0, action).is_err());
            assert!(apply_frame_edit(&mut p, 0, 3, action).is_err());
            p.layers[0].locked = true;
            assert!(apply_frame_edit(&mut p, 0, 1, action).is_err());
            p.layers[0].locked = false;
            p.total_frames = MAX_TIMELINE_FRAMES;
            p.layers[0].exposure_end = MAX_TIMELINE_FRAMES;
            assert!(apply_frame_edit(&mut p, 0, 1, action).is_err());
            assert_eq!(p.total_frames, MAX_TIMELINE_FRAMES);
            assert_eq!(p.layers[0].keyframes.len(), 2);
            p.total_frames = 2;
            p.layers[0].exposure_end = 2;
        }
    }

    #[test]
    fn duplicate_uses_the_visible_tween_pose() {
        let mut p = AniProject::default();
        p.total_frames = 5;
        p.layers[0].exposure_end = 5;
        for (key, x) in [(1, 0.0), (5, 20.0)] {
            let data = serde_json::from_value(serde_json::json!({
                "symbol_instances":[{"symbol_name":"bird","x":x}],
                "tween_mode":"Classic", "easing":"Linear"
            }))
            .unwrap();
            p.layers[0].keyframes.insert(key, data);
        }
        apply_frame_edit(&mut p, 0, 3, FrameAction::Duplicate).unwrap();
        for (key, x) in [(2, 5.0), (3, 10.0), (4, 10.0), (5, 15.0), (6, 20.0)] {
            assert_eq!(
                p.evaluate_layer_at_frame(&p.layers[0], key)
                    .symbol_instances[0]
                    .x,
                x
            );
        }
    }

    #[test]
    fn delete_time_keeps_mid_span_artwork_and_shifts_global_markers() {
        let mut p = AniProject::default();
        p.total_frames = 7;
        p.layers[0].exposure_end = 7;
        p.layers[0].keyframes.insert(
            3,
            FrameData {
                strokes: vec![dab()],
                ..Default::default()
            },
        );
        p.layers[0].keyframes.insert(7, FrameData::default());
        p.audio_tracks.push(
            serde_json::from_value(serde_json::json!({
                "start_frame": 4, "end_frame": 7
            }))
            .unwrap(),
        );
        p.xp_credited_frames = vec![1, 3, 7];
        apply_frame_edit(&mut p, 0, 3, FrameAction::DeleteFrame).unwrap();
        assert_eq!(p.evaluate_layer_at_frame(&p.layers[0], 3).strokes.len(), 1);
        assert!(p.layers[0].keyframes[&6].strokes.is_empty());
        assert_eq!(p.audio_tracks[0].start_frame, 3);
        assert_eq!(p.audio_tracks[0].end_frame, 6);
        assert_eq!(p.xp_credited_frames, vec![1, 6]);
    }

    #[test]
    fn removing_a_key_does_not_recreate_it_from_the_following_hold() {
        let mut p=AniProject::default();
        p.total_frames=8;
        p.layers[0].exposure_end = 8;
        let keys=&mut p.layers[0].keyframes;
        keys.get_mut(&1).unwrap().label="original".into();
        keys.insert(3,FrameData{label:"remove".into(),..Default::default()});
        keys.insert(7,FrameData{label:"future".into(),..Default::default()});
        apply_frame_edit(&mut p,0,3,FrameAction::DeleteLayerFrame).unwrap();
        assert_eq!(p.total_frames,7);
        assert!(!p.layers[0].keyframes.contains_key(&3));
        assert_eq!(p.evaluate_layer_at_frame(&p.layers[0],3).label,"original");
        assert_eq!(p.layers[0].keyframes[&6].label,"future");
    }

    #[test]
    fn delete_group_is_atomic_and_keeps_sound_and_other_layers_fixed() {
        use crate::advanced_timeline::CelAddress;
        let mut p=AniProject::default();
        p.total_frames=8;
        p.layers[0].exposure_end = 8;
        p.layers[0].keyframes.insert(7,FrameData{label:"later".into(),..Default::default()});
        p.layers.push(p.layers[0].clone());
        p.audio_tracks.push(serde_json::from_value(serde_json::json!({"start_frame":4,"end_frame":7})).unwrap());
        let before=p.clone();
        let cell=|frame|CelAddress{layer:0,frame};
        assert!(delete_cells(&mut p,&[cell(2),cell(9)]).is_err());
        assert_eq!(p,before);
        assert!(delete_cells(&mut p,&[cell(2),cell(4),cell(2)]).unwrap().is_empty());
        assert_eq!(p.layers[0].keyframes[&5].label,"later");
        assert_eq!(p.layers[1],before.layers[1]);
        assert_eq!(p.audio_tracks,before.audio_tracks);
        assert_eq!(p.total_frames,8);
    }

    #[test]
    fn delete_held_selection_and_restore_with_one_undo() {
        use crate::advanced_timeline::CelAddress;
        let mut app=crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled=false;
        app.timeline_length=6;
        app.project.total_frames=6;
        app.project.layers[0].exposure_end = 6;
        app.current_frame=5;
        app.loop_start_frame=3;
        app.loop_end_frame=6;
        app.project.xp_credited_frames=vec![1,2,4,6];
        app.advanced_selected_cels=vec![CelAddress{layer:0,frame:2},CelAddress{layer:0,frame:5}];
        let before=app.project.clone();
        assert!(app.edit_timeline_frame(0,5,FrameAction::DeleteLayerFrame));
        assert_eq!((app.timeline_length,app.current_frame,app.loop_start_frame,app.loop_end_frame),(4,2,2,4));
        assert_eq!(app.project.xp_credited_frames,vec![1,3,4]);
        assert_eq!(app.undo_stack.len(),1);
        app.undo();
        assert_eq!(app.project,before);
        assert_eq!((app.current_frame,app.loop_start_frame,app.loop_end_frame),(5,3,6));
        app.redo();
        assert_eq!(app.timeline_length,4);
    }

    #[test]
    fn delete_only_frame_resets_art_and_keeps_one_editable_frame() {
        let mut p=AniProject::default();
        p.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(dab());
        apply_frame_edit(&mut p,0,1,FrameAction::DeleteLayerFrame).unwrap();
        assert_eq!(p.total_frames,1);
        assert_eq!(p.layers[0].keyframes[&1],FrameData::default());
    }

    #[test]
    fn extend_then_toolbar_delete_returns_to_the_authored_timeline() {
        let mut app=crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled=false;
        app.timeline_length=5;
        app.project.total_frames=5;
        app.project.layers[0].exposure_end = 5;
        app.current_frame=2;
        app.project.layers[0].keyframes.insert(3,FrameData{label:"next".into(),..Default::default()});
        let before=app.project.clone();
        assert!(app.extend_current_frame());
        let extended=app.project.clone();
        app.remove_current_frames();
        assert_eq!(app.project,before);
        assert_eq!(app.timeline_length,5);
        app.undo();
        assert_eq!(app.project,extended);
        app.redo();
        assert_eq!(app.project,before);
    }
}

#[cfg(test)]
mod guide_deletion_tests {
    use super::*;
    #[test]
    fn perspective_is_not_a_second_animation_track(){
        let mut p=AniProject::default();
        p.total_frames=6;
        p.layers[0].exposure_end = 6;
        let mut guide=p.layers[0].clone();
        guide.name="Perspective Guide".into();
        guide.is_guide=true;
        guide.locked=true;
        p.layers.push(guide.clone());
        assert!(owns_time(&p));
        apply_frame_edit(&mut p,0,3,FrameAction::DeleteLayerFrame).unwrap();
        assert_eq!(p.total_frames,5);
        apply_frame_edit(&mut p,0,1,FrameAction::DeleteFrame).unwrap();
        assert_eq!(p.layers[1],guide);
        assert_eq!(p.total_frames,4);
    }
    #[test]
    fn deleting_time_drops_covered_audio_not_the_neighbor(){
        let mut p=AniProject::default();
        p.total_frames=4;
        p.layers[0].exposure_end = 4;
        for f in [3,4]{p.audio_tracks.push(serde_json::from_value(serde_json::json!({
            "start_frame":f,"end_frame":f,"name":format!("clip{f}")
        })).unwrap());}
        apply_frame_edit(&mut p,0,3,FrameAction::DeleteFrame).unwrap();
        assert_eq!(p.audio_tracks.len(),1);
        assert_eq!(p.audio_tracks[0].name,"clip4");
        assert_eq!(p.audio_tracks[0].start_frame,3);
    }
}
