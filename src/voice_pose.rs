//! Stream a file in the background and measure channel energy per timeline
//! frame. Mouth poses are volume cues, not phoneme classification.
use crate::{
    egui,
    project::{AudioTrack, FrameData, FrameMarkerKind, TweenMode},
    timeline_ops::MAX_TIMELINE_FRAMES,
    tr, AppLang, StickApp, WorkspaceMode,
};
use rodio::{Decoder, Source};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

struct Levels {
    peaks: Vec<f32>,
    rms: Vec<f32>,
    truncated: bool,
}

fn analyze(path: &Path, fps: u32, limit: usize, cancel: &AtomicBool) -> Option<Levels> {
    if !path.is_file() || fps == 0 || limit == 0 {
        return None;
    }
    let mut decoder = Decoder::new(BufReader::new(File::open(path).ok()?)).ok()?;
    let rate = decoder.sample_rate() as usize;
    let channels = decoder.channels() as usize;
    let fps = fps as usize;
    if channels == 0 || channels > 64 || rate < fps || rate > 768000 {
        return None;
    }
    let mut levels = Levels {
        peaks: Vec::new(),
        rms: Vec::new(),
        truncated: false,
    };
    for f in 0..limit.min(MAX_TIMELINE_FRAMES) {
        let size = (((f + 1) * rate + fps / 2) / fps - (f * rate + fps / 2) / fps) * channels;
        let mut peak = 0f32;
        let mut energy = 0f64;
        let mut n = 0;
        for s in decoder.by_ref().take(size) {
            if n % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let a = (s as f32 / 32768.).abs();
            peak = peak.max(a);
            energy += f64::from(a * a);
            n += 1;
        }
        if n == 0 {
            break;
        }
        levels.peaks.push(peak);
        levels.rms.push((energy / n as f64).sqrt() as f32);
        if n < size {
            break;
        }
    }
    levels.truncated = decoder.next().is_some();
    (!levels.rms.is_empty()).then_some(levels)
}

