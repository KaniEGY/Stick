//! Fixed-height track virtualization. Hidden rows still contribute to scroll
//! extent and auto IDs, so a drag cannot silently move to a different cell.
use crate::{
    advanced_timeline::CelAddress,
    project::{Layer, MediaType},
};
use std::ops::Range;

pub fn visible(
    top: f32,
    clip: egui::Rect,
    stride: f32,
    count: usize,
    dragging: bool,
) -> Range<usize> {
    if dragging || !top.is_finite() || !clip.is_finite() || !stride.is_finite() || stride <= 0. {
        return 0..count;
    }
    let first = (((clip.top() - top) / stride).floor() as usize)
        .saturating_sub(1)
        .min(count);
    let end = (((clip.bottom() - top) / stride).ceil() as usize)
        .saturating_add(1)
        .min(count);
    first..end.max(first)
}
pub fn skip(ui: &mut egui::Ui, count: usize, stride: f32) {
    if count == 0 {
        return;
    }
    let height = count as f32 * stride - ui.spacing().item_spacing.y;
    ui.advance_cursor_after_rect(egui::Rect::from_min_size(
        ui.cursor().min,
        egui::vec2(0., height),
    ));
    ui.skip_ahead_auto_ids(count - 1);
}

/// Collapse many per-frame media scans into one pass per layer. Keep mixed
/// video/drawing lanes and import-only stills consistent with trim commands.
#[derive(Default)]
pub struct Bands {
    pub images: Vec<(usize, usize, usize)>,
    pub videos: Vec<(usize, usize, usize)>,
}
pub fn media(layers: &[Layer], length: usize) -> Bands {
    let mut bands = Bands::default();
    for (i, l) in layers.iter().enumerate() {
        let mut video = None;
        let mut image = None;
        let mut trim = None;
        let mut pure = true;
        for (&f, fd) in &l.keyframes {
            pure &=
                fd.strokes.is_empty() && fd.text_items.is_empty() && fd.symbol_instances.is_empty();
            if fd.media_items.is_empty() && !pure {
                continue;
            }
            for item in &fd.media_items {
                if item.media_type == MediaType::VideoFrame {
                    video.get_or_insert((f, f)).1 = f;
                } else if item.media_type == MediaType::Image {
                    image.get_or_insert(f);
                }
            }
            if image.is_some_and(|start| f > start) && fd.label == "__stick_image_end__" {
                trim.get_or_insert(f - 1);
            }
        }
        if let Some((first, last)) = video {
            bands.videos.push((i, first, last));
        }
        if let Some(first) = image.filter(|_| pure) {
            bands.images.push((
                i,
                first,
                trim.unwrap_or_else(|| l.end_frame().min(length).max(first)),
            ));
        }
    }
    bands
}

pub fn select_span(selection: &mut Vec<CelAddress>, start: CelAddress, last: CelAddress) {
    selection.clear();
    if start.layer != last.layer
        || start.frame == 0
        || start.frame > crate::timeline_ops::MAX_TIMELINE_FRAMES
    {
        selection.push(last);
        return;
    }
    let delta = last.frame.abs_diff(start.frame);
    selection.extend((0..=delta).map(|n| CelAddress {
        frame: if start.frame <= last.frame {
            start.frame + n
        } else {
            start.frame - n
        },
        layer: last.layer,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overscan_and_drag_keep_correct_rows() {
        let clip = egui::Rect::from_min_max(egui::pos2(40., 100.), egui::pos2(810., 440.));
        assert_eq!(visible(-39900., clip, 40., 2000, false), 999..1010);
        assert_eq!(visible(-39900., clip, 40., 2000, true), 0..2000);
        assert_eq!(visible(-39900., clip, 40., 950, false), 950..950);
        assert_eq!(visible(90., clip, 40., 0, false), 0..0);
    }
    #[test]
    fn skipping_offscreen_rows_preserves_y_and_ids() {
        let ctx = egui::Context::default();
        let render = |virtualized: bool| {
            let mut result = None;
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.;
                    if virtualized {
                        skip(ui, 800, 40.);
                    } else {
                        for _ in 0..800 {
                            ui.horizontal(|ui| {
                                ui.allocate_space(egui::vec2(120., 36.));
                            });
                        }
                    }
                    result = Some((ui.cursor().top(), ui.next_auto_id()));
                });
            });
            result.unwrap()
        };
        assert_eq!(render(true), render(false));
    }
    #[test]
    fn shift_selection_preserves_anchor_and_never_selects_other_layers() {
        let at = |frame| CelAddress { layer: 1, frame };
        let mut marks = Vec::new();
        select_span(&mut marks, at(9), at(5));
        assert_eq!(marks, [at(9), at(8), at(7), at(6), at(5)]);
        select_span(&mut marks, at(1), at(20_000));
        assert_eq!(marks.len(), 20000);
        select_span(&mut marks, CelAddress { layer: 0, frame: 5 }, at(4));
        assert_eq!(marks, [at(4)]);
    }
}
