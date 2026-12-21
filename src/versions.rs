//! Recovery versions are independent documents. A layer import is an additive,
//! undoable operation and never imports camera, profile, room or audio settings.
use crate::{persistence, tr, AniProject, AppLang, StickApp, WorkspaceMode};
use std::io::Write;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

pub(crate) struct Stamp {
    name: String,
    path: PathBuf,
    fingerprint: [u8; 32],
    modified: std::time::SystemTime,
    size: u64,
}
pub(crate) type ResultStamp = Result<Stamp, String>;

fn unchanged(last: &Stamp, name: &str, hash: [u8; 32]) -> bool {
    last.name == name
        && last.fingerprint == hash
        && last
            .modified
            .elapsed()
            .is_ok_and(|age| age < Duration::from_secs(8 * 3600))
        && std::fs::symlink_metadata(&last.path).is_ok_and(|m| {
            m.is_file() && m.len() == last.size && m.modified().ok() == Some(last.modified)
        })
}

// Only the previous digest survives a job, not a second copy of the artwork.
pub(crate) fn save_version(
    doc: &AniProject,
    name: String,
    previous: Option<Stamp>,
    write: impl FnOnce(&AniProject, &str) -> Result<PathBuf, String>,
) -> ResultStamp {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    {
        let mut writer = std::io::BufWriter::with_capacity(65536, &mut hash);
        serde_json::to_writer(&mut writer, doc).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
    }
    let fingerprint = hash.finalize().into();
    if let Some(last) = previous {
        if unchanged(&last, &name, fingerprint) {
            return Ok(last);
        }
    }
    let path = write(doc, &name)?;
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    Ok(Stamp {
        name,
        path,
        fingerprint,
        modified: meta.modified().map_err(|e| e.to_string())?,
        size: meta.len(),
    })
}

#[derive(Default)]
pub(crate) struct Browser {
    pub last: Option<Stamp>,
    pub manual: bool,
    source: PathBuf,
    pub query: String,
    title: String,
    busy: Option<mpsc::Receiver<Result<AniProject, String>>>,
    pub selected: Option<(PathBuf, AniProject)>,
    pub notice: String,
}
impl Browser {
    pub fn close(&mut self) {
        self.query.clear();
        self.title.clear();
        self.selected = None;
        self.notice.clear();
        self.busy = None;
    }
    pub fn load(&mut self, ctx: &egui::Context, path: &Path) {
        if self.busy.is_some() {
            return;
        }
        self.selected = None;
        self.notice.clear();
        let (tx, rx) = mpsc::channel();
        let source = path.to_owned();
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("Stick version".into())
            .spawn(move || {
                let _ = tx.send(persistence::open_project_safe(&source).map(|out| out.project));
                wake.request_repaint();
            }) {
            Ok(_) => {
                self.busy = Some(rx);
                self.source = path.to_owned();
            }
            Err(e) => self.notice = e.to_string(),
        }
    }
    pub fn poll(&mut self) {
        let Some(rx) = &self.busy else { return };
        let result = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Cannot read version / تعذرت قراءة النسخة".into()),
            Ok(r) => r,
        };
        self.busy = None;
        match result {
            Ok(p) => self.selected = Some((self.source.clone(), p)),
            Err(e) => self.notice = e,
        }
    }
}

