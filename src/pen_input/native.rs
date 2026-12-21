//! UI-thread Windows pen readers. Never keep a pointer to the app in a WndProc.
use super::{normalized, reading, Backend, Event, Pos2};
use egui::TouchPhase;
use std::{cell::RefCell, collections::VecDeque, time::Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Input::Pointer::{
            GetPointerPenInfo, POINTER_FLAG_CANCELED, POINTER_FLAG_INCONTACT, POINTER_FLAG_PRIMARY,
            POINTER_PEN_INFO,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            PEN_MASK_PRESSURE, WM_KILLFOCUS, WM_NCDESTROY, WM_POINTERDOWN, WM_POINTERUP,
            WM_POINTERUPDATE,
        },
    },
};

mod wintab;

struct Sample {
    id: u64,
    phase: TouchPhase,
    pixels: [i32; 2],
    pressure: f32,
    when: Instant,
}
const HOOK: usize = 0x53544943;
thread_local! {
    static SAMPLES: RefCell<VecDeque<Sample>> = const { RefCell::new(VecDeque::new()) };
}
fn clear() {
    let _ = SAMPLES.try_with(|q| {
        if let Ok(mut q) = q.try_borrow_mut() {
            q.clear()
        }
    });
}

unsafe extern "system" fn pen_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
            let id = (wp & 0xffff) as u32;
            let mut info: POINTER_PEN_INFO = std::mem::zeroed();
            if GetPointerPenInfo(id, &mut info) != 0
                && info.pointerInfo.pointerFlags & POINTER_FLAG_PRIMARY != 0
            {
                let flags = info.pointerInfo.pointerFlags;
                let ended = msg == WM_POINTERUP || flags & POINTER_FLAG_CANCELED != 0;
                let mut pos = info.pointerInfo.ptPixelLocation;
                let pressure = if ended {
                    Some(0.)
                } else if info.penMask & PEN_MASK_PRESSURE != 0
                    && flags & POINTER_FLAG_INCONTACT != 0
                {
                    normalized(info.pressure as i32, 0, 1024)
                } else {
                    None
                };
                if let Some(pressure) = pressure.filter(|_| ScreenToClient(hwnd, &mut pos) != 0) {
                    let phase = if ended {
                        TouchPhase::End
                    } else if msg == WM_POINTERDOWN {
                        TouchPhase::Start
                    } else {
                        TouchPhase::Move
                    };
                    let _ = SAMPLES.try_with(|q| {
                        if let Ok(mut q) = q.try_borrow_mut() {
                            if q.len() >= 256 {
                                q.pop_front();
                            }
                            q.push_back(Sample {
                                id: id.into(),
                                phase,
                                pixels: [pos.x, pos.y],
                                pressure,
                                when: Instant::now(),
                            });
                        }
                    });
                }
            }
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(pen_proc), HOOK);
            clear();
        }
        WM_KILLFOCUS => clear(),
        _ => {}
    }
    // winit still receives every message, including pointer down and release.
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub(super) struct Driver {
    window: usize,
    backend: Backend,
    ink: bool,
    tablet: Option<wintab::Tablet>,
    pen_down: bool,
}
impl Driver {
    pub fn matches(&self, window: usize, backend: Backend) -> bool {
        (self.window, self.backend) == (window, backend)
    }
    pub fn open(window: usize, backend: Backend) -> Self {
        clear();
        let tablet = if backend == Backend::Wintab {
            wintab::Tablet::open(window as HWND)
        } else {
            None
        };
        let ink = tablet.is_none()
            && unsafe { SetWindowSubclass(window as HWND, Some(pen_proc), HOOK, 0) != 0 };
        Self {
            window,
            backend,
            ink,
            tablet,
            pen_down: false,
        }
    }
    pub fn source(&self) -> &'static str {
        if self.tablet.is_some() {
            "WinTab"
        } else if self.ink {
            "Windows Ink"
        } else {
            "egui"
        }
    }
    pub fn poll(&mut self, scale: f32, pointer: Option<Pos2>, down: bool) -> Vec<Event> {
        if let Some(t) = &mut self.tablet {
            // The system context tracks the system cursor. Consume even idle packets
            // so a future mouse press cannot reuse the previous pen pressure.
            let value = t.poll();
            if !down {
                self.pen_down = false;
            }
            if let (true, Some(pos), Some(force)) = (down, pointer, value) {
                // Hover packets from a nearby pen must not zero a mouse stroke.
                if !self.pen_down && force == 0. {
                    return Vec::new();
                }
                self.pen_down = true;
                return vec![Event::Touch {
                    device_id: egui::TouchDeviceId(u64::MAX),
                    id: egui::TouchId(0),
                    pos,
                    phase: TouchPhase::Move,
                    force: Some(force),
                }];
            }
            return Vec::new();
        }
        SAMPLES.with(|q| {
            q.borrow_mut()
                .drain(..)
                .filter_map(|s| {
                    reading(s.id, s.phase, s.pixels, scale, s.pressure, s.when.elapsed())
                })
                .collect()
        })
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        if self.ink {
            unsafe {
                RemoveWindowSubclass(self.window as HWND, Some(pen_proc), HOOK);
            }
        }
        clear();
    }
}
