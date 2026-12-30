// Regression coverage for per-layer exposures, including on-disk and live-room paths.
use crate::{
    advanced_timeline::CelAddress,
    exporter, owned_layers, persistence,
    project::{AniProject, FrameData, Layer},
    timeline_ops::{apply_frame_edit, FrameAction as A, MAX_TIMELINE_FRAMES},
    timeline_render, StickApp,
};

fn studio() -> StickApp {
    let mut app = StickApp::new(&egui::Context::default());
    app.config.sound_effects_enabled = false;
    app.project.layers.push(app.project.layers[0].clone());
    app.project.layers[1].keyframes.get_mut(&1).unwrap().label = "base".into();
    app
}

#[test]
fn one_four_frame_layer_and_one_single_cell_stay_independent() {
    let mut app = studio();
    let untouched = app.project.layers[1].clone();
    assert!(app.extend_current_frame());
    assert!(app.extend_current_frame());
    app.insert_next_keyframe(false, 0.);
    assert_eq!(
        (app.timeline_length, app.project.layers[0].end_frame()),
        (4, 4)
    );
    assert_eq!(app.project.layers[1], untouched);
    assert!(app.project.layers[1].exposure_at(2).is_none());
    assert!(app
        .project
        .evaluate_layer_at_frame(&untouched, 4)
        .label
        .is_empty());
    let first = app.project.layers[0].clone();
    app.seek_timeline(1, 1);
    assert!(app.extend_current_frame());
    assert_eq!(app.project.layers[1].end_frame(), 2);
    assert_eq!(app.timeline_length, 4);
    app.insert_next_keyframe(true, 0.);
    assert_eq!(app.project.layers[1].end_frame(), 3);
    assert_eq!(app.timeline_length, 4);
    app.extend_layer_tail(24);
    assert_eq!(app.timeline_length, 27);
    assert_eq!(app.project.layers[0], first);
    assert!(app.project.layers[0].exposure_at(5).is_none());
    app.undo();
    assert_eq!(app.timeline_length, 4);
    app.redo();
    assert_eq!(app.timeline_length, 27);
    assert!(app.edit_timeline_frame(1, 3, A::EndHoldHere));
    assert_eq!(app.timeline_length, 4);
    assert_eq!(app.project.layers[0], first);
    assert!(!app.edit_timeline_frame(1, 1, A::EndHoldHere));
}

#[test]
fn editing_beyond_end_leaves_an_empty_gap_and_preserves_prior_art() {
    let mut app = studio();
    app.project.layers[1]
        .keyframes
        .get_mut(&1)
        .unwrap()
        .strokes
        .push(serde_json::from_str("{}").unwrap());
    app.extend_layer_tail(24);
    let first = app.project.layers[0].clone();
    app.seek_timeline(1, 7);
    app.ensure_editable_keyframe();
    assert_eq!(app.project.layers[1].end_frame(), 7);
    assert_eq!(app.project.layers[0], first);
    assert_eq!(app.project.layers[1].keyframes[&1].strokes.len(), 1);
    for f in 2..=7 {
        assert!(app
            .project
            .evaluate_layer_at_frame(&app.project.layers[1], f)
            .strokes
            .is_empty());
    }
    app.copy_frame(1, 1);
    app.paste_frame(1, 14);
    assert_eq!(app.project.layers[1].end_frame(), 14);
    assert_eq!(app.project.layers[1].keyframes[&14].strokes.len(), 1);
    assert!(app.project.layers[1].exposure_at(15).is_none());
    assert_eq!(app.timeline_length, 25);
}

