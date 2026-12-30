//! Immutable, ordered cel snapshots. Timeline, menu and keyboard operations all
//! use the same selection rules as a Ctrl-drag. A failed operation publishes nothing.
use crate::{
    advanced_timeline::CelAddress as Cell,
    cel_drop,
    frame_tags::Mark,
    history,
    project::{FrameData, FrameMarkerKind},
    tr, SfxType, StickApp, WorkspaceMode,
};
use std::collections::HashSet;

struct Entry {
    source: Cell,
    pose: FrameData,
    mark: Option<Mark>,
}
pub(crate) struct Clip(Vec<Entry>);
impl Clip {
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
    #[cfg(test)]
    pub(super) fn first_pose(&self) -> &FrameData {
        &self.0[0].pose
    }
    fn top(&self) -> usize {
        self.0
            .iter()
            .map(|e| e.source.layer)
            .min()
            .unwrap_or_default()
    }
}

impl StickApp {
    pub(super) fn frames_focused(&self) -> bool {
        self.workspace_mode == WorkspaceMode::AnimationStudio && self.timeline_delete_focus
    }
    pub(super) fn select_all_in_focus(&mut self) {
        let layer = self.active_layer_idx;
        let Some(track) = self.project.layers.get(layer) else {
            return;
        };
        if track.is_perspective_guide() {
            return;
        }
        if self.frames_focused() {
            let end = track.end_frame().min(self.project.total_frames);
            if end > 10_000 {
                self.status_message = tr(
                    self.config.lang,
                    "Select up to 10,000 cells at a time.",
                    "حدد لحد ١٠ آلاف فريم في المرة.",
                );
                return;
            }
            self.clear_cel_selection();
            self.advanced_selected_cels = (1..=end).map(|frame| Cell { layer, frame }).collect();
            self.seek_timeline(layer, self.current_frame.clamp(1, end.max(1)));
        } else {
            let count = self
                .project
                .layer_frame_view(track, self.current_frame)
                .strokes
                .len();
            self.clear_cel_selection();
            self.advanced_selected_cels.clear();
            self.selected_stroke_indices = (0..count).collect();
            if count > 0 {
                self.active_tool_ui = crate::ActiveToolUI::FreeTransform;
            }
        }
    }
    fn frame_targets(&self, cell: Cell, group: bool) -> Vec<Cell> {
        if group && self.advanced_selected_cels.contains(&cell) {
            self.advanced_selected_cels.clone()
        } else {
            vec![cell]
        }
    }
    fn read_frames(
        &self,
        targets: &[Cell],
        cut: bool,
    ) -> Result<(Clip, Vec<(Cell, FrameData)>), String> {
        let lang = self.config.lang;
        let invalid = || {
            tr(
                lang,
                "Select existing frames on editable layers.",
                "راجع حدود الفريمات وقفل وملكية الليرات.",
            )
        };
        let sorted = cel_drop::destinations(targets, 1, 0).map_err(|_| invalid())?;
        let selected = targets.iter().copied().collect::<HashSet<_>>();
        let mut entries = Vec::with_capacity(sorted.len());
        let mut restore = Vec::new();
        // Bound the expanded size, especially for thousands of holds of one large drawing.
        let mut remaining = 96 * 1024 * 1024usize;
        let mut snapshot = |c: Cell| {
            let l = &self.project.layers[c.layer];
            let view = self.project.layer_frame_view(l, c.frame);
            remaining = remaining.checked_sub(history::cel(&view)).ok_or_else(|| {
                tr(
                    lang,
                    "Selection too large. Copy fewer frames.",
                    "حجم الرسومات كبير، انسخ فريمات أقل.",
                )
            })?;
            Ok::<_, String>(view.into_owned())
        };
        for (c, _) in sorted {
            let l = self.project.layers.get(c.layer).ok_or_else(invalid)?;
            if l.is_perspective_guide()
                || c.frame > self.project.total_frames
                || c.frame > l.end_frame()
                || (cut
                    && (self.view_only()
                        || l.locked
                        || l.is_pose_rig
                        || l.is_guide
                        || !self.owns(c.layer)))
            {
                return Err(invalid());
            }
            entries.push(Entry {
                source: c,
                pose: snapshot(c)?,
                mark: l.annotations.get(&c.frame).cloned(),
            });
            let next = Cell {
                frame: c.frame + 1,
                ..c
            };
            if cut
                && next.frame <= l.end_frame()
                && !selected.contains(&next)
                && !l.keyframes.contains_key(&next.frame)
            {
                restore.push((next, snapshot(next)?));
            }
        }
        Ok((Clip(entries), restore))
    }
    pub(super) fn copy_frame(&mut self, layer: usize, frame: usize) {
        self.capture_frames(layer, frame, false, true);
    }
    pub(super) fn cut_frame(&mut self, layer: usize, frame: usize) -> bool {
        self.capture_frames(layer, frame, true, true)
    }
    pub(super) fn capture_frames(
        &mut self,
        layer: usize,
        frame: usize,
        cut: bool,
        group: bool,
    ) -> bool {
        let targets = self.frame_targets(Cell { layer, frame }, group);
        let (clip, restore) = match self.read_frames(&targets, cut) {
            Ok(data) => data,
            Err(msg) => {
                self.status_message = msg;
                return false;
            }
        };
        if cut {
            self.save_undo_state();
            for (c, data) in restore {
                self.project.layers[c.layer].keyframes.insert(c.frame, data);
            }
            for item in &clip.0 {
                let c = item.source;
                let l = &mut self.project.layers[c.layer];
                l.keyframes.insert(
                    c.frame,
                    FrameData {
                        timeline_marker: FrameMarkerKind::Blank,
                        ..Default::default()
                    },
                );
                l.annotations.remove(&c.frame);
            }
            self.clear_cel_selection();
            self.has_unsaved_changes = true;
        }
        if group {
            self.seek_timeline(layer, frame);
            self.timeline_delete_focus = true;
            self.advanced_selected_cels = targets;
        }
        let verb = if cut {
            tr(self.config.lang, "Frames cut", "فريمات اتقصّت")
        } else {
            tr(self.config.lang, "Frames copied", "فريمات اتنسخت")
        };
        self.status_message = format!("{} {verb}", clip.len());
        self.extras.clip = None;
        self.extras.clipboard_label = Some(format!("Stick · {} frames", clip.len()));
        self.clipboard_frame = Some(clip);
        self.play_sfx(SfxType::UiClick);
        true
    }
    pub(super) fn paste_frame(&mut self, layer: usize, frame: usize) {
        let Some(clip) = self.clipboard_frame.take() else {
            return;
        };
        self.place_frames(&clip, layer, frame, clip.len() > 1);
        self.clipboard_frame = Some(clip);
    }
    pub(super) fn duplicate_frames(&mut self) {
        let targets = self.frame_targets(
            Cell {
                layer: self.active_layer_idx,
                frame: self.current_frame,
            },
            true,
        );
        match self.read_frames(&targets, false) {
            Ok((clip, _)) => {
                let after = clip.0.last().unwrap().source.frame + 1;
                self.place_frames(&clip, clip.top(), after, true);
            }
            Err(msg) => self.status_message = msg,
        }
    }
    fn place_frames(&mut self, clip: &Clip, layer: usize, frame: usize, insert: bool) {
        let lang = self.config.lang;
        let invalid = || {
            tr(
                lang,
                "Paste cancelled. Check layer access and timeline limits.",
                "اللصق اتلغى. راجع ملكية الليرات والقفل وحدود التايم لاين.",
            )
        };
        let sources = clip.0.iter().map(|e| e.source).collect::<Vec<_>>();
        let Ok(moves) =
            cel_drop::destinations(&sources, frame as i64, layer as i32 - clip.top() as i32)
        else {
            self.status_message = invalid();
            return;
        };
        let mut slots = cel_drop::Slots::new();
        for &(_, dst) in &moves {
            if self.view_only()
                || !self.owns(dst.layer)
                || self
                    .project
                    .layers
                    .get(dst.layer)
                    .is_none_or(|l| l.locked || l.is_pose_rig || l.is_guide)
            {
                self.status_message = invalid();
                return;
            }
            slots.entry(dst.layer).or_default().insert(dst.frame);
        }
        let mut draft = self.project.clone();
        if insert && cel_drop::reserve(&mut draft, slots).is_err() {
            self.status_message = invalid();
            return;
        }
        for ((_, dst), entry) in moves.iter().zip(&clip.0) {
            let l = &mut draft.layers[dst.layer];
            l.start_cell(dst.frame);
            let mut pose = entry.pose.clone();
            if !matches!(
                pose.timeline_marker,
                FrameMarkerKind::Blank | FrameMarkerKind::InsertedEmpty
            ) {
                pose.timeline_marker = FrameMarkerKind::CopiedPose;
            }
            l.keyframes.insert(dst.frame, pose);
            if let Some(mark) = &entry.mark {
                l.annotations.insert(dst.frame, mark.clone());
            }
            draft.total_frames = draft.total_frames.max(l.end_frame());
        }
        self.save_undo_state();
        self.project = draft;
        self.commit_timeline_duration(self.project.total_frames);
        self.clear_cel_selection();
        self.advanced_selected_cels = moves.into_iter().map(|(_, dst)| dst).collect();
        let first = self.advanced_selected_cels[0];
        self.seek_timeline(first.layer, first.frame);
        self.timeline_delete_focus = self.workspace_mode == WorkspaceMode::AnimationStudio;
        self.has_unsaved_changes = true;
        self.status_message = format!(
            "{} {}",
            clip.len(),
            tr(
                lang,
                "frames pasted · Ctrl+Z to undo",
                "فريمات اتلصقت · Ctrl+Z للتراجع"
            )
        );
        self.play_sfx(SfxType::NewFrame);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn c(frame: usize) -> Cell {
        Cell { layer: 0, frame }
    }
    fn app() -> StickApp {
        let mut a = StickApp::new(&crate::egui::Context::default());
        a.config.sound_effects_enabled = false;
        a.workspace_mode = WorkspaceMode::AnimationStudio;
        a.project.total_frames = 6;
        a.timeline_length = 6;
        let l = &mut a.project.layers[0];
        l.exposure_end = 6;
        l.keyframes.get_mut(&1).unwrap().label = "A".into();
        l.keyframes.insert(
            3,
            FrameData {
                label: "B".into(),
                ..Default::default()
            },
        );
        l.keyframes.insert(
            4,
            FrameData {
                timeline_marker: FrameMarkerKind::Blank,
                ..Default::default()
            },
        );
        l.annotations.insert(
            3,
            Mark {
                label: "أصفر".into(),
                shape: 4,
                rgb: [210, 222, 0],
            },
        );
        a.project.layers.push(a.project.layers[0].clone());
        a.timeline_delete_focus = true;
        a.advanced_selected_cels = vec![c(4), c(2), c(3)];
        a.current_frame = 3;
        a
    }
    #[test]
    fn ctrl_selection_includes_holds_blank_and_marks_and_repeats_from_original() {
        let mut a = app();
        let before = a.project.clone();
        a.copy_art(false);
        a.seek_timeline(0, 10);
        a.advanced_selected_cels.clear();
        a.paste_art();
        let l = &a.project.layers[0];
        assert_eq!(l.keyframes[&10].label, "A");
        assert_eq!(l.keyframes[&11].label, "B");
        assert_eq!(l.keyframes[&12].timeline_marker, FrameMarkerKind::Blank);
        assert_eq!(l.annotations[&11], l.annotations[&3]);
        assert_eq!(a.advanced_selected_cels, [c(10), c(11), c(12)]);
        assert_eq!(a.timeline_length, 12);
        assert_eq!(before.layers[1], a.project.layers[1]);
        let after = a.project.clone();
        a.undo();
        assert_eq!(a.project, before);
        a.redo();
        assert_eq!(a.project, after);
        a.project.layers[0].keyframes.get_mut(&3).unwrap().label = "changed".into();
        a.paste_frame(1, 7);
        assert_eq!(a.project.layers[1].keyframes[&8].label, "B");
    }
    #[test]
    fn menu_packs_disjoint_frames_preserves_overlap_and_shifted_annotations() {
        let mut a = app();
        a.advanced_selected_cels = vec![c(3), c(1), c(1)];
        a.copy_frame(0, 1);
        a.paste_frame(0, 2);
        let l = &a.project.layers[0];
        assert_eq!(l.keyframes[&2].label, "A");
        assert_eq!(l.keyframes[&3].label, "B");
        assert_eq!(l.keyframes[&4].label, "B");
        assert_eq!(l.annotations[&3], l.annotations[&4]);
        assert_eq!(l.keyframes[&5].timeline_marker, FrameMarkerKind::Blank);
        assert_eq!(a.undo_stack.len(), 1);
    }
    #[test]
    fn all_rows_or_none_for_cut_paste_and_overflow() {
        let mut a = app();
        let other = Cell { layer: 1, frame: 3 };
        a.advanced_selected_cels = vec![other, c(1), c(3)];
        a.copy_frame(0, 3);
        a.project.layers[1].locked = true;
        let original = a.project.clone();
        assert!(!a.cut_frame(0, 3));
        a.paste_frame(0, 1);
        a.paste_frame(1, 1);
        assert_eq!(a.project, original);
        assert!(a.undo_stack.is_empty());
        a.project.layers[1].locked = false;
        a.paste_frame(0, crate::timeline_ops::MAX_TIMELINE_FRAMES);
        assert!(a.undo_stack.is_empty());
        let before = a.project.clone();
        assert!(a.cut_frame(0, 3));
        assert_eq!(a.project.layers[0].keyframes[&2].label, "A");
        assert!(a.project.layers.iter().all(|l| l.annotations.is_empty()
            && l.keyframes[&3].timeline_marker == FrameMarkerKind::Blank));
        a.undo();
        assert_eq!(before, a.project);
        a.paste_frame(0, 8);
        assert_eq!(
            a.advanced_selected_cels,
            [c(8), c(9), Cell { layer: 1, frame: 9 }]
        );
        assert_eq!(a.project.layers[1].annotations[&9].label, "أصفر");
    }
    #[test]
    fn duplicate_and_select_layer_leave_clipboard_intact() {
        let mut a = app();
        a.copy_frame(0, 1);
        a.select_all_in_focus();
        assert_eq!(a.advanced_selected_cels.len(), 6);
        a.duplicate_frames();
        assert_eq!(a.project.layers[0].end_frame(), 12);
        assert_eq!(a.project.layers[1].end_frame(), 6);
        assert_eq!(a.clipboard_frame.as_ref().unwrap().len(), 1);
        a.timeline_delete_focus = false;
        a.copy_art(false);
        assert_eq!(a.clipboard_frame.as_ref().unwrap().len(), 1);
    }
}