enum Purpose {
    Import {
        path: PathBuf,
        first: usize,
        host: Option<bool>,
    },
    Analyze {
        index: usize,
        track: AudioTrack,
    },
}
struct Task {
    worker: Option<JoinHandle<Option<Levels>>>,
    cancel: Arc<AtomicBool>,
    purpose: Purpose,
    fps: u32,
}
impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
struct Reading {
    index: usize,
    track: AudioTrack,
    levels: Vec<f32>,
    fps: u32,
}
pub(crate) struct Assistant {
    pub open: bool,
    task: Option<Task>,
    track: usize,
    reading: Option<Reading>,
    gate: f32,
    wide: f32,
    error: String,
}
impl Default for Assistant {
    fn default() -> Self {
        Self {
            open: false,
            task: None,
            track: 0,
            reading: None,
            gate: 0.02,
            wide: 0.12,
            error: String::new(),
        }
    }
}
impl Assistant {
    pub(crate) fn busy(&self) -> bool {
        self.task.is_some()
    }
    fn begin(
        &mut self,
        path: PathBuf,
        fps: u32,
        limit: usize,
        purpose: Purpose,
        ctx: &egui::Context,
    ) -> bool {
        if self.busy() {
            return false;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let wake = ctx.clone();
        let Ok(worker) = std::thread::Builder::new()
            .name("Stick audio scan".into())
            .spawn(move || {
                let result = analyze(&path, fps, limit, &signal);
                wake.request_repaint();
                result
            })
        else {
            return false;
        };
        self.task = Some(Task {
            worker: Some(worker),
            cancel,
            purpose,
            fps,
        });
        true
    }
}

// Hysteresis avoids chatter near a threshold. Consecutive identical poses are
// represented by one held drawing, never a duplicate for every audio sample.
fn cues(levels: &[f32], first: usize, last: usize, gate: f32, wide: f32) -> Vec<(usize, usize)> {
    let mut points = Vec::new();
    let mut prev = 0;
    for f in first..=last {
        let x = levels.get(f - first).copied().unwrap_or_default();
        let next = if x < gate * if prev == 0 { 1. } else { 0.78 } {
            0
        } else if x >= wide * if prev == 2 { 0.88 } else { 1. } {
            2
        } else {
            1
        };
        if next != prev || f == first {
            points.push((f, next));
            prev = next;
        }
    }
    points
}

fn drawings(layer: &crate::Layer) -> Vec<&FrameData> {
    layer
        .keyframes
        .values()
        .filter(|fd| {
            !fd.strokes.is_empty()
                || !fd.media_items.is_empty()
                || !fd.symbol_instances.is_empty()
                || !fd.text_items.is_empty()
        })
        .take(4)
        .collect()
}

impl StickApp {
    pub(crate) fn import_audio_dialog(&mut self, ctx: &egui::Context) {
        if self.dialogue.busy() || self.view_only() {
            return;
        }
        let Some(path) = crate::responsiveness::dialog(|| rfd::FileDialog::new()
            .add_filter("Audio", &["mp3", "wav", "wave", "ogg", "flac"])
            .pick_file())
        else {
            return;
        };
        let first = self.current_frame.clamp(1, MAX_TIMELINE_FRAMES);
        let host = self.online_session.as_ref().map(|s| s.is_host);
        if !self.dialogue.begin(
            path.clone(),
            self.project.fps,
            MAX_TIMELINE_FRAMES + 1 - first,
            Purpose::Import { path, first, host },
            ctx,
        ) {
            self.paint.feedback(
                ctx,
                &tr(
                    self.config.lang,
                    "Unable to start audio import.",
                    "تعذّر بدء استيراد الصوت.",
                ),
                true,
            );
        }
    }
    pub(crate) fn open_dialogue(&mut self) {
        self.stop_playback();
        self.dialogue.track = self.selected_audio_idx.unwrap_or_default();
        self.dialogue.error.clear();
        self.dialogue.open = true;
    }
    fn complete_scan(
        &mut self,
        task: &Task,
        levels: Levels,
        ctx: &egui::Context,
        lang: AppLang,
    ) -> Result<(), String> {
        let changed = || {
            tr(
                lang,
                "The project or timing changed. Try again.",
                "المشروع أو التوقيت اتغيّر. جرّب تاني.",
            )
        };
        if self.project.fps != task.fps || self.workspace_mode != WorkspaceMode::AnimationStudio {
            return Err(changed());
        }
        match &task.purpose {
            Purpose::Import { path, first, host } => {
                if self.view_only() || *host != self.online_session.as_ref().map(|s| s.is_host) {
                    return Err(changed());
                }
                let last = *first + levels.peaks.len() - 1;
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                self.save_undo_state();
                self.commit_timeline_duration(last);
                self.project.audio_tracks.push(AudioTrack {
                    name,
                    file_path: path.to_string_lossy().into_owned(),
                    start_frame: *first,
                    end_frame: last,
                    sync_mode: crate::project::AudioSyncMode::Stream,
                    waveform_peaks: levels.peaks,
                    gain: 1.,
                    muted: false,
                });
                let index = self.project.audio_tracks.len() - 1;
                self.dialogue.track = index;
                self.dialogue.reading = Some(Reading {
                    index,
                    track: self.project.audio_tracks[index].clone(),
                    levels: levels.rms,
                    fps: task.fps,
                });
                self.selected_audio_idx = Some(index);
                self.selected_media_idx = None;
                self.right_panel_tab = 2;
                self.config.show_right_dock = true;
                self.has_unsaved_changes = true;
                self.play_sfx(crate::SfxType::NewFrame);
                if levels.truncated {
                    self.paint.feedback(
                        ctx,
                        &tr(
                            lang,
                            "Audio trimmed at the timeline limit.",
                            "الصوت اتقص عند حد التايم لاين.",
                        ),
                        true,
                    );
                }
            }
            Purpose::Analyze { index, track } => {
                if self.online_session.is_some()
                    || self.project.audio_tracks.get(*index) != Some(track)
                {
                    return Err(changed());
                }
                self.dialogue.reading = Some(Reading {
                    index: *index,
                    track: track.clone(),
                    levels: levels.rms,
                    fps: task.fps,
                });
            }
        }
        Ok(())
    }

