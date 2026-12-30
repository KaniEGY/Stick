//! The pointer indicates the first destination column, even when dragging
//! the last cel. Read the complete selection before touching overlapping keys.
use crate::advanced_timeline::{CelAddress as Cell, RelocateMode};
use crate::{
    project::{AniProject, FrameMarkerKind},
    timeline_ops::MAX_TIMELINE_FRAMES as LIMIT,
};

pub(crate) fn destinations(
    selected: &[Cell],
    drop: i64,
    vertical: i32,
) -> Result<Vec<(Cell, Cell)>, &'static str> {
    if selected.is_empty() || selected.len() > 10_000 || !(1..=LIMIT as i64).contains(&drop) {
        return Err("Invalid selection or drop position.");
    }
    let mut cells = selected.to_vec();
    cells.sort_unstable_by_key(|c| (c.frame, c.layer));
    cells.dedup();
    let mut column = drop as usize;
    let mut previous = cells[0].frame;
    cells
        .into_iter()
        .map(|src| {
            if src.frame != previous {
                column += 1;
                previous = src.frame;
            }
            let layer = src
                .layer
                .checked_add_signed(vertical as isize)
                .ok_or("Invalid destination layer.")?;
            if column > LIMIT {
                return Err("Drop exceeds frame limit.");
            }
            Ok((
                src,
                Cell {
                    layer,
                    frame: column,
                },
            ))
        })
        .collect()
}

// Called on a private project draft. Only a successful result is published.
pub(crate) fn insert(
    draft: &mut AniProject,
    selected: &[Cell],
    drop: i64,
    vertical: i32,
    mode: RelocateMode,
) -> Result<Vec<Cell>, &'static str> {
    let moves = destinations(selected, drop, vertical)?;
    let mut payload = Vec::with_capacity(moves.len());
    for &(src, dst) in &moves {
        for c in [src, dst] {
            let l = draft.layers.get(c.layer).ok_or("Layer missing.")?;
            if l.locked || l.is_guide {
                return Err("Layer locked.");
            }
        }
        let l = &draft.layers[src.layer];
        let mut data = l
            .keyframes
            .get(&src.frame)
            .ok_or("Source frame missing.")?
            .clone();
        if mode == RelocateMode::Copy {
            data.timeline_marker = FrameMarkerKind::CopiedPose;
        }
        payload.push((data, l.annotations.get(&src.frame).cloned()));
    }
    let mut reserved =
        std::collections::BTreeMap::<usize, std::collections::BTreeSet<usize>>::new();
    for &(src, dst) in &moves {
        if mode == RelocateMode::Move {
            let l = &mut draft.layers[src.layer];
            l.exposure_end = l.end_frame();
            l.keyframes.remove(&src.frame);
            l.annotations.remove(&src.frame);
        }
        reserved.entry(dst.layer).or_default().insert(dst.frame);
    }
    reserve(draft,reserved)?;
    for ((src, dst), (fd, note)) in moves.iter().zip(payload) {
        let l = &mut draft.layers[dst.layer];
        l.keyframes.insert(dst.frame, fd);
        if let Some(mark) = note {
            l.annotations.insert(dst.frame, mark);
        }
        if mode == RelocateMode::Move {
            draft.layers[src.layer].keyframes.entry(1).or_default();
        }
    }
    Ok(moves.into_iter().map(|(_, dst)| dst).collect())
}

pub(super) type Slots = std::collections::BTreeMap<usize, std::collections::BTreeSet<usize>>;

// The caller owns an unpublished draft and has checked the target layers.
pub(super) fn reserve(draft: &mut AniProject, reserved: Slots) -> Result<(), &'static str> {
    // Slide displaced poses into the next free slots, in their original order.
    // Move labels with poses, including labels on held exposures.
    for (idx, slots) in reserved {
        let l = &mut draft.layers[idx];
        let first = *slots.first().unwrap();
        // A distant drop must not re-expose the last drawing across the gap.
        l.start_cell(first);
        l.exposure_end = l.end_frame().max(*slots.last().unwrap());
        let occupied = l
            .keyframes
            .range(first..)
            .map(|(&f, _)| f)
            .chain(l.annotations.range(first..).map(|(&f, _)| f))
            .collect::<std::collections::BTreeSet<_>>();
        let mut next = first;
        let mut shifts = Vec::new();
        for old in occupied {
            next = next.max(old);
            while slots.contains(&next) {
                next += 1;
            }
            if next > LIMIT {
                return Err("No room for the displaced frames.");
            }
            if next != old {
                shifts.push((old, next));
            }
            next += 1;
        }
        if let Some(&(_, last)) = shifts.last() {
            // Reuse copy-on-write drawings instead of cloning every displaced stroke.
            let mut remaining = shifts.iter().peekable();
            l.keyframes.reindex(|key| {
                while remaining.peek().is_some_and(|s| s.0 < key) { remaining.next(); }
                Some(remaining.peek().filter(|s| s.0 == key).map_or(key, |s| s.1))
            });
            for (old, new) in shifts.into_iter().rev() {
                if let Some(mark) = l.annotations.remove(&old) {
                    l.annotations.insert(new, mark);
                }
            }
            l.exposure_end = l.exposure_end.max(last);
        }
        draft.total_frames = draft.total_frames.max(l.exposure_end);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advanced_timeline::materialize_selected_exposures;
    fn c(frame: usize) -> Cell {
        Cell { layer: 0, frame }
    }
    #[test]
    fn distant_copy_leaves_the_previous_exposure_alone() {
        let mut p = AniProject::default();
        let layer = &mut p.layers[0];
        layer.exposure_end = 1;
        layer.keyframes.entry(1).or_default().media_items.push(serde_json::from_str("{}").unwrap());
        insert(&mut p, &[c(1)], 9, 0, RelocateMode::Copy).unwrap();
        let layer = &p.layers[0];
        assert!(layer.exposure_at(8).unwrap().1.media_items.is_empty());
        assert_eq!(layer.keyframes[&9].media_items.len(), 1);
    }
    #[test]
    fn packed_drop_pushes_existing_poses_and_preserves_marks() {
        let mut p = AniProject::default();
        p.layers.push(p.layers[0].clone());
        let untouched = p.layers[1].clone();
        p.total_frames = 10;
        let l = &mut p.layers[0];
        l.exposure_end = 10;
        for i in [1, 3, 6, 7, 8] {
            l.keyframes.entry(i).or_default().label = i.to_string();
        }
        l.annotations
            .insert(6, crate::frame_tags::Palette::default().motion_mark(true));
        let sel = [c(3), c(1), c(4)];
        materialize_selected_exposures(&mut p, &sel, true).unwrap();
        assert_eq!(
            insert(&mut p, &sel, 6, 0, RelocateMode::Move).unwrap(),
            [c(6), c(7), c(8)]
        );
        let l = &p.layers[0];
        assert_eq!(
            [6, 7, 8, 9, 10, 11].map(|k| l.keyframes[&k].label.as_str()),
            ["1", "3", "3", "6", "7", "8"]
        );
        assert!(l.annotations.contains_key(&9));
        assert_eq!(untouched, p.layers[1]);
        assert_eq!(p.total_frames, 11);
        assert!(destinations(&sel, LIMIT as i64, 0).is_err());
        p.layers[1].locked = true;
        assert!(insert(&mut p, &[c(6), c(7)], 1, 1, RelocateMode::Copy).is_err());
    }
}
