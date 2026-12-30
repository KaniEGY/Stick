//! Concurrent ink has a stable per-cel order. A local undo removes the
//! original mark by id even when another artist painted over it.
use crate::project::{AniProject, FrameMarkerKind, Stroke};
use crate::project_sync::ProjectEdit;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub layer: usize,
    pub frame: usize,
    add: Vec<Stroke>,
    remove: Vec<u64>,
}

pub fn identify(existing: &[Stroke], batch: &mut [Stroke]) {
    let clock = existing.iter().map(|s| s.ink_id >> 32).max().unwrap_or(0);
    let mut random = [0; 4];
    if getrandom::getrandom(&mut random).is_err() || clock + batch.len() as u64 > u32::MAX as u64 {
        return;
    }
    for (i, stroke) in batch.iter_mut().enumerate() {
        stroke.ink_id = ((clock + i as u64 + 1) << 32) | u32::from_le_bytes(random) as u64;
    }
}

impl Change {
    /// The common room edit appends a pen stroke to one existing key, or
    /// undoes that append. Compare borrowed fields so the cost of a single
    /// stroke does not include copying every other frame in this layer.
    pub(crate) fn tail(old: &crate::Layer, new: &crate::Layer) -> Option<Self> {
        use crate::project::{FrameData, Layer};
        let Layer {
            name,
            visible: _,
            locked,
            is_guide,
            is_pose_rig,
            is_reference,
            xp_first_paint_rewarded: _,
            opacity,
            effect,
            keyframes,
            background,
            room_key,
            annotations,
            exposure_end,
        } = old;
        if *room_key != new.room_key
            || *name != new.name
            || *locked != new.locked
            || *is_guide != new.is_guide
            || *is_pose_rig != new.is_pose_rig
            || *is_reference != new.is_reference
            || *opacity != new.opacity
            || *effect != new.effect
            || *background != new.background
            || *exposure_end != new.exposure_end
            || *annotations != new.annotations
            || keyframes.len() != new.keyframes.len()
        {
            return None;
        }
        let mut edit = None;
        for ((&frame, before), (&other, after)) in keyframes.iter().zip(&new.keyframes) {
            if frame != other {
                return None;
            }
            if std::ptr::eq(before, after) || before == after {
                continue;
            }
            let FrameData {
                timeline_marker: _,
                strokes,
                media_items,
                symbol_instances,
                text_items,
                label,
                motion_tween,
                tween_mode,
                easing,
            } = before;
            if edit.is_some()
                || after.timeline_marker != FrameMarkerKind::Legacy
                || *media_items != after.media_items
                || *symbol_instances != after.symbol_instances
                || *text_items != after.text_items
                || *label != after.label
                || *motion_tween != after.motion_tween
                || *tween_mode != after.tween_mode
                || *easing != after.easing
            {
                return None;
            }
            let adding = strokes.len() < after.strokes.len();
            let (short, long) = if adding {
                (strokes, &after.strokes)
            } else {
                (&after.strokes, strokes)
            };
            if !(1..=32).contains(&(long.len() - short.len())) || !long.starts_with(short) {
                return None;
            }
            let marks = &long[short.len()..];
            let mut last = short.iter().map(|s| s.ink_id).max().unwrap_or(0);
            for s in marks {
                if s.ink_id <= last {
                    return None;
                }
                last = s.ink_id;
            }
            let delta = Self {
                layer: 0,
                frame,
                add: if adding { marks.to_vec() } else { vec![] },
                remove: if adding {
                    vec![]
                } else {
                    marks.iter().map(|s| s.ink_id).collect()
                },
            };
            delta.validate(old).ok()?;
            edit = Some(delta);
        }
        edit
    }

