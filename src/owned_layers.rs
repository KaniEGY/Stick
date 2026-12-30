//! Layer identities survive insertion and sorting. The authenticated peer id,
//! never the packet, determines which part of the stack may be changed.
use crate::{
    project_sync::{self, ProjectEdit},
    AniProject, Layer,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub fn owner(key: u64) -> u64 {
    (key >> 32).saturating_sub(1)
}
pub fn protected(p: &AniProject) -> bool {
    p.layers.first().is_some_and(|l| l.room_key != 0)
}
pub fn order(p: &AniProject) -> Vec<u64> {
    p.layers.iter().map(|l| l.room_key).collect()
}
pub fn assign(p: &mut AniProject, user: u64) {
    // The high 32 bits store user + 1. A pending join uses u64::MAX.
    // Wait for an assigned identity instead of overflowing into host space.
    if user >= u64::from(u32::MAX) {
        return;
    }
    let mut used: HashSet<_> = order(p).into_iter().collect();
    for l in &mut p.layers {
        if l.room_key != 0 {
            continue;
        }
        let mut bytes = [0; 4];
        let _ = getrandom::getrandom(&mut bytes);
        let mut n = u32::from_le_bytes(bytes);
        loop {
            let k = ((user + 1) << 32) | n as u64;
            if used.insert(k) {
                l.room_key = k;
                break;
            }
            n = n.wrapping_add(1);
        }
    }
}
pub fn start(p: &mut AniProject) {
    for l in &mut p.layers {
        l.room_key = 0;
    }
    assign(p, 0);
}
// Swapping the two owner prefixes is bijective, including when both
// artists happened to generate the same low 32 bits.
pub fn swap_host(p: &mut AniProject, successor: u64) {
    if !protected(p) { return; }
    for layer in &mut p.layers {
        let new_owner = match owner(layer.room_key) {
            0 => successor,
            n if n == successor => 0,
            _ => continue,
        };
        layer.room_key = ((new_owner + 1) << 32) | (layer.room_key & u32::MAX as u64);
    }
}

pub fn promote(p: &mut AniProject, successor: u64) {
    if !protected(p) {
        return;
    }
    for l in &mut p.layers {
        if owner(l.room_key) == successor {
            l.room_key = 0;
        }
    }
    assign(p, 0);
}

pub(crate) fn clear_media_paths(l: &mut Layer) {
    let paths: Vec<_> = l.keyframes.iter()
        .filter(|(_, f)| f.media_items.iter().any(|m| !m.path.is_empty()))
        .map(|(&key, _)| key).collect();
    for key in paths {
        if let Some(f) = l.keyframes.get_mut(&key) {
            for m in &mut f.media_items { m.path.clear(); }
        }
    }
}

fn clean(mut l: Layer) -> Layer {
    clear_media_paths(&mut l);
    l.xp_first_paint_rewarded = false;
    l
}
fn isolated(l: Layer) -> AniProject {
    AniProject {
        layers: vec![l],
        ..Default::default()
    }
}
fn shared(p: &AniProject) -> AniProject {
    let mut doc = AniProject {
        width: p.width,
        height: p.height,
        background_color: p.background_color,
        background_transparent: p.background_transparent,
        fps: p.fps,
        library_symbols: p.library_symbols.clone(),
        audio_tracks: p.audio_tracks.clone(),
        ..Default::default()
    };
    for a in &mut doc.audio_tracks {
        a.file_path.clear();
    }
    doc
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Delta {
    // Layout is omitted for ordinary strokes, frame and layer edits.
    pub layout: Option<(Vec<u64>, Vec<u64>)>,
    created: Vec<Layer>,
    edits: Vec<(u64, Vec<ProjectEdit>)>,
    globals: Vec<ProjectEdit>,
    duration: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hold: Option<Hold>,
}

// A single exposure can move hundreds of authored cels. Keep the editor
// operation instead of serializing the points in every shifted drawing.
#[derive(Serialize, Deserialize, Debug, Clone)]
struct Hold {
    key: u64,
    after: usize,
    previous_end: usize,
}

impl Hold {
    fn detect(old: &AniProject, new: &AniProject, user: u64) -> Option<Self> {
        if old.layers.len() != new.layers.len() { return None; }
        let (index, (a, b)) = old.layers.iter().zip(&new.layers).enumerate()
            .find(|(_, (a, b))| a.exposure_end != b.exposure_end)?;
        let end = a.end_frame();
        if end.checked_add(1)? != b.exposure_end || owner(a.room_key) != user
            || a.keyframes.len() != b.keyframes.len() || a.annotations.len() != b.annotations.len() {
            return None;
        }
        let first_moved = a.keyframes.keys().zip(b.keyframes.keys())
            .chain(a.annotations.keys().zip(b.annotations.keys()))
            .filter_map(|(&from, &to)| (from != to).then_some(from)).min();
        let after = match first_moved {
            Some(i) => i.checked_sub(1)?,
            None => end,
        };
        let edit = Self { key: a.room_key, after, previous_end: end };
        // Multiple edits in the same UI pass must never be silently dropped.
        let mut replay = old.clone();
        edit.apply_at(&mut replay, index, user).ok()?;
        (&replay == new).then_some(edit)
    }

    fn apply_at(&self, p: &mut AniProject, index: usize, user: u64) -> Result<(), String> {
        let layer = p.layers.get(index).ok_or("Missing room layer")?;
        if self.key >> 32 == 0 || owner(self.key) != user || layer.room_key != self.key
            || self.previous_end != layer.end_frame() || !(1..=self.previous_end).contains(&self.after) {
            return Err("Stale or invalid exposure".into());
        }
        crate::timeline_ops::apply_frame_edit(p, index, self.after, crate::timeline_ops::FrameAction::ExtendHold)?;
        p.total_frames = p.content_end();
        Ok(())
    }
}

fn check_order(base: &[u64], next: &[u64], user: u64, reorder: bool) -> Result<(), String> {
    let valid = |v: &[u64]| {
        !v.is_empty()
            && v.len() <= 256
            && v.iter().all(|k| k >> 32 > 0)
            && v.iter().collect::<HashSet<_>>().len() == v.len()
    };
    if !valid(base) || !valid(next) {
        return Err("Invalid layer IDs".into());
    }
    let other = |k: &&u64| owner(**k) != user;
    if base.iter().filter(other).ne(next.iter().filter(other)) {
        return Err("Another artist owns this layer".into());
    }
    if !reorder
        && (base
            .iter()
            .filter(|k| next.contains(k))
            .ne(next.iter().filter(|k| base.contains(k)))
            || next
                .iter()
                .skip_while(|k| base.contains(k))
                .any(|k| base.contains(k)))
    {
        return Err("Reordering disabled by host".into());
    }
    Ok(())
}
impl Delta {
    pub fn between(
        old: &AniProject,
        new: &AniProject,
        user: u64,
        reorder: bool,
    ) -> Result<Option<Self>, String> {
        if let Some(hold) = Hold::detect(old, new, user) {
            return Ok(Some(Self { hold: Some(hold), ..Self::default() }));
        }
        Self::between_legacy(old, new, user, reorder)
    }

    pub(crate) fn compact_hold(&self) -> bool {
        self.hold.is_some()
    }

    pub(crate) fn between_legacy(
        old: &AniProject,
        new: &AniProject,
        user: u64,
        reorder: bool,
    ) -> Result<Option<Self>, String> {
        let mut d = Self::default();
        let a = order(old);
        let b = order(new);
        if a != b {
            check_order(&a, &b, user, reorder)?;
            d.layout = Some((a, b));
        }
        for layer in &new.layers {
            let key = layer.room_key;
            let Some(before) = old.layers.iter().find(|l| l.room_key == key) else {
                if owner(key) != user {
                    return Err("Invalid layer owner".into());
                }
                d.created.push(clean(layer.clone()));
                continue;
            };
            if layer == before {
                continue;
            }
            if owner(key) == user {
                if let Some(ink) = crate::online_ink::Change::tail(before, layer) {
                    d.edits.push((key, vec![ProjectEdit::Ink(ink)]));
                    continue;
                }
            }
            let mut prior = before.clone();
            prior.visible = layer.visible;
            if prior == *layer {
                continue;
            }
            if owner(key) != user {
                return Err("Another artist owns this layer".into());
            }
            let mut from = isolated(clean(prior));
            let mut to = isolated(clean(layer.clone()));
            from.total_frames = new.total_frames;
            to.total_frames = new.total_frames;
            let ops = if let Some(delta) = crate::online_ink::Change::between(&from, &to) {
                vec![ProjectEdit::Ink(delta)]
            } else {
                project_sync::structural_diff(&from, &to)?
            };
            if !ops.is_empty() {
                d.edits.push((key, ops));
            }
        }
        if new.total_frames != old.total_frames {
            d.duration = new.total_frames;
        }
        if new.width != old.width
            || new.height != old.height
            || new.fps != old.fps
            || new.background_color != old.background_color
            || new.background_transparent != old.background_transparent
            || new.audio_tracks != old.audio_tracks
            || new.library_symbols != old.library_symbols
        {
            if user != 0 {
                return Err("Only the host can change project settings".into());
            }
            d.globals = project_sync::structural_diff(&shared(old), &shared(new))?;
        }
        if d.layout.is_none() && d.edits.is_empty() && d.duration == 0 && d.globals.is_empty() {
            return Ok(None);
        }
        Ok(Some(d))
    }

    pub(crate) fn single_ink(&self) -> Option<(u64, &crate::online_ink::Change)> {
        if self.layout.is_some() || !self.created.is_empty() || !self.globals.is_empty() || self.hold.is_some() {
            return None;
        }
        let [(key, ops)] = self.edits.as_slice() else {
            return None;
        };
        let [ProjectEdit::Ink(change)] = ops.as_slice() else {
            return None;
        };
        (change.layer == 0).then_some((*key, change))
    }

    // Validate and prepare every mutation before touching the live document.
    pub fn apply(&self, p: &mut AniProject, user: u64, reorder: bool) -> Result<(), String> {
        if self.duration > 20000 || self.edits.len() > 256 || self.created.len() > 256 {
            return Err("Invalid room edit".into());
        }
        if let Some(hold) = &self.hold {
            if self.duration != 0 || self.layout.is_some() || !self.created.is_empty()
                || !self.edits.is_empty() || !self.globals.is_empty() {
                return Err("Mixed exposure edit".into());
            }
            let index = p.layers.iter().position(|l| l.room_key == hold.key)
                .ok_or("Missing room layer")?;
            return hold.apply_at(p, index, user);
        }
        if let Some((key, change)) = self.single_ink() {
            if owner(key) != user {
                return Err("Another artist owns this layer".into());
            }
            let index = p
                .layers
                .iter()
                .position(|l| l.room_key == key)
                .ok_or("Missing room layer")?;
            // apply_at validates the entire operation before the first write.
            change.apply_at(p, index)?;
            p.total_frames = p
                .content_end()
                .min(crate::timeline_ops::MAX_TIMELINE_FRAMES);
            return Ok(());
        }
        let mut removed = HashSet::new();
        if let Some((base, next)) = &self.layout {
            check_order(base, next, user, reorder)?;
            let current = order(p);
            removed.extend(base.iter().filter(|k| !next.contains(k)).copied());
            let additions: HashSet<_> =
                next.iter().filter(|k| !base.contains(k)).copied().collect();
            if additions.len() != self.created.len()
                || additions != self.created.iter().map(|l| l.room_key).collect()
                || additions
                    .iter()
                    .any(|k| current.contains(k) || owner(*k) != user)
                || removed.iter().any(|k| !current.contains(k))
                || current.len() + additions.len() - removed.len() > 256
                || current.len() + additions.len() == removed.len()
            {
                return Err("Stale room layout".into());
            }
        } else if !self.created.is_empty() {
            return Err("Missing room layout".into());
        }
        for l in &self.created {
            if !(1..=20000).contains(&l.exposure_end)
                || l.keyframes
                    .keys()
                    .chain(l.annotations.keys())
                    .any(|k| !(1..=20000).contains(k))
                || l.keyframes
                    .values()
                    .any(|f| f.media_items.iter().any(|m| !m.path.is_empty()))
            {
                return Err("Invalid new layer".into());
            }
        }
        let mut changed = Vec::new();
        let mut seen = HashSet::new();
        for (key, ops) in &self.edits {
            if owner(*key) != user || !seen.insert(*key) || removed.contains(key) {
                return Err("Another artist owns this layer".into());
            }
            let index = p
                .layers
                .iter()
                .position(|l| l.room_key == *key)
                .ok_or("Missing room layer")?;
            let mut doc = isolated(p.layers[index].clone());
            project_sync::apply_edits(&mut doc, ops)?;
            if doc.layers.len() != 1
                || doc.layers[0].room_key != *key
                || !(1..=20000).contains(&doc.layers[0].exposure_end)
                || doc.layers[0]
                    .annotations
                    .keys()
                    .any(|n| !(1..=20000).contains(n))
            {
                return Err("Invalid layer edit".into());
            }
            doc.layers[0].visible = p.layers[index].visible;
            changed.push((index, doc.layers.remove(0)));
        }
        if !self.globals.is_empty() {
            if user != 0 {
                return Err("Host only".into());
            }
            let mut doc = shared(p);
            project_sync::apply_edits(&mut doc, &self.globals)?;
            p.width = doc.width;
            p.height = doc.height;
            p.fps = doc.fps;
            p.background_color = doc.background_color;
            p.background_transparent = doc.background_transparent;
            if doc.audio_tracks != shared(p).audio_tracks {
                p.audio_tracks = doc.audio_tracks;
            }
            p.library_symbols = doc.library_symbols;
        }
        for (i, layer) in changed {
            p.layers[i] = layer;
        }
        if let Some((_, next)) = &self.layout {
            p.layers.retain(|l| !removed.contains(&l.room_key));
            p.layers.extend(self.created.clone());
            // Move only the sender's layers. Preserve concurrent foreign changes.
            if reorder {
                place(&mut p.layers, next, user);
            }
        }
        // Derive playback length from the merged layers, never from the
        // sender's possibly stale view of another artist's duration.
        if self.duration > 0
            || self.layout.is_some()
            || !self.edits.is_empty()
            || !self.globals.is_empty()
        {
            p.total_frames = p
                .content_end()
                .min(crate::timeline_ops::MAX_TIMELINE_FRAMES);
        }
        Ok(())
    }
}

fn place(layers: &mut Vec<Layer>, next: &[u64], user: u64) {
    let mut anchor = None;
    for &key in next.iter().rev() {
        let Some(i) = layers.iter().position(|l| l.room_key == key) else {
            continue;
        };
        if owner(key) == user {
            let layer = layers.remove(i);
            let at = layers
                .iter()
                .position(|l| Some(l.room_key) == anchor)
                .unwrap_or(layers.len());
            layers.insert(at, layer);
        }
        anchor = Some(key);
    }
}
pub fn align(p: &mut AniProject, keys: &[u64]) {
    if keys.len() > 256 {
        return;
    }
    // Keep optimistic, not-yet-acknowledged additions in their current slots.
    let mut slots = p
        .layers
        .iter()
        .enumerate()
        .filter(|(_, l)| keys.contains(&l.room_key))
        .map(|(i, _)| i)
        .collect::<Vec<_>>()
        .into_iter();
    for key in keys {
        if let Some(i) = p.layers.iter().position(|l| l.room_key == *key) {
            if let Some(target) = slots.next() {
                p.layers.swap(i, target);
            }
        }
    }
}

// Rebuild only the local artist's past state on demand, without replaying each
// incoming stroke through up to 100 deep undo snapshots.
pub fn personal(current: &AniProject, past: &mut AniProject, user: u64, reorder: bool) {
    let keys = order(past);
    let mut mine: Vec<_> = std::mem::take(&mut past.layers)
        .into_iter()
        .filter(|l| owner(l.room_key) == user)
        .collect();
    past.layers = current
        .layers
        .iter()
        .filter(|l| owner(l.room_key) != user)
        .cloned()
        .collect();
    past.layers.append(&mut mine);
    if reorder {
        place(&mut past.layers, &keys, user);
    } else {
        align(past, &order(current));
    }
    if user != 0 {
        let layers = std::mem::take(&mut past.layers);
        *past = current.clone();
        past.layers = layers;
    }
    past.onion_skin = current.onion_skin.clone();
    past.total_frames = past.content_end();
}

impl crate::StickApp {
    pub fn owns(&self, index: usize) -> bool {
        self.online_session.as_ref().is_none_or(|s| {
            s.can_draw()
                && self
                    .project
                    .layers
                    .get(index)
                    .is_some_and(|l| l.room_key == 0 || owner(l.room_key) == s.member_id())
        })
    }
    pub fn personal_layer_on_join(&mut self) {
        let Some(s) = self.online_session.as_ref() else {
            return;
        };
        if self.extras.joined
            || s.is_host
            || !s.can_draw()
            || !protected(&self.project)
            || s.member_id() == u64::MAX
            || self.workspace_mode == crate::WorkspaceMode::OnlineLobby
        {
            return;
        }
        let user = s.member_id();
        self.extras.joined = true;
        if let Some(index) = self
            .project
            .layers
            .iter()
            .position(|l| owner(l.room_key) == user)
        {
            self.active_layer_idx = index;
        } else if self.project.layers.len() < 256 {
            let mut layer = AniProject::default().layers.remove(0);
            layer.name = format!("{} • 1", self.room_artist().0);
            self.active_layer_idx = if s.can_reorder() {
                0
            } else {
                self.project.layers.len()
            };
            self.project.layers.insert(self.active_layer_idx, layer);
            assign(&mut self.project, user);
        }
    }
    pub fn remap_layers(&mut self, active: Option<u64>, changed: bool) {
        if changed {
            if let Some(i) = self
                .project
                .layers
                .iter()
                .position(|l| Some(l.room_key) == active)
            {
                self.active_layer_idx = i;
                if let Some(context) = &mut self.pixel_selection_context {
                    context.0 = i;
                }
            } else {
                self.active_layer_idx = (0..self.project.layers.len())
                    .find(|&i| self.owns(i))
                    .unwrap_or(0);
                self.current_stroke = None;
                self.clear_cel_selection();
            }
            self.advanced_selected_cels.clear();
            self.timeline_cel_drag = None;
            self.pending_delete_layer = None;
            self.layer_rename_index = None;
            self.layer_settings_window = None;
            self.layer_effect_window = None;
            self.layer_preview_cache.clear();
        }
        // Respect a deliberate preview beyond the last cell and never move
        // the artist's pen mid-stroke when a peer shortens their track.
        let length = self.project.total_frames.max(1);
        if length < self.timeline_length
            && self.current_frame <= self.timeline_length
            && self.current_frame > length
            && self.current_stroke.is_none()
            && !self.canvas_primary_capture
        {
            self.current_frame = length;
            self.clear_cel_selection();
        }
        self.loop_start_frame = self.loop_start_frame.clamp(1, length);
        self.loop_end_frame = if !self.loop_enabled && self.loop_end_frame == self.timeline_length {
            length
        } else {
            self.loop_end_frame.clamp(self.loop_start_frame, length)
        };
        self.timeline_length = length;
        self.canvas_width_edit = self.project.width;
        self.canvas_height_edit = self.project.height;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn new_layer(p: &mut AniProject, user: u64) {
        p.layers.insert(0, AniProject::default().layers.remove(0));
        assign(p, user);
    }
    #[test]
    fn room_hold_moves_only_owned_keys_and_marks_and_rejects_stale_or_mixed_edits() {
        let mut base = AniProject::default();
        start(&mut base);
        new_layer(&mut base, 7);
        base.layers[0].annotations.insert(3, crate::frame_tags::Palette::default().motion_mark(true));
        for n in (5..=499).step_by(2) {
            base.layers[0].keyframes.entry(n).or_default().label = format!("Pose {n}");
        }
        base.layers[0].exposure_end = 500;
        base.layers[1].exposure_end = 600;
        base.total_frames = 600;
        let mut next = base.clone();
        crate::timeline_ops::apply_frame_edit(&mut next, 0, 1,
            crate::timeline_ops::FrameAction::ExtendHold).unwrap();
        let edit = Delta::between(&base, &next, 7, false).unwrap().unwrap();
        assert!(edit.compact_hold());
        let bytes = serde_json::to_vec(&edit).unwrap();
        assert!(bytes.len() < 200);
        let mut copy: Delta = serde_json::from_slice(&bytes).unwrap();
        let mut peer = base.clone();
        assert!(copy.apply(&mut peer, 5, true).is_err());
        copy.duration = 42;
        assert!(copy.apply(&mut peer, 7, false).is_err());
        assert_eq!(peer, base);
        peer.layers[0].locked = true;
        assert!(edit.apply(&mut peer, 7, false).is_err());
        peer.layers[0].locked = false;
        assert_eq!(peer, base);
        edit.apply(&mut peer, 7, false).unwrap();
        assert_eq!(peer, next);
        assert!(edit.apply(&mut peer, 7, false).is_err());
        assert_eq!(peer, next);
        assert!(peer.layers[0].annotations.contains_key(&4));
        assert_eq!(peer.layers[1], base.layers[1]);
        let legacy = Delta::between_legacy(&base, &next, 7, false).unwrap().unwrap();
        assert!(serde_json::to_value(&legacy).unwrap().get("hold").is_none());
        let mut peer = base.clone();
        legacy.apply(&mut peer, 7, false).unwrap();
        assert_eq!(peer, next);
        next.layers[0].name.push('!');
        let combined = Delta::between(&base, &next, 7, false).unwrap().unwrap();
        assert!(!combined.compact_hold());
        combined.apply(&mut base, 7, false).unwrap();
        assert_eq!(base, next);
    }

    #[test]
    fn layer_identity_waits_for_a_valid_room_member() {
        let mut doc = AniProject::default();
        for user in [u64::MAX, u64::from(u32::MAX), 1 << 32] {
            assign(&mut doc, user);
            assert!(!protected(&doc));
        }
        assign(&mut doc, 2);
        assert_eq!(owner(doc.layers[0].room_key), 2);
    }

    #[test]
    fn single_ink_keeps_the_other_frames_and_validates_the_owner() {
        let mut base = AniProject::default();
        start(&mut base);
        new_layer(&mut base, 7);
        base.layers[0].keyframes.entry(6).or_default().label = "other".into();
        base.total_frames = 6;
        let mut next = base.clone();
        let mut stroke: crate::project::Stroke = serde_json::from_str("{}").unwrap();
        stroke.ink_id = 77;
        next.layers[0]
            .keyframes
            .entry(1)
            .or_default()
            .strokes
            .push(stroke);
        let edit = Delta::between(&base, &next, 7, true).unwrap().unwrap();
        assert!(edit.single_ink().is_some());
        let mut peer = base.clone();
        let label = peer.layers[0].keyframes[&6].label.as_ptr();
        assert!(edit.apply(&mut peer, 5, true).is_err());
        assert_eq!(peer, base);
        edit.apply(&mut peer, 7, true).unwrap();
        assert_eq!(peer, next);
        assert!(edit.apply(&mut peer, 7, true).is_err());
        assert_eq!(peer, next);
        assert_eq!(peer.layers[0].keyframes[&6].label.as_ptr(), label);
        Delta::between(&next, &base, 7, true)
            .unwrap()
            .unwrap()
            .apply(&mut peer, 7, true)
            .unwrap();
        assert_eq!(peer, base);
        next.layers[0].keyframes.entry(6).or_default().label = "changed".into();
        let batch = Delta::between(&base, &next, 7, true).unwrap().unwrap();
        assert!(batch.single_ink().is_none());
        batch.apply(&mut peer, 7, true).unwrap();
        assert_eq!(peer, next);
    }

    #[test]
    fn shortening_a_peer_track_clamps_transport_but_does_not_move_the_pen() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.timeline_length = 40;
        app.current_frame = 36;
        app.loop_start_frame = 30;
        app.loop_end_frame = 40;
        app.project.total_frames = 12;
        app.remap_layers(None, false);
        assert_eq!(
            (app.current_frame, app.loop_start_frame, app.loop_end_frame),
            (12, 12, 12)
        );
        app.current_stroke = Some(serde_json::from_str("{}").unwrap());
        app.project.total_frames = 3;
        app.remap_layers(None, false);
        assert_eq!(app.current_frame, 12);
        assert!(app.current_stroke.is_some());
    }

    #[test]
    fn stable_key_survives_concurrent_additions_and_personal_undo() {
        let mut original = AniProject::default();
        start(&mut original);
        new_layer(&mut original, 3);
        let mut mine = original.clone();
        mine.layers[0].name = "own".into();
        mine.layers[0].keyframes.entry(6).or_default().label = "pose".into();
        mine.total_frames = 6;
        let change = Delta::between(&original, &mine, 3, true).unwrap().unwrap();
        let mut host = original.clone();
        new_layer(&mut host, 4);
        host.layers[0].name = "other".into();
        change.apply(&mut host, 3, true).unwrap();
        assert_eq!(host.layers[1].name, "own");
        assert_eq!(host.layers[1].keyframes[&6].label, "pose");
        assert_eq!(host.total_frames, 6);
        let mut past = original;
        personal(&host, &mut past, 3, true);
        assert_eq!(past.layers.len(), 3);
        assert_eq!(past.layers[0].name, "other");
        assert!(!past.layers[1].keyframes.contains_key(&6));
        assert_eq!(past.layers[2], host.layers[2]);
    }

    #[test]
    fn rejects_foreign_edit_order_and_delete_atomically() {
        let mut original = AniProject::default();
        start(&mut original);
        new_layer(&mut original, 1);
        let mut host = original.clone();
        let mut change = original.clone();
        change.layers[0].name = "altered".into();
        let forged = Delta::between(&original, &change, 1, true)
            .unwrap()
            .unwrap();
        assert!(forged.apply(&mut host, 2, true).is_err());
        change = original.clone();
        change.layers.swap(0, 1);
        let movement = Delta::between(&original, &change, 1, true)
            .unwrap()
            .unwrap();
        assert!(movement.apply(&mut host, 1, false).is_err());
        change = original.clone();
        change.layers.remove(0);
        let deletion = Delta::between(&original, &change, 1, true)
            .unwrap()
            .unwrap();
        assert!(deletion.apply(&mut host, 2, true).is_err());
        assert_eq!(original, host);
        movement.apply(&mut host, 1, true).unwrap();
        assert_eq!(host.layers[1], original.layers[0]);
    }
    #[test]
    fn local_preferences_do_not_generate_packets() {
        let mut p = AniProject::default();
        start(&mut p);
        let mut view = p.clone();
        view.onion_skin.enabled = !view.onion_skin.enabled;
        view.xp_credited_frames.push(2);
        view.layers[0].visible = false;
        assert!(Delta::between(&p, &view, 4, true).unwrap().is_none());
    }
}
