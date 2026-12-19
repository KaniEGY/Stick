//! One-based navigation and viewport math for the animation dock.
use std::ops::Range;

/// Find both neighbors in one pass over the active layer's unordered keys.
/// Blank keys count. Held exposures and the uncommitted ruler tail do not.
pub fn neighbors(
    keys: impl IntoIterator<Item = usize>,
    current: usize,
    length: usize,
) -> (Option<usize>, Option<usize>) {
    let mut prev = None;
    let mut next = None;
    for f in keys {
        if f == 0 || f > length { continue; }
        if f < current && prev.is_none_or(|p| f > p) { prev = Some(f); }
        if f > current && next.is_none_or(|n| f < n) { next = Some(f); }
    }
    (prev, next)
}

pub fn centered_offset(frame: usize, columns: usize, cell: f32, gutter: f32, viewport: f32) -> f32 {
    let end = (gutter + columns as f32 * cell - viewport).max(0.0);
    let center = gutter + (frame.saturating_sub(1) as f32 + 0.5) * cell;
    (center - viewport * 0.5).clamp(0.0, end)
}

/// Keep bars anchored to the clip, even during fractional scrolling.
/// Return global bar indices so scrolling never restarts the waveform.
pub fn waveform_bars(left: f32, width: f32, view_left: f32, view_right: f32) -> (usize, Range<usize>) {
    if width <= 0.0 || view_right <= view_left || left >= view_right || left + width <= view_left {
        return (0, 0..0);
    }
    let count = (width / 6.0).ceil().max(1.0) as usize;
    let step = width / count as f32;
    let start = ((view_left - left) / step).floor().max(0.0) as usize;
    let end = ((view_right - left) / step).ceil() as usize;
    (count, start.min(count)..end.min(count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unordered_keys_skip_holds_current_and_invalid_keys() {
        let keys = [17, 0, 12, 6, 9, 1, 95];
        assert_eq!(neighbors(keys, 9, 20), (Some(6), Some(12)));
        assert_eq!(neighbors(keys, 10, 20), (Some(9), Some(12)));
        assert_eq!(neighbors(keys, 1, 20), (None, Some(6)));
        assert_eq!(neighbors(keys, 28, 20), (Some(17), None));
        assert_eq!(neighbors([], 3, 20), (None, None));
    }

    #[test]
    fn jump_centers_without_overscrolling() {
        assert_eq!(centered_offset(1, 100, 20., 100., 600.), 0.);
        assert_eq!(centered_offset(30, 100, 20., 100., 600.), 390.);
        assert_eq!(centered_offset(100, 100, 20., 100., 600.), 1500.);
        assert_eq!(centered_offset(4, 4, 20., 100., 600.), 0.);
    }

    #[test]
    fn long_audio_only_draws_visible_bars_at_original_offsets() {
        assert_eq!(waveform_bars(-60000., 120000., 0., 600.), (20000, 10000..10100));
        assert_eq!(waveform_bars(2., 5., 0., 4.), (1, 0..1));
        assert_eq!(waveform_bars(22., 50., 0., 20.), (0, 0..0));
        assert_eq!(waveform_bars(-7., 12., 0., 40.), (2, 1..2));
    }
}

/// Move by elapsed time, preserving the fractional frame for the next repaint.
pub fn advance_clock(frame:usize,start:usize,end:usize,fps:u32,last:&mut f64,now:f64)->(usize,bool) {
    if frame<start || frame>end || now+1e-9<*last {
        *last=now;
        return (start,true);
    }
    let fps=fps.max(1) as f64;
    let steps=((now-*last)*fps+1e-8).floor() as usize;
    let span=end-start+1;
    let offset=frame-start;
    *last+=steps as f64/fps;
    (start+(offset+steps%span)%span,steps>=span-offset)
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn irregular_refresh_does_not_slow_playback() {
        for fps in [24,25,30,60,120] {
            let mut last=10.;
            let mut frame=1;
            for i in 1..=600 {
                frame=advance_clock(frame,1,2000,fps,&mut last,10.+i as f64/60.).0;
            }
            assert_eq!(frame,1+10*fps as usize);
        }
    }
    #[test]
    fn range_wraps_even_when_several_loops_elapsed(){
        let mut clock=0.;
        assert_eq!(advance_clock(4,4,8,24,&mut clock,12./24.),(6,true));
        assert_eq!(advance_clock(14,4,8,24,&mut clock,1.),(4,true));
        assert_eq!(advance_clock(4,4,8,24,&mut clock,1.01),(4,false));
    }
}