    // Only take the fast path if it reproduces the ENTIRE new document.
    // All other edits (including transforms) retain the generic diff.
    pub fn between(old: &AniProject, new: &AniProject) -> Option<Self> {
        for (layer, (a, b)) in old.layers.iter().zip(&new.layers).enumerate() {
            if a == b {
                continue;
            }
            for (&frame, after) in &b.keyframes {
                let before = a
                    .exposure_at(frame)
                    .map_or(&[][..], |(_, fd)| fd.strokes.as_slice());
                let after = &after.strokes;
                if before.len() == after.len() {
                    continue;
                }
                let (short, long, adding) = if before.len() < after.len() {
                    (before, after.as_slice(), true)
                } else {
                    (after.as_slice(), before, false)
                };
                let start = short.iter().zip(long).take_while(|(a, b)| a == b).count();
                let end = start + long.len() - short.len();
                if short[start..] != long[end..] || end - start > 32 {
                    return None;
                }
                let marks = &long[start..end];
                let delta = Self {
                    layer,
                    frame,
                    add: if adding { marks.to_vec() } else { vec![] },
                    remove: if adding {
                        vec![]
                    } else {
                        marks.iter().map(|s| s.ink_id).collect()
                    },
                };
                let mut check = old.clone();
                delta.apply(&mut check).ok()?;
                check.layers[layer].xp_first_paint_rewarded = b.xp_first_paint_rewarded;
                check.xp_credited_frames.clone_from(&new.xp_credited_frames);
                return (check == *new).then_some(delta);
            }
        }
        None
    }

    fn validate(&self, target: &crate::Layer) -> Result<(), String> {
        let Change {
            layer: _,
            frame,
            add,
            remove,
        } = self;
        if !(1..=20000).contains(frame)
            || add.is_empty() == remove.is_empty()
            || add.len().max(remove.len()) > 32
            || remove.contains(&0)
            || add.iter().any(|s| {
                s.ink_id == 0
                    || s.points.len() > 25000
                    || !s.base_width.is_finite()
                    || !(0.0..=4096.).contains(&s.base_width)
                    || s.points
                        .iter()
                        .any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.pressure.is_finite())
            })
        {
            return Err("Invalid ink edit".into());
        }
        let prior = target.exposure_at(*frame).map(|(_, fd)| fd);
        let existing = prior.map_or(&[][..], |fd| fd.strokes.as_slice());
        if add.iter().enumerate().any(|(i, s)| {
            existing
                .iter()
                .chain(&add[..i])
                .any(|p| p.ink_id == s.ink_id)
        }) || remove.iter().enumerate().any(|(i, id)| {
            remove[..i].contains(id) || existing.iter().filter(|s| s.ink_id == *id).count() != 1
        }) {
            return Err("Ambiguous ink edit".into());
        }
        Ok(())
    }

    pub fn apply(&self, doc: &mut AniProject) -> Result<(), String> {
        self.apply_at(doc, self.layer)
    }

    pub(crate) fn apply_at(&self, doc: &mut AniProject, index: usize) -> Result<(), String> {
        let Self {
            frame, add, remove, ..
        } = self;
        let target = doc.layers.get_mut(index).ok_or("Missing ink layer")?;
        self.validate(target)?;
        if !target.keyframes.contains_key(frame) {
            let prior = target.exposure_at(*frame).map(|(_, fd)| fd);
            let inherited = prior.cloned().unwrap_or_default();
            target.start_cell(*frame);
            target.keyframes.insert(*frame, inherited);
        }
        let fd = target.keyframes.get_mut(frame).unwrap();
        fd.timeline_marker = FrameMarkerKind::Legacy;
        if !remove.is_empty() {
            fd.strokes.retain(|s| !remove.contains(&s.ink_id));
        }
        for mark in add {
            let at = fd
                .strokes
                .iter()
                .rposition(|s| s.ink_id < mark.ink_id)
                .map_or(0, |i| i + 1);
            fd.strokes.insert(at, mark.clone());
        }
        doc.total_frames = doc.total_frames.max(*frame);
        Ok(())
    }
}

