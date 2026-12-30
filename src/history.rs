//! Keep up to 100 steps. When individual drawings are very large, expire
//! the oldest steps first instead of exhausting memory. The estimate covers
//! retained artwork, not the live project, allocator overhead or renderer.
use crate::{AniProject, FrameData, HistorySnapshot, Stroke};
use std::{collections::HashSet, mem::size_of, ptr};

const STEPS: usize = 100;
const RETAINED_BYTES: usize = 384 * 1024 * 1024;

fn storage<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

fn ink(strokes: &Vec<Stroke>) -> usize {
    storage(strokes)
        + strokes
            .iter()
            .map(|s| storage(&s.points) + s.brush_texture_id.as_ref().map_or(0, String::capacity))
            .sum::<usize>()
}

pub(crate) fn cel(f: &FrameData) -> usize {
    size_of::<FrameData>()
        + f.label.capacity()
        + ink(&f.strokes)
        + storage(&f.media_items)
        + f.media_items
            .iter()
            .map(|i| i.path.capacity())
            .sum::<usize>()
        + storage(&f.text_items)
        + f.text_items
            .iter()
            .map(|i| i.content.capacity())
            .sum::<usize>()
        + storage(&f.symbol_instances)
        + f.symbol_instances
            .iter()
            .map(|i| i.symbol_name.capacity())
            .sum::<usize>()
}

// Count a shared cel only when it disappears from the next snapshot. Most
// layers have identical maps, so skip them without visiting individual keys.
fn retained(old: &AniProject, next: &AniProject) -> usize {
    let mut bytes = storage(&old.layers);
    for track in &old.audio_tracks {
        bytes += storage(&track.waveform_peaks);
    }
    for sym in old.library_symbols.values() {
        bytes += ink(&sym.strokes) + sym.nested_keyframes.values().map(ink).sum::<usize>();
    }
    for (index, layer) in old.layers.iter().enumerate() {
        let keys = &layer.keyframes;
        let newer = next.layers.get(index).map(|l| &l.keyframes);
        if newer.is_some_and(|n| ptr::eq(keys.by_number(), n.by_number())) {
            continue;
        }
        bytes += keys.len() * 32;
        // Reindexing a timeline preserves the drawings even if key numbers change.
        let mut shifted = None;
        for (i, data) in keys {
            if let Some(n) = newer {
                if n.get(i).is_some_and(|f| ptr::eq(data, f)) {
                    continue;
                }
                if n.get(i).is_none() || keys.len() != n.len() || shifted.is_some() {
                    let refs = shifted.get_or_insert_with(|| {
                        n.values().map(ptr::from_ref).collect::<HashSet<_>>()
                    });
                    if refs.contains(&ptr::from_ref(data)) {
                        continue;
                    }
                }
            }
            bytes += cel(data);
        }
    }
    bytes
}

pub(crate) fn push(stack: &mut Vec<HistorySnapshot>, entry: HistorySnapshot) {
    push_with_budget(stack, entry, RETAINED_BYTES);
}

fn push_with_budget(stack: &mut Vec<HistorySnapshot>, mut entry: HistorySnapshot, budget: usize) {
    if let Some(prior) = stack.last_mut() {
        prior.retained_bytes = retained(&prior.project, &entry.project);
    }
    // The newest entry must remain undoable, even for a single oversized edit.
    entry.retained_bytes = 0;
    stack.push(entry);
    let mut available = budget;
    let mut keep = 0;
    for item in stack.iter().rev().take(STEPS) {
        let Some(rest) = available.checked_sub(item.retained_bytes) else {
            break;
        };
        available = rest;
        keep += 1;
    }
    stack.drain(..stack.len() - keep);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_hundred_edits_roundtrip_with_the_other_track_intact() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.config.sound_effects_enabled = false;
        app.project.layers.push(app.project.layers[0].clone());
        let initial = app.project.clone();
        for i in 1..=100 {
            app.save_undo_state();
            app.project.layers[0].keyframes.entry(1).or_default().label=format!("test-{i}");
        }
        let edited=app.project.clone();
        for _ in 0..100 { app.undo(); }
        assert_eq!(app.project,initial);
        for _ in 0..100 { app.redo(); }
        assert_eq!(app.project,edited);
        assert_eq!(app.project.layers[1],initial.layers[1]);
    }
    #[test]
    fn shared_frames_do_not_consume_the_artwork_budget_twice() {
        let mut app = crate::StickApp::new(&egui::Context::default());
        app.project.layers[0].keyframes.entry(2).or_default().label = "A".repeat(50_000);
        let mut stack = vec![];
        for _ in 0..105 {
            push_with_budget(&mut stack, app.take_snapshot(), 1024 * 1024);
        }
        assert_eq!(stack.len(), 100);
        app.project.layers[0]
            .keyframes
            .entry(2)
            .or_default()
            .label
            .clear();
        push_with_budget(&mut stack, app.take_snapshot(), 4096);
        assert_eq!(stack.len(), 1);
        assert!(stack[0].project.layers[0].keyframes[&2].label.is_empty());
    }
}