    fn generate_mouth(&mut self) -> Result<(), String> {
        let t = |en: &str, ar: &str| tr(self.config.lang, en, ar);
        let invalid = || {
            t(
                "Use an editable offline layer with three drawings.",
                "اختار لير أوفلاين مفتوح فيه تلات رسمات.",
            )
        };
        if self.online_session.is_some()
            || self.workspace_mode != WorkspaceMode::AnimationStudio
            || self.is_active_layer_locked()
            || self.current_stroke.is_some()
            || self.editing_symbol_name.is_some()
            || self.project.layers.len() >= 256
        {
            return Err(invalid());
        }
        let layer = self
            .project
            .layers
            .get(self.active_layer_idx)
            .filter(|l| !l.is_guide && l.visible && l.background.is_none())
            .ok_or_else(invalid)?;
        let source = drawings(layer);
        if source.len() != 3 {
            return Err(invalid());
        }
        let reading = self
            .dialogue
            .reading
            .as_ref()
            .filter(|r| {
                r.index == self.dialogue.track
                    && r.fps == self.project.fps
                    && self.project.audio_tracks.get(r.index) == Some(&r.track)
            })
            .ok_or_else(|| t("Analyze the track first.", "حلّل الصوت الأول."))?;
        let a = &reading.track;
        if a.start_frame == 0 || a.start_frame > a.end_frame || a.end_frame > MAX_TIMELINE_FRAMES {
            return Err(invalid());
        }
        let switches = cues(
            &reading.levels,
            a.start_frame,
            a.end_frame,
            self.dialogue.gate,
            self.dialogue.wide,
        );
        if !switches.iter().any(|&(_, i)| i != 0) {
            return Err(t(
                "No sound above threshold. Lower the gate.",
                "الصوت ضعيف. قلّل حد الصمت.",
            ));
        }
        let mut counts = [0; 3];
        for &(_, i) in &switches {
            counts[i] += 1;
        }
        for (index, fd) in source.iter().enumerate() {
            if counts[index] > 0
                && serde_json::to_writer(
                    crate::motion_path::Budget(8 * 1024 * 1024 / counts[index]),
                    *fd,
                )
                .is_err()
            {
                return Err(t(
                    "Use smaller drawings or symbols.",
                    "استخدم رسومات أصغر أو رموز.",
                ));
            }
        }
        let mut new = crate::AniProject::default().layers.remove(0);
        new.keyframes.clear();
        new.name = format!("{} · Lip Sync", layer.name);
        new.opacity = layer.opacity;
        new.effect = layer.effect;
        new.exposure_end = a.end_frame;
        for (frame, i) in switches {
            let mut fd = source[i].clone();
            fd.motion_tween = false;
            fd.tween_mode = TweenMode::None;
            fd.timeline_marker = FrameMarkerKind::CopiedPose;
            fd.label.clear();
            new.keyframes.insert(frame, fd);
        }
        let start = a.start_frame;
        self.stop_playback();
        self.save_undo_state();
        self.reset_edit_targets();
        self.layer_preview_cache.clear();
        self.layer_filter.clear();
        self.project.layers[self.active_layer_idx].visible = false;
        self.project.layers.insert(self.active_layer_idx, new);
        self.current_frame = start;
        self.has_unsaved_changes = true;
        Ok(())
    }
    pub(crate) fn poll_dialogue(&mut self, ctx: &egui::Context, lang: AppLang) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        if self.workspace_mode != WorkspaceMode::AnimationStudio {
            if self.dialogue.busy() || self.dialogue.open {
                self.dialogue = Assistant::default();
            }
            return;
        }
        if self
            .dialogue
            .task
            .as_ref()
            .is_some_and(|task| task.worker.as_ref().is_some_and(|w| w.is_finished()))
            && self.current_stroke.is_none()
            && self.shape_drag_start.is_none()
            && !ctx.input(|i| i.pointer.any_down())
        {
            let mut task = self.dialogue.task.take().unwrap();
            let result = task
                .worker
                .take()
                .and_then(|w| w.join().ok().flatten())
                .ok_or_else(|| {
                    t(
                        "Could not read audio. Check the original file.",
                        "تعذّرت قراءة الصوت. راجع الملف الأصلي.",
                    )
                })
                .and_then(|levels| self.complete_scan(&task, levels, ctx, lang));
            if let Err(msg) = result {
                if self.dialogue.open {
                    self.dialogue.error = msg;
                } else {
                    self.paint.feedback(ctx, &msg, true);
                }
            }
        }
        if self.dialogue.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            let mut cancel = false;
            egui::Window::new("stick-audio-reading")
                .title_bar(false)
                .resizable(false)
                .anchor(egui::Align2::RIGHT_TOP, [-12., 66.])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(t("Reading audio", "قراءة الصوت"));
                        cancel = ui.small_button(t("Cancel", "إلغاء")).clicked();
                    });
                });
            if cancel {
                self.dialogue.task = None;
            }
        }
        if !self.dialogue.open {
            return;
        }
        let mut open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut apply = false;
        egui::Window::new(t("Mouth from voice","تحريك الفم بالصوت"))
            .id(egui::Id::new("mouth-assist")).resizable(true).collapsible(true).vscroll(true).default_width(380.).open(&mut open)
            .show(ctx,|ui|{
                ui.small(t("Use an offline mouth layer with exactly three drawings, in this order.",
                    "جهّز لير للفم أوفلاين فيه تلات رسمات بالترتيب ده."));
                ui.colored_label(crate::studio_ui::SKY,t("1  Closed     2  Half open     3  Open","١  مقفول     ٢  نص مفتوح     ٣  مفتوح"));
                ui.small(t("The volume sets the pose. Use an isolated voice track for best results.",
                    "مستوى الصوت بيحدد الرسمة. استخدم صوت كلام لوحده لأفضل نتيجة."));
                ui.separator();
                if self.online_session.is_some(){
                    ui.label(t("Available in offline projects.","متاح في مشروع أوفلاين."));return;
                }
                let layer_ok=if let Some(l)=self.project.layers.get(self.active_layer_idx){
                    let n=drawings(l).len();
                    ui.label(format!("{}    ·    {}/3",crate::fix_ar(&l.name),if n>3{"4+".into()}else{n.to_string()}));
                    n==3
                }else{false};
                if self.project.audio_tracks.is_empty(){
                    ui.label(t("Add audio from Menu → Import → Audio.","ضيف صوت من القائمة ثم استيراد ثم صوت."));return;
                }
                let d=&mut self.dialogue;
                d.track=d.track.min(self.project.audio_tracks.len()-1);
                egui::ComboBox::from_id_salt("dialogue-track").selected_text(crate::fix_ar(&self.project.audio_tracks[d.track].name))
                    .show_ui(ui,|ui|{
                        for (index,a) in self.project.audio_tracks.iter().enumerate(){
                            if ui.selectable_value(&mut d.track,index,crate::fix_ar(&a.name)).changed(){d.error.clear();}
                        }
                    });
                let a=&self.project.audio_tracks[d.track];
                let ready=d.reading.as_ref().is_some_and(|r|r.fps==self.project.fps && r.index==d.track && &r.track==a);
                if !ready{
                    if ui.add_enabled(!d.busy(),egui::Button::new(t("Analyze audio","تحليل الصوت"))).clicked(){
                        d.error.clear();
                        if !d.begin(PathBuf::from(&a.file_path),self.project.fps,a.end_frame.saturating_sub(a.start_frame)+1,
                            Purpose::Analyze{index:d.track,track:a.clone()},ctx){
                            d.error=t("Could not start audio scan.","تعذّر بدء تحليل الصوت.");
                        }
                    }
                }else{
                    ui.add(egui::Slider::new(&mut d.gate,0.001..=0.15).logarithmic(true).text(t("Silence threshold","حد الصمت")));
                    d.wide=d.wide.max(d.gate+0.005);
                    ui.add(egui::Slider::new(&mut d.wide,(d.gate+0.005)..=0.75).text(t("Fully open","حد الفتح الكامل")));
                    let reading=d.reading.as_ref().unwrap();
                    let switches=cues(&reading.levels,a.start_frame,a.end_frame,d.gate,d.wide);
                    let (bar,_)=ui.allocate_exact_size(egui::vec2(ui.available_width(),30.),egui::Sense::hover());
                    let ratio=bar.width()/(a.end_frame-a.start_frame+1).max(1) as f32;
                    let colors=[egui::Color32::from_gray(74),crate::studio_ui::MINT,crate::studio_ui::SKY];
                    for (i,&(f,pose)) in switches.iter().enumerate(){
                        let end=switches.get(i+1).map_or(a.end_frame+1,|p|p.0);
                        let left=bar.left()+(f-a.start_frame) as f32*ratio;
                        let right=bar.left()+(end-a.start_frame) as f32*ratio;
                        ui.painter().rect_filled(egui::Rect::from_min_max(egui::pos2(left,bar.bottom()-8.-11.*pose as f32),
                            egui::pos2(right,bar.bottom())),1.,colors[pose]);
                    }
                    ui.label(format!("{}  ·  {} – {}",switches.len(),a.start_frame,a.end_frame));
                }
                ui.small(t("Adds an editable layer over the audio range and hides the original. Ctrl+Z restores it.",
                    "بيضيف لير قابل للتعديل على مدة الصوت وبيخفي الأصل. Ctrl+Z بيرجّعه."));
                if !d.error.is_empty(){ui.colored_label(crate::studio_ui::ROSE,&d.error);}
                apply=ui.add_enabled(ready && layer_ok && !d.busy(),egui::Button::new(t("Create mouth layer","إنشاء لير الفم"))).clicked();
            });
        if open && apply {
            match self.generate_mouth() {
                Ok(()) => {
                    open = false;
                    self.paint.feedback(
                        ctx,
                        &t("Mouth layer created • Ctrl+Z", "تم إنشاء لير الفم • Ctrl+Z"),
                        false,
                    );
                }
                Err(msg) => self.dialogue.error = msg,
            }
        }
        self.dialogue.open = open;
    }
}