// Rebase both stacks. Prune across incompatible structural history rather
// than applying a peer's edits to the wrong layer or resurrecting a deletion.
pub fn rebase(
    history: &mut Vec<crate::HistorySnapshot>,
    edits: &[ProjectEdit],
    current: &AniProject,
) {
    let mut discard = 0;
    for (i, snap) in history.iter_mut().enumerate().rev() {
        let doc = std::sync::Arc::make_mut(&mut snap.project);
        if doc.layers.len() != current.layers.len()
            || doc
                .layers
                .iter()
                .zip(&current.layers)
                .any(|(a, b)| a.name != b.name)
            || !crate::project_sync::can_rebase(doc, current, edits)
            || crate::project_sync::apply_edits(doc, edits).is_err()
        {
            discard = i + 1;
            break;
        }
        snap.timeline_length = doc.total_frames;
    }
    history.drain(..discard);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_sync::{apply_edits, diff_projects};
    #[test]
    fn repeated_undo_and_redo_work_before_any_guest_edits() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        let mut mirror = app.project.clone();
        let sync = |doc: &AniProject, mirror: &mut AniProject| {
            let edits = diff_projects(mirror, doc).unwrap();
            assert!(matches!(edits.as_slice(), [ProjectEdit::Ink(_)]));
            apply_edits(mirror, &edits).unwrap();
            assert_eq!(mirror, doc);
        };
        for i in 0..8 {
            app.save_undo_state();
            let mut mark: Stroke = serde_json::from_str("{}").unwrap();
            mark.points.push(crate::project::StrokePoint {
                x: i as f32,
                y: 3.,
                pressure: 1.,
            });
            let marks = &mut app.project.layers[0].keyframes.get_mut(&1).unwrap().strokes;
            identify(marks, std::slice::from_mut(&mut mark));
            marks.push(mark);
            sync(&app.project, &mut mirror);
        }
        for n in (0..8).rev() {
            app.undo();
            sync(&app.project, &mut mirror);
            assert_eq!(mirror.layers[0].keyframes[&1].strokes.len(), n);
        }
        for n in 1..=8 {
            app.redo();
            sync(&app.project, &mut mirror);
            assert_eq!(mirror.layers[0].keyframes[&1].strokes.len(), n);
        }
    }

    #[test]
    fn remote_change_on_another_cel_survives_undo() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.project.layers[0].keyframes.entry(2).or_default();
        app.project.total_frames = 2;
        app.timeline_length = 2;
        app.save_undo_state();
        app.project.layers[0]
            .keyframes
            .get_mut(&1)
            .unwrap()
            .motion_tween = true;
        let before = app.project.clone();
        app.project.layers[0]
            .keyframes
            .get_mut(&2)
            .unwrap()
            .motion_tween = true;
        let edits = diff_projects(&before, &app.project).unwrap();
        rebase(&mut app.undo_stack, &edits, &before);
        app.undo();
        assert!(!app.project.layers[0].keyframes[&1].motion_tween);
        assert!(app.project.layers[0].keyframes[&2].motion_tween);
    }

    #[test]
    fn concurrent_identical_marks_converge_and_undo_exactly_once() {
        let base = AniProject::default();
        let author = |id| {
            let mut p = base.clone();
            let mut stroke: Stroke = serde_json::from_str("{}").unwrap();
            stroke.ink_id = id;
            p.layers[0]
                .keyframes
                .get_mut(&1)
                .unwrap()
                .strokes
                .push(stroke);
            p
        };
        let a = author(2);
        let b = author(1);
        let mut left = a.clone();
        let mut right = b.clone();
        apply_edits(&mut left, &diff_projects(&base, &b).unwrap()).unwrap();
        apply_edits(&mut right, &diff_projects(&base, &a).unwrap()).unwrap();
        assert_eq!(left, right);
        let undo = diff_projects(&a, &base).unwrap();
        apply_edits(&mut right, &undo).unwrap();
        assert_eq!(right, b);
        assert!(apply_edits(&mut right, &undo).is_err());
        assert_eq!(right, b);
    }
}
