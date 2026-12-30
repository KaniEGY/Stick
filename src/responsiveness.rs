//! Observe in-progress UI passes only. An idle/minimized window isn't a hang.
//! Fixed operation labels only. Never collect paths, artwork or member data.
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use std::sync::atomic::{AtomicU64, Ordering};
static OUT_MS: AtomicU64 = AtomicU64::new(0);
static UI_MS: AtomicU64 = AtomicU64::new(0);
pub(crate) fn queue_delay(outbound: bool, age: Duration) {
    let delay = if outbound { &OUT_MS } else { &UI_MS };
    delay.fetch_max(age.as_millis() as u64, Ordering::Relaxed);
}
fn queue_stats() -> String {
    format!(
        "process_peak_sender_ms={} process_peak_inbox_ms={}",
        OUT_MS.load(Ordering::Relaxed),
        UI_MS.load(Ordering::Relaxed)
    )
}

#[derive(Clone, Copy)]
struct Sample {
    start: Instant,
    stage: &'static str,
    online: bool,
    drawing: bool,
    reported: bool,
}
impl Sample {
    fn summary(self, now: Instant) -> String {
        format!(
            "stage={} online={} drawing={} elapsed_ms={}",
            self.stage,
            self.online,
            self.drawing,
            now.saturating_duration_since(self.start).as_millis()
        )
    }
    fn overdue(&mut self, now: Instant) -> bool {
        if self.reported || now.saturating_duration_since(self.start) < Duration::from_secs(3) {
            return false;
        }
        self.reported = true;
        true
    }
}

static CURRENT: OnceLock<Mutex<Option<Sample>>> = OnceLock::new();

pub(crate) fn install() {
    let Some(root) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::PathBuf::from(root).join("Stick");
    let active = CURRENT.get_or_init(|| Mutex::new(None));
    // Don't hold the shared state during any I/O. One bounded local report
    // per slow pass, even if the graphics driver never returns.
    let _ = std::thread::Builder::new()
        .name("Stick UI monitor".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let now = Instant::now();
            let slow = active.lock().ok().and_then(|mut current| {
                let sample = current.as_mut()?;
                sample.overdue(now).then_some(*sample)
            });
            if let Some(sample) = slow {
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(
                    dir.join("last-slow-ui.txt"),
                    format!(
                        "Stick {} / slow UI pass\n{}\n{}\n{:?}\n",
                        crate::updater::embedded_build_version(),
                        sample.summary(now),
                        queue_stats(),
                        SystemTime::now()
                    ),
                );
            }
        });
}
pub(crate) struct Pass;
impl Drop for Pass {
    fn drop(&mut self) {
        if let Some(mut active) = CURRENT.get().and_then(|m| m.lock().ok()) {
            *active = None;
        }
    }
}
pub(crate) fn begin(online: bool, drawing: bool) -> Pass {
    if let Some(mut active) = CURRENT.get().and_then(|m| m.lock().ok()) {
        *active = Some(Sample {
            start: Instant::now(),
            stage: "update",
            online,
            drawing,
            reported: false,
        });
    }
    Pass
}
/// For synchronous dialogs on the UI thread only. Waiting for a person
/// to choose a file shouldn't overwrite a genuine stall report.
pub(crate) fn dialog<T>(show: impl FnOnce() -> T) -> T {
    let paused = CURRENT.get().and_then(|m| m.lock().ok()?.take());
    let result = show();
    if let Some(mut sample) = paused {
        sample.start = Instant::now();
        if let Some(mut active) = CURRENT.get().and_then(|m| m.lock().ok()) {
            *active = Some(sample);
        }
    }
    result
}
pub(crate) fn stage(name: &'static str) {
    if let Some(mut active) = CURRENT.get().and_then(|m| m.lock().ok()) {
        if let Some(s) = active.as_mut() {
            s.stage = name;
        }
    }
}
pub(crate) fn snapshot() -> String {
    let state = CURRENT
        .get()
        .and_then(|m| m.try_lock().ok())
        .and_then(|active| active.map(|s| s.summary(Instant::now())))
        .unwrap_or_else(|| "outside UI pass".into());
    format!("{state}\n{}", queue_stats())
}

#[test]
fn one_report_per_blocked_ui_pass_and_none_for_fast_passes() {
    let t = Instant::now();
    let mut sample = Sample {
        start: t,
        stage: "canvas",
        online: true,
        drawing: true,
        reported: false,
    };
    assert!(!sample.overdue(t + Duration::from_millis(2999)));
    assert!(sample.overdue(t + Duration::from_secs(3)));
    assert!(!sample.overdue(t + Duration::from_secs(30)));
    assert_eq!(
        sample.summary(t + Duration::from_secs(4)),
        "stage=canvas online=true drawing=true elapsed_ms=4000"
    );
}
