//! Pressure only. egui owns pointer position, buttons, focus and capture.
//! Native packets must never enqueue another click or draw a second stroke.
use egui::{Event, Pos2};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Backend {
    #[default]
    Auto,
    Wintab,
    System,
}

#[cfg(any(windows, test))]
fn normalized(raw: i32, lo: i32, hi: i32) -> Option<f32> {
    if hi <= lo || raw < lo || raw > hi {
        return None;
    }
    Some(((raw as i64 - lo as i64) as f64 / (hi as i64 - lo as i64) as f64) as f32)
}

#[cfg(any(windows, test))]
fn reading(
    id: u64,
    phase: egui::TouchPhase,
    pixels: [i32; 2],
    scale: f32,
    pressure: f32,
    age: std::time::Duration,
) -> Option<Event> {
    if !(scale > 0.0 && scale.is_finite() && (0.0..=1.0).contains(&pressure))
        || age > std::time::Duration::from_millis(150)
    {
        return None;
    }
    Some(Event::Touch {
        device_id: egui::TouchDeviceId(u64::MAX),
        id: egui::TouchId(id),
        phase,
        pos: egui::pos2(pixels[0] as f32 / scale, pixels[1] as f32 / scale),
        force: Some(pressure),
    })
}

#[cfg(windows)]
mod native;

#[derive(Default)]
pub struct Input {
    #[cfg(windows)]
    driver: Option<native::Driver>,
}

impl Input {
    #[cfg(windows)]
    pub fn poll(
        &mut self,
        frame: &eframe::Frame,
        backend: Backend,
        scale: f32,
        focused: bool,
        pointer: Option<Pos2>,
        down: bool,
    ) -> Vec<Event> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if !focused || backend == Backend::System {
            self.driver = None;
            return Vec::new();
        }
        let Ok(handle) = frame.window_handle() else {
            return Vec::new();
        };
        let RawWindowHandle::Win32(win) = handle.as_raw() else {
            return Vec::new();
        };
        let hwnd = win.hwnd.get() as usize;
        if !self
            .driver
            .as_ref()
            .is_some_and(|d| d.matches(hwnd, backend))
        {
            self.driver = None;
            self.driver = Some(native::Driver::open(hwnd, backend));
        }
        self.driver.as_mut().unwrap().poll(scale, pointer, down)
    }

    #[cfg(not(windows))]
    pub fn poll(
        &mut self,
        _: &eframe::Frame,
        _: Backend,
        _: f32,
        _: bool,
        _: Option<Pos2>,
        _: bool,
    ) -> Vec<Event> {
        Vec::new()
    }

    pub fn source(&self) -> &'static str {
        #[cfg(windows)]
        if let Some(d) = &self.driver {
            return d.source();
        }
        "egui"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::TouchPhase::*;
    use std::time::Duration;
    #[test]
    fn tablet_axis_ranges_and_invalid_values() {
        for (min, max) in [(0, 1024), (1, 8191), (0, 2048)] {
            assert_eq!(normalized(min, min, max), Some(0.));
            assert_eq!(normalized(max, min, max), Some(1.));
            assert_eq!(normalized((min + max) / 2, min, max), Some(0.5));
            assert_eq!(normalized(max + 1, min, max), None);
        }
        assert_eq!(normalized(5, 5, 5), None);
    }
    #[test]
    fn high_dpi_contacts_lighten_and_do_not_change_mouse_pressure() {
        let mut tracker = crate::stylus::TouchPressureTracker::default();
        let pos = egui::pos2(150., 60.);
        let packet =
            |phase, pressure| reading(31, phase, [225, 90], 1.5, pressure, Duration::ZERO).unwrap();
        let events = [packet(Start, 0.75), packet(Move, 0.25)];
        assert_eq!(
            crate::stylus::ContactForces::read(&events).at(pos),
            Some(0.25)
        );
        let v = tracker.update(&events, Some(pos), true);
        assert!(v > 0.25 && v < 0.75);
        assert_eq!(tracker.update(&[packet(End, 0.)], Some(pos), false), 0.);
        assert_eq!(tracker.update(&[], Some(pos), true), 1.);
        assert_eq!(tracker.update(&events, Some(egui::Pos2::ZERO), true), 1.);
        assert!(reading(0, Move, [0, 0], 1., 0.3, Duration::from_secs(1)).is_none());
        assert!(reading(0, Move, [0, 0], 0., 0.3, Duration::ZERO).is_none());
        assert!(reading(0, Move, [0, 0], 1., f32::NAN, Duration::ZERO).is_none());
    }
}
