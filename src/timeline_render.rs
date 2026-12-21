//! Sparse exposure schedule shared by video and GIF encoders.
use crate::project::{AniProject, TweenMode};
use std::collections::BTreeMap;

/// A span ends at a keyframe on any visible layer. Count overlapping moving
/// exposures, so a short animated section doesn't disable reuse for a film.
pub fn runs(project: &AniProject) -> Vec<(usize, usize)> {
    let total = project.total_frames.max(1);
    let end = total.saturating_add(1);
    let mut boundaries = BTreeMap::<usize, i32>::from([(1, 0), (end, 0)]);
    for layer in project
        .layers
        .iter()
        .filter(|l| l.visible && !l.is_guide && (!l.opacity.is_finite() || l.opacity > 0.))
    {
        // A static last pose stops even if no other layer has a key there.
        let end = layer.end_frame().min(total).saturating_add(1);
        boundaries.entry(end).or_default();
        let mut keys = layer.keyframes.range(1..end).peekable();
        while let Some((&start, cel)) = keys.next() {
            let next = keys.peek().map(|&(&k, _)| k);
            let tween = next.is_some() && (cel.motion_tween || cel.tween_mode != TweenMode::None);
            let moving = tween
                || cel.strokes.iter().any(crate::wiggle::active)
                || cel
                    .symbol_instances
                    .iter()
                    .filter_map(|instance| project.library_symbols.get(&instance.symbol_name))
                    .any(|s| {
                        !s.nested_keyframes.is_empty()
                            || s.strokes.iter().any(crate::wiggle::active)
                    });
            *boundaries.entry(start).or_default() += i32::from(moving);
            if moving {
                *boundaries.entry(next.unwrap_or(end).min(end)).or_default() -= 1;
            }
        }
    }
    let mut runs = Vec::new();
    let mut active = 0;
    let mut start = 1;
    for (until, delta) in boundaries {
        if active > 0 {
            runs.extend((start..until).map(|frame| (frame, 1)));
        } else if until > start {
            runs.push((start, until - start));
        }
        active += delta;
        start = until;
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transparent_animation_does_not_force_repainting_a_held_background() {
        let mut p = AniProject {
            total_frames: 20000,
            ..Default::default()
        };
        p.layers[0].exposure_end = 20000;
        let mut hidden = p.layers[0].clone();
        hidden.opacity = 0.;
        hidden.keyframes.entry(1).or_default().motion_tween = true;
        hidden.keyframes.entry(19999).or_default();
        p.layers.push(hidden);
        assert_eq!(runs(&p), vec![(1, 20000)]);
        p.layers[1].opacity = 0.5;
        assert_eq!(runs(&p).len(), 19999);
    }

    #[test]
    fn overlapping_animation_tracks_stop_at_their_own_boundaries() {
        let mut p = AniProject::default();
        p.total_frames = 20000;
        p.layers[0].exposure_end = 20000;
        p.layers.push(p.layers[0].clone());
        for (i, a, b) in [(0, 500, 503), (1, 502, 505)] {
            let layer = &mut p.layers[i];
            layer.keyframes.entry(a).or_default().motion_tween = true;
            layer.keyframes.entry(b).or_default();
        }
        let spans = runs(&p);
        assert_eq!(
            spans,
            vec![
                (1, 499),
                (500, 1),
                (501, 1),
                (502, 1),
                (503, 1),
                (504, 1),
                (505, 19496)
            ]
        );
        assert_eq!(spans.iter().map(|s| s.1).sum::<usize>(), p.total_frames);
        p.layers[1].visible = false;
        assert_eq!(runs(&p).last(), Some(&(503, 19498)));
    }
}