#[test]
fn short_layer_edits_do_not_hit_other_tracks_limit_or_touch_their_keys() {
    let mut app = studio();
    app.project.total_frames = MAX_TIMELINE_FRAMES;
    app.project.layers[1].exposure_end = MAX_TIMELINE_FRAMES;
    let unchanged = app.project.layers[1].clone();
    let p = &mut app.project;
    for action in [A::InsertEmpty, A::Duplicate, A::ExtendHold] {
        apply_frame_edit(p, 0, 1, action).unwrap();
        assert_eq!(p.layers[1], unchanged);
        assert_eq!(p.total_frames, MAX_TIMELINE_FRAMES);
    }
    assert_eq!(p.layers[0].end_frame(), 4);
    apply_frame_edit(p, 0, 1, A::DeleteLayerFrame).unwrap();
    assert_eq!(p.layers[0].end_frame(), 3);
    let snap = p.clone();
    assert!(apply_frame_edit(p, 0, 4, A::DeleteLayerFrame).is_err());
    assert_eq!(*p, snap);
    assert_eq!(p.layers[1], unchanged);
    let source = CelAddress { layer: 0, frame: 1 };
    crate::advanced_timeline::move_keyframe_with_push(p, source, 10).unwrap();
    assert_eq!(p.layers[0].end_frame(), 10);
    assert_eq!(p.layers[1], unchanged);
}

#[test]
fn export_stops_at_layer_end_even_without_a_following_key() {
    let mut p = AniProject {
        width: 16,
        height: 16,
        ..Default::default()
    };
    p.layers.push(p.layers[0].clone());
    p.layers[0].background = Some([240, 20, 30, 255]);
    p.layers[1].background = Some([10, 40, 210, 255]);
    apply_frame_edit(&mut p, 0, 1, A::ExtendHold).unwrap();
    apply_frame_edit(&mut p, 1, 6, A::ExtendHold).unwrap();
    assert_eq!(timeline_render::runs(&p), vec![(1, 2), (3, 5)]);
    let pixel = |f| exporter::render_frame_pixmap(&p, f, true, [0; 4]).data()[..4].to_vec();
    assert_eq!(pixel(2), [240, 20, 30, 255]);
    assert_eq!(pixel(3), [10, 40, 210, 255]);
    assert_eq!(pixel(7), [10, 40, 210, 255]);
    assert_eq!(pixel(8), [0; 4]);
}

#[test]
fn old_holds_migrate_once_then_round_trip_separately() {
    let raw=br#"{"magic":"STICK_STUDIO_PROJECT","schema_version":7,"project":{"schema_version":7,
        "total_frames":4,"layers":[{"keyframes":{"1":{"label":"short"}}},{"keyframes":{"1":{"label":"bg"}}}]}}"#;
    let read = |bytes: &[u8]| {
        persistence::migration::decode_and_migrate(
            persistence::sniff::sniff_project_bytes(bytes).unwrap(),
        )
        .unwrap()
    };
    let (mut p, report) = read(raw);
    assert!(report.was_migrated);
    assert!(p.layers.iter().all(|l| l.end_frame() == 4));
    apply_frame_edit(&mut p, 0, 1, A::EndHoldHere).unwrap();
    apply_frame_edit(&mut p, 1, 4, A::ExtendHold).unwrap();
    let bytes = persistence::atomic_save::serialize_and_compress_project(&p).unwrap();
    let (p2, report) = read(&bytes);
    assert_eq!(p, p2);
    assert!(!report.was_migrated);
    assert_eq!(p2.evaluate_layer_at_frame(&p2.layers[1], 5).label, "bg");
    assert_eq!(
        p2.evaluate_layer_at_frame(&p2.layers[0], 2),
        FrameData::default()
    );
}

#[test]
fn concurrent_lengths_converge_in_either_order_and_undo_preserves_peer_hold() {
    let mut base = AniProject::default();
    owned_layers::start(&mut base);
    base.layers.push(AniProject::default().layers.remove(0));
    owned_layers::assign(&mut base, 1);
    let mut a = base.clone();
    let mut b = base.clone();
    apply_frame_edit(&mut a, 0, 11, A::ExtendHold).unwrap();
    apply_frame_edit(&mut b, 1, 4, A::ExtendHold).unwrap();
    let delta = |old: &AniProject, new: &AniProject, user| {
        owned_layers::Delta::between(old, new, user, true)
            .unwrap()
            .unwrap()
    };
    delta(&base, &b, 1).apply(&mut a, 1, true).unwrap();
    let mut first = base.clone();
    apply_frame_edit(&mut first, 0, 11, A::ExtendHold).unwrap();
    delta(&base, &first, 0).apply(&mut b, 0, true).unwrap();
    assert_eq!(a, b);
    let ends = |p: &AniProject| p.layers.iter().map(Layer::end_frame).collect::<Vec<_>>();
    assert_eq!(ends(&a), [12, 5]);
    let mut undone = base;
    owned_layers::personal(&a, &mut undone, 0, true);
    delta(&a, &undone, 0).apply(&mut b, 0, true).unwrap();
    assert_eq!(b, undone);
    assert_eq!(ends(&b), [1, 5]);
    assert_eq!(b.total_frames, 5);
}