impl StickApp {
    pub(crate) fn queue_version(&mut self, ctx: &egui::Context, name: String, manual: bool) {
        if self.recovery_job.is_some() {
            return;
        }
        let mut snapshot = self.project.clone();
        snapshot.total_frames = self.timeline_length.max(1);
        let previous = if manual {
            None
        } else {
            self.versions.last.take()
        };
        let wake = ctx.clone();
        let (tx, rx) = mpsc::channel();
        let job = std::thread::Builder::new()
            .name("Stick recovery".into())
            .spawn(move || {
                let result = save_version(
                    &snapshot,
                    name,
                    previous,
                    persistence::atomic_save::write_recovery_snapshot,
                );
                let _ = tx.send(result);
                wake.request_repaint();
            });
        match job {
            Ok(_) => {
                self.recovery_job = Some(rx);
                self.versions.manual = manual;
                ctx.request_repaint_after(Duration::from_millis(500));
            }
            Err(e) => self.recovery_error(e.to_string()),
        }
    }
    pub(crate) fn import_version_layer(
        &mut self,
        from: &AniProject,
        index: usize,
    ) -> Result<(), String> {
        let lang = self.config.lang;
        if self.online_session.is_some()
            || self.current_stroke.is_some()
            || self.shape_drag_start.is_some()
            || !matches!(
                self.workspace_mode,
                WorkspaceMode::AnimationStudio | WorkspaceMode::DrawingOnly
            )
        {
            return Err(tr(
                lang,
                "Open an offline canvas to import a layer.",
                "افتح مشروع أوفلاين الأول لاسترجاع لير.",
            ));
        }
        let Some(src) = from
            .layers
            .get(index)
            .filter(|l| !l.is_pose_rig && !l.is_guide && !l.is_perspective_guide())
        else {
            return Err(tr(lang, "Choose an artwork layer.", "اختار لير رسم."));
        };
        let mut layer = src.clone();
        layer.name = format!(
            "{} · {}",
            src.name.chars().take(64).collect::<String>(),
            if lang == AppLang::English {
                "Recovered"
            } else {
                "مسترجع"
            }
        );
        layer.room_key = 0;
        layer.visible = true;
        layer.locked = false;
        layer.xp_first_paint_rewarded = false;
        // Never overwrite a newer symbol with the same name.
        let mut symbols = HashMap::new();
        let mut renamed = HashMap::<String, String>::new();
        for item in layer
            .keyframes
            .values_mut()
            .flat_map(|k| &mut k.symbol_instances)
        {
            if let Some(name) = renamed.get(&item.symbol_name) {
                item.symbol_name = name.clone();
                continue;
            }
            let Some(symbol) = from.library_symbols.get(&item.symbol_name) else {
                return Err(tr(
                    lang,
                    "This layer references a missing symbol.",
                    "فيه رمز ناقص في اللير ده.",
                ));
            };
            let key = item.symbol_name.clone();
            if self.project.library_symbols.get(&key) == Some(symbol) {
                continue;
            }
            let mut name = key.clone();
            let mut n = 1;
            while self.project.library_symbols.contains_key(&name)
                || symbols.contains_key(&name)
                || (name != key && from.library_symbols.contains_key(&name))
            {
                name = format!("{key} ({n})");
                n += 1;
            }
            let mut clone = symbol.clone();
            if name != key {
                clone.name = name.clone();
            }
            symbols.insert(name.clone(), clone);
            renamed.insert(key, name.clone());
            item.symbol_name = name;
        }
        self.stop_playback();
        self.save_undo_state();
        self.reset_edit_targets();
        self.layer_preview_cache.clear();
        self.layer_filter.clear();
        self.project.library_symbols.extend(symbols);
        let end = layer.end_frame();
        self.project.layers.insert(0, layer);
        self.active_layer_idx = 0;
        self.commit_timeline_duration(end);
        if !self.loop_enabled {
            self.loop_end_frame = self.timeline_length;
        }
        self.current_frame = self.current_frame.min(end).max(1);
        if end > 1 {
            self.workspace_mode = WorkspaceMode::AnimationStudio;
        }
        self.has_unsaved_changes = true;
        self.status_message = tr(
            lang,
            "Recovered as a new layer. Ctrl+Z to undo.",
            "اللير رجع كنسخة جديدة. تقدر تتراجع.",
        );
        Ok(())
    }
}

pub(crate) fn version_controls(
    ui: &mut egui::Ui,
    b: &mut Browser,
    lang: AppLang,
    can_save: bool,
    pending: bool,
) -> Option<String> {
    let t = |en: &str, ar: &str| tr(lang, en, ar);
    let mut save = None;
    if can_save {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut b.title)
                    .hint_text(t("Version name", "اسم النسخة"))
                    .char_limit(32)
                    .desired_width(192.),
            );
            if ui
                .add_enabled(
                    !pending && !b.title.trim().is_empty(),
                    egui::Button::new(t("Save version", "حفظ نسخة")),
                )
                .clicked()
            {
                save = Some(std::mem::take(&mut b.title).trim().to_owned());
                b.query.clear();
                b.notice.clear();
                b.selected = None;
            }
        });
    }
    if pending || b.busy.is_some() {
        ui.spinner();
    }
    if !b.notice.is_empty() {
        ui.label(&b.notice);
    }
    ui.add(
        egui::TextEdit::singleline(&mut b.query)
            .hint_text(t("Search versions", "بحث بالاسم"))
            .desired_width(f32::INFINITY),
    );
    save
}

