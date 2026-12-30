//! The renderer finishes its current pass before we clear member textures.
//! Handoff can wait for a peer for several seconds, but never on the UI thread.
use crate::{StickApp, WorkspaceMode};
use egui::Context;
use std::{thread::JoinHandle, time::Duration};

#[derive(Default)]
pub(crate) struct Departure {
    requested: bool,
    job: Option<JoinHandle<Result<bool, String>>>,
}
impl Departure {
    pub fn request(&mut self, ctx: &Context) {
        self.requested = true;
        ctx.request_repaint();
    }
    pub fn busy(&self) -> bool {
        self.requested || self.job.is_some()
    }
    pub fn finish(&mut self) -> Result<bool, String> {
        self.job.take().map_or(Ok(false), |handle| {
            handle.join().map_err(|_| "Room transfer interrupted")?
        })
    }
}

impl StickApp {
    pub(crate) fn poll_departure(&mut self, ctx: &Context) {
        if self.departure.job.is_some() {
            if self.departure.job.as_ref().is_some_and(|j| j.is_finished()) {
                if let Err(e) = self.departure.finish() {
                    self.handoff_error(e);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
            return;
        }
        if !std::mem::take(&mut self.departure.requested) {
            return;
        }
        crate::responsiveness::stage("leave");
        self.stop_playback();
        if self.current_stroke.is_some() {
            self.finish_freehand_stroke(None, ctx.input(|i| i.time));
            self.canvas_primary_capture = false;
        }
        if let Some(session) = self.online_session.take() {
            session.set_mic(false);
            session.set_hearing(false);
            if session.can_draw() && self.project.layers.iter().any(|l| l.room_key == 0) {
                crate::owned_layers::assign(&mut self.project, session.member_id());
            }
            if let Err(e) = session.sync_local_changes(&self.project) {
                self.handoff_error(e);
            }
            match std::thread::Builder::new()
                .name("Stick leave".into())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || {
                    let result = session.handoff_before_leave();
                    drop(session);
                    result
                }) {
                Ok(job) => {
                    self.departure.job = Some(job);
                    ctx.request_repaint_after(Duration::from_millis(40));
                }
                Err(e) => self.handoff_error(e.to_string()),
            }
            self.detach_room_history();
        }
        self.leave_online_session();
        self.online_enabled = false;
        self.online_discovery = None;
        self.online_remote_info = None;
        self.online_rooms.clear();
        self.online_password.clear();
        self.workspace_mode = WorkspaceMode::Launcher;
    }
    fn handoff_error(&mut self, e: String) {
        self.project_notice_title = crate::tr(self.config.lang, "Room transfer", "تسليم الغرفة");
        self.project_notice_body = format!(
            "{}\n{e}",
            crate::tr(
                self.config.lang,
                "The project is still open locally. Room transfer was incomplete.",
                "المشروع لسه مفتوح عندك. تسليم الغرفة ما اكتملش."
            )
        );
        self.show_project_notice = true;
    }
}

fn record_crash(dir: &std::path::Path, message: &str) {
    // Best effort only. Never wait on a lock or panic from a panic hook.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_write) = WRITING.try_lock() else { return };
    let path = |n| if n == 0 {
        dir.join("last-crash.txt")
    } else {
        dir.join(format!("last-crash-{n}.txt"))
    };
    for n in (1..=4).rev() {
        let _ = std::fs::rename(path(n - 1), path(n));
    }
    let _ = std::fs::write(path(0), message);
}

pub(crate) fn install_diagnostics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Fixed UI labels and a source location only.
        if let (Some(root), Some(loc)) = (std::env::var_os("LOCALAPPDATA"), info.location()) {
            let dir = std::path::PathBuf::from(root).join("Stick");
            if std::fs::create_dir_all(&dir).is_ok() {
                let file = std::path::Path::new(loc.file())
                    .file_name()
                    .unwrap_or_default();
                record_crash(
                    &dir,
                    &format!(
                        "Stick {}\n{}:{}:{}\n{}\n{:?}\n",
                        crate::updater::embedded_build_version(),
                        file.to_string_lossy(),
                        loc.line(),
                        loc.column(),
                        crate::responsiveness::snapshot(),
                        std::time::SystemTime::now()
                    ),
                );
            }
        }
        previous(info);
    }));
}

#[test]
fn crash_diagnostics_keep_the_most_recent_five_records() {
    let root = std::env::temp_dir().join(format!("stick-crash-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for n in 1..=8 {
        record_crash(&root, &format!("Test {n}"));
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 5);
    assert_eq!(std::fs::read_to_string(root.join("last-crash.txt")).unwrap(), "Test 8");
    for n in 1..=4 {
        assert_eq!(std::fs::read_to_string(root.join(format!("last-crash-{n}.txt"))).unwrap(), format!("Test {}", 8-n));
    }
    std::fs::remove_dir_all(root).unwrap();
}