#[test]
fn v8_holds_and_new_texture_brushes_round_trip() {
    use crate::project::KritaBrushPreset;
    let raw=br#"{"magic":"STICK_STUDIO_PROJECT","schema_version":8,"project":{"schema_version":8,
        "total_frames":15,"layers":[{"exposure_end":2,"keyframes":{"1":{"strokes":[{"brush_preset":"Velvet"}]}}}]}}"#;
    let read = |bytes: &[u8]| {
        persistence::migration::decode_and_migrate(
            persistence::sniff::sniff_project_bytes(bytes).unwrap(),
        )
        .unwrap()
    };
    let (mut p, report) = read(raw);
    assert!(report.was_migrated);
    assert_eq!(p.layers[0].end_frame(), 2);
    let strokes = &mut p.layers[0].keyframes.get_mut(&1).unwrap().strokes;
    assert_eq!(strokes[0].brush_preset, KritaBrushPreset::Velvet);
    for preset in [KritaBrushPreset::Bristle, KritaBrushPreset::Linen] {
        let mut stroke = strokes[0].clone();
        stroke.brush_preset = preset;
        strokes.push(stroke);
    }
    let bytes = persistence::atomic_save::serialize_and_compress_project(&p).unwrap();
    let (round_trip, report) = read(&bytes);
    assert_eq!(p, round_trip);
    assert!(!report.was_migrated);
}

#[test]
fn mixed_timeline_edits_preserve_neighbor_layers_playback_and_history() {
    let mut app = studio();
    app.extend_layer_tail(23);
    app.copy_frame(0, 1);
    let mut seed = 0x724c8d1777a1_u64;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 17) as usize) % n
    };
    for step in 0..500 {
        let index = pick(2);
        let frame = pick(app.project.layers[index].end_frame()) + 1;
        app.seek_timeline(index, frame);
        app.loop_enabled = true;
        app.loop_start_frame = 1;
        app.loop_end_frame = app.timeline_length;
        let before = app.project.clone();
        match pick(7) {
            0 => { app.cut_frame(index, frame); }
            1 => { app.paste_frame(index, frame); }
            action => {
                let kind = [A::InsertEmpty, A::DeleteLayerFrame, A::Duplicate, A::ExtendHold, A::Keyframe][action - 2];
                app.edit_timeline_frame(index, frame, kind);
            }
        }
        assert_eq!(app.project.layers[1-index], before.layers[1-index], "step {step}");
        assert_eq!(app.timeline_length, app.project.content_end());
        assert!((1..=app.timeline_length).contains(&app.loop_end_frame));
        assert!((1..=app.loop_end_frame).contains(&app.loop_start_frame));
        assert!(app.project.layers[index].keyframes.keys().all(|i| (1..=app.timeline_length).contains(i)));
        if before != app.project {
            let after = app.project.clone();
            app.undo();
            assert_eq!(app.project, before, "undo at step {step}");
            app.redo();
            assert_eq!(app.project, after, "redo at step {step}");
        }
    }
}

#[test]
fn hiding_a_layer_while_the_pen_is_down_keeps_the_drawing_and_history_intact() {
    let mut app = studio();
    let s = crate::build_geometric_stroke(crate::GeometricShapeKind::StraightLine,
        egui::pos2(10., 12.), egui::pos2(20., 12.), [0, 0, 0, 255], 4.);
    app.current_stroke = Some(s);
    app.project.layers[0].visible = false;
    let before = app.project.clone();
    app.finish_freehand_stroke(None, 0.0);
    assert!(app.current_stroke.is_none());
    assert!(app.undo_stack.is_empty());
    assert_eq!(app.project, before);
}