pub(crate) fn layers(
    ui: &mut egui::Ui,
    b: &Browser,
    lang: AppLang,
    canvas: (u32, u32),
) -> Option<usize> {
    let (path, p) = b.selected.as_ref()?;
    let label = path
        .file_stem()?
        .to_str()?
        .splitn(5, '-')
        .nth(4)
        .unwrap_or_default();
    let t = |en: &str, ar: &str| tr(lang, en, ar);
    ui.separator();
    if !label.is_empty() {
        ui.strong(crate::fix_ar(label));
    }
    ui.label(format!(
        "{}   ·   {} × {}  ·  {} fps",
        t("Restore as new layer", "استرجاع كلير جديد"),
        p.width,
        p.height,
        p.fps
    ));
    if canvas != (p.width, p.height) {
        ui.label(t(
            "Canvas sizes differ. Positions will be preserved.",
            "مقاس اللوحتين مختلف، أماكن العناصر هتفضل زي ما هي.",
        ));
    }
    let mut take = None;
    egui::ScrollArea::vertical()
        .id_salt("restore_one_layer")
        .max_height(132.)
        .show(ui, |ui| {
            for (idx, l) in p
                .layers
                .iter()
                .enumerate()
                .filter(|(_, l)| !l.is_guide && !l.is_pose_rig && !l.is_perspective_guide())
            {
                ui.horizontal(|ui| {
                    if ui.button(t("Add", "إضافة")).clicked() {
                        take = Some(idx);
                    }
                    ui.label(crate::fix_ar(&l.name));
                    ui.weak(format!(
                        "{}  ·  {} {}",
                        l.keyframes.len(),
                        l.end_frame(),
                        t("frames", "فريم")
                    ));
                });
            }
        });
    take
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identical_autosaves_are_skipped_but_missing_files_and_edits_are_saved() {
        let path = std::env::temp_dir().join(format!("stick-dedup-{}.stick", std::process::id()));
        let mut calls = 0;
        let mut write = |p: &AniProject, _: &str| {
            calls += 1;
            std::fs::write(&path, p.width.to_string()).unwrap();
            Ok(path.clone())
        };
        let mut p = AniProject::default();
        let mut previous = None;
        for i in 0..5 {
            if i == 2 {
                p.width += 1;
            }
            if i == 3 {
                std::fs::remove_file(&path).unwrap();
            }
            previous = Some(save_version(&p, "test".into(), previous, &mut write).unwrap());
        }
        assert_eq!(calls, 3);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn single_layer_copy_preserves_symbols_timing_and_undo() {
        let mut a = StickApp::new(&egui::Context::default());
        a.workspace_mode = WorkspaceMode::AnimationStudio;
        a.config.sound_effects_enabled = false;
        let mut old = a.project.clone();
        let mut symbol: crate::project::Symbol = serde_json::from_str("{}").unwrap();
        a.project
            .library_symbols
            .insert("ball".into(), symbol.clone());
        symbol.nested_total_frames = 15;
        old.library_symbols.insert("ball".into(), symbol);
        let layer = &mut old.layers[0];
        layer
            .keyframes
            .entry(1)
            .or_default()
            .symbol_instances
            .push(serde_json::from_str(r#"{"symbol_name":"ball"}"#).unwrap());
        layer.exposure_end = 42;
        layer.room_key = 55;
        let before = a.project.clone();
        a.import_version_layer(&old, 0).unwrap();
        let name = &a.project.layers[0].keyframes[&1].symbol_instances[0].symbol_name;
        assert_ne!(name, "ball");
        assert_eq!(a.project.library_symbols[name].nested_total_frames, 15);
        assert_eq!(a.project.layers[1], before.layers[0]);
        assert_eq!(a.project.layers[0].room_key, 0);
        assert_eq!(a.timeline_length, 42);
        a.undo();
        assert_eq!(a.project, before);
        a.redo();
        assert_eq!(a.project.layers.len(), 2);
    }
}