#[cfg(test)]
pub(crate) fn wav_test_signal(
    name: &str,
    rate: u32,
    channels: u16,
    seconds: u32,
    active: std::ops::Range<u32>,
) -> PathBuf {
    let path = std::env::temp_dir().join(format!("stick-{name}-{}.wav", std::process::id()));
    let size = rate * seconds * channels as u32 * 2;
    let mut data = Vec::with_capacity(size as usize + 44);
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + size).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&channels.to_le_bytes());
    data.extend_from_slice(&rate.to_le_bytes());
    data.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    data.extend_from_slice(&(channels * 2).to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&size.to_le_bytes());
    for i in 0..rate * seconds {
        let sample: i16 = if active.contains(&i) { 16384 } else { 0 };
        for _ in 0..channels {
            data.extend_from_slice(&sample.to_le_bytes());
        }
    }
    std::fs::write(&path, data).unwrap();
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui::{pos2, Context};
    #[test]
    fn stereo_reads_past_old_limit_and_respects_rate_and_cancel() {
        let p = wav_test_signal("long-voice", 48000, 2, 31, 30 * 48000..31 * 48000);
        let cancel = AtomicBool::new(false);
        let track = analyze(&p, 24, 2000, &cancel).unwrap();
        assert_eq!(track.peaks.len(), 31 * 24);
        assert!(!track.truncated);
        assert_eq!(track.rms[719], 0.);
        assert!(track.rms[720] > 0.49);
        let limited = analyze(&p, 24, 12, &cancel).unwrap();
        assert!(limited.truncated);
        assert_eq!(limited.peaks.len(), 12);
        cancel.store(true, Ordering::Release);
        assert!(analyze(&p, 24, 50, &cancel).is_none());
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn deferred_import_obeys_original_position_and_discards_changed_timing() {
        let ctx = Context::default();
        let path = wav_test_signal("background-test", 24000, 1, 1, 3000..6000);
        for changed in [false, true] {
            let mut app = StickApp::new(&ctx);
            app.config.sound_effects_enabled = false;
            app.workspace_mode = WorkspaceMode::AnimationStudio;
            app.project = crate::AniProject::default();
            app.current_frame = 7;
            app.timeline_length = 1;
            assert!(app.dialogue.begin(
                path.clone(),
                24,
                200,
                Purpose::Import {
                    path: path.clone(),
                    first: 7,
                    host: None
                },
                &ctx
            ));
            if changed {
                app.project.fps = 30;
            }
            app.current_frame = 1;
            let start = std::time::Instant::now();
            while app.dialogue.busy() {
                let _ = ctx.run(Default::default(), |ctx| {
                    app.poll_dialogue(ctx, AppLang::Arabic)
                });
                assert!(start.elapsed().as_secs() < 10);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if changed {
                assert!(app.project.audio_tracks.is_empty() && app.undo_stack.is_empty());
            } else {
                let track = &app.project.audio_tracks[0];
                assert_eq!((track.start_frame, track.end_frame), (7, 30));
                assert_eq!(track.waveform_peaks.len(), 24);
                app.undo();
                assert!(app.project.audio_tracks.is_empty());
            }
        }
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn mouth_window_is_read_only_before_apply_in_both_languages() {
        for lang in [AppLang::English, AppLang::Arabic] {
            let ctx = Context::default();
            let mut app = speaker();
            app.open_dialogue();
            let original = app.project.clone();
            for _ in 0..5 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(850., 600.),
                        )),
                        ..Default::default()
                    },
                    |ctx| app.poll_dialogue(ctx, lang),
                );
            }
            assert!(app.dialogue.open);
            assert_eq!(app.project, original);
            assert!(app.undo_stack.is_empty());
        }
    }
    #[test]
    fn frame_boundaries_round_without_accumulating_drift() {
        let p = wav_test_signal("fraction-voice", 44100, 1, 3, 0..44100);
        let signal = analyze(&p, 29, MAX_TIMELINE_FRAMES, &AtomicBool::new(false)).unwrap();
        assert_eq!(signal.rms.len(), 87);
        assert_eq!(signal.rms.iter().filter(|v| **v > 0.).count(), 29);
        std::fs::remove_file(p).unwrap();
    }

    fn speaker() -> StickApp {
        let mut a = StickApp::new(&Context::default());
        a.project = crate::AniProject::default();
        a.workspace_mode = WorkspaceMode::AnimationStudio;
        a.timeline_length = 20;
        a.project.total_frames = 20;
        a.active_layer_idx = 0;
        for f in 1..=3 {
            let ink = crate::build_geometric_stroke(
                crate::GeometricShapeKind::StraightLine,
                pos2(14., 16.),
                pos2(20., 16.),
                [0, 0, 0, 255],
                f as f32,
            );
            a.project.layers[0]
                .keyframes
                .entry(f)
                .or_default()
                .strokes
                .push(ink);
        }
        let track: AudioTrack =
            serde_json::from_str(r#"{"name":"dialogue","start_frame":7,"end_frame":12}"#).unwrap();
        a.project.audio_tracks.push(track.clone());
        a.dialogue.reading = Some(Reading {
            index: 0,
            track,
            levels: vec![0., 0.04, 0.3, 0.115, 0., 0.],
            fps: a.project.fps,
        });
        a
    }
    #[test]
    fn three_cues_make_editable_holds_only_within_clip_and_undo_restores_the_template() {
        let mut a = speaker();
        let original = a.project.clone();
        a.generate_mouth().unwrap();
        let output = &a.project.layers[0];
        assert_eq!(
            output.keyframes.keys().copied().collect::<Vec<_>>(),
            vec![7, 8, 9, 11]
        );
        assert!(output.exposure_at(6).is_none() && output.exposure_at(13).is_none());
        assert_eq!(output.exposure_at(10).unwrap().1.strokes[0].base_width, 3.);
        assert_eq!(output.exposure_at(11).unwrap().1.strokes[0].base_width, 1.);
        assert!(!a.project.layers[1].visible);
        assert_eq!(a.project.layers[1].keyframes, original.layers[0].keyframes);
        a.undo();
        assert_eq!(a.project, original);
    }
    #[test]
    fn locked_target_changed_track_and_silence_keep_both_history_and_project() {
        for mode in 0..3 {
            let mut a = speaker();
            match mode {
                0 => a.project.layers[0].locked = true,
                1 => a.project.audio_tracks[0].start_frame = 2,
                _ => a.dialogue.reading.as_mut().unwrap().levels.fill(0.),
            }
            let old = a.project.clone();
            assert!(a.generate_mouth().is_err());
            assert_eq!(a.project, old);
            assert!(a.undo_stack.is_empty());
        }
    }
}
