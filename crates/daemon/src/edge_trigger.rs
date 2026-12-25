//! The screen-edge trigger: the pointer resting at a chosen edge or corner
//! opens the popup for the window in front. The pointer is polled, only
//! while the setting is on: no input hook and no grab.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use clipmonger_core::config::PopupConfig;
use clipmonger_platform::types::PointerSample;

use crate::DaemonState;

/// How often the pointer is read while the setting is on.
const SAMPLE_EVERY: Duration = Duration::from_millis(100);
/// How long until a display that could not be opened is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// How close to the edge counts, in pixels.
const ZONE: i32 = 2;
/// A resting pointer may move this far before the time starts again.
const SLACK: i64 = 8;

/// The platform's view of the pointer, read on the trigger's thread.
pub(crate) trait Sampler {
    /// `None` when it cannot be read any more.
    fn sample(&mut self) -> Option<PointerSample>;
    /// Whether a full-screen window is in front. Asked only while the
    /// pointer is in the zone.
    fn fullscreen(&mut self) -> bool;
}

/// Opens the sampler; runs on the trigger's thread.
pub(crate) type Open = Box<dyn FnMut() -> Option<Box<dyn Sampler>> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    /// The sides the pointer must touch, all of them; empty is off.
    sides: &'static [Side],
    delay: Duration,
}

impl Settings {
    fn from(popup: &PopupConfig) -> Self {
        let sides: &'static [Side] = match popup.edge_trigger.as_str() {
            "top" => &[Side::Top],
            "bottom" => &[Side::Bottom],
            "left" => &[Side::Left],
            "right" => &[Side::Right],
            "top_left" => &[Side::Top, Side::Left],
            "top_right" => &[Side::Top, Side::Right],
            "bottom_left" => &[Side::Bottom, Side::Left],
            "bottom_right" => &[Side::Bottom, Side::Right],
            _ => &[],
        };
        let delay = Duration::from_millis(u64::from(popup.edge_delay_ms.clamp(100, 5000)));
        Self { sides, delay }
    }
}

/// Whether `(x, y)` is at all of `sides` of the monitor it is on. An edge
/// another monitor continues past does not stop the pointer and is no edge.
fn in_zone(sides: &[Side], x: i32, y: i32, monitors: &[(i32, i32, i32, i32)]) -> bool {
    let on = |x: i32, y: i32| {
        monitors.iter().copied().find(|&(mx, my, w, h)| {
            x >= mx && x < mx.saturating_add(w) && y >= my && y < my.saturating_add(h)
        })
    };
    let Some((mx, my, w, h)) = on(x, y) else {
        return false;
    };
    !sides.is_empty()
        && sides.iter().all(|side| {
            let (distance, beyond) = match side {
                Side::Left => (x - mx, (mx - 1, y)),
                Side::Right => (mx + w - 1 - x, (mx + w, y)),
                Side::Top => (y - my, (x, my - 1)),
                Side::Bottom => (my + h - 1 - y, (x, my + h)),
            };
            distance <= ZONE && on(beyond.0, beyond.1).is_none()
        })
}

fn near(a: (i32, i32), b: (i32, i32)) -> bool {
    let (dx, dy) = (i64::from(a.0 - b.0), i64::from(a.1 - b.1));
    dx * dx + dy * dy <= SLACK * SLACK
}

/// What the pointer has done since it last was outside the zone.
#[derive(Clone, Copy, Debug, Default)]
enum Visit {
    #[default]
    Outside,
    Resting {
        at: (i32, i32),
        since: Instant,
    },
    /// Fired or disarmed: nothing more until the pointer leaves.
    Spent,
}

impl Visit {
    /// One sample; `at` is the pointer while it is in the zone. True when the
    /// popup is to open now.
    fn step(
        &mut self,
        now: Instant,
        at: Option<(i32, i32)>,
        blocked: impl FnOnce() -> bool,
        delay: Duration,
    ) -> bool {
        let Some(at) = at else {
            *self = Self::Outside;
            return false;
        };
        if matches!(self, Self::Spent) {
            return false;
        }
        if blocked() {
            *self = Self::Spent;
            return false;
        }
        match *self {
            Self::Resting { at: from, since } if near(from, at) => {
                if now.saturating_duration_since(since) < delay {
                    return false;
                }
                *self = Self::Spent;
                true
            }
            _ => {
                *self = Self::Resting { at, since: now };
                false
            }
        }
    }
}

/// The way to the running thread; nothing to do while there is none.
#[derive(Default)]
pub(crate) struct Control(Mutex<Option<Sender<Settings>>>);

impl Control {
    pub(crate) fn configure(&self, popup: &PopupConfig) {
        if let Ok(slot) = self.0.lock() {
            if let Some(thread) = slot.as_ref() {
                let _ = thread.send(Settings::from(popup));
            }
        }
    }
}

impl DaemonState {
    /// Start the screen-edge trigger (call once at startup). A Wayland
    /// session has none: a program cannot read the pointer there.
    pub fn start_edge_trigger(self: &Arc<Self>) {
        if let Some(open) = platform_sampler() {
            self.start_edge_trigger_with(open, |state| {
                state.trigger_popup(crate::popup::PopupSource::CliRequest);
            });
        }
    }

    pub(crate) fn start_edge_trigger_with(
        self: &Arc<Self>,
        open: Open,
        fire: impl Fn(&DaemonState) + Send + 'static,
    ) {
        let (settings, changes) = std::sync::mpsc::channel();
        // Held while the config is read, so that a change cannot slip between
        // reading it and listening for the next one.
        let Ok(mut slot) = self.edge_trigger.0.lock() else {
            return;
        };
        if let Ok(config) = self.config.lock() {
            let _ = settings.send(Settings::from(&config.popup));
        }
        let state = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("edge-trigger".into())
            .spawn(move || run(&changes, &state, open, fire));
        if spawned.is_ok() {
            *slot = Some(settings);
        }
    }
}

/// Until the daemon state is gone. While the setting is off the thread only
/// waits for a change: no timer, no wake-ups.
fn run(
    changes: &Receiver<Settings>,
    state: &Weak<DaemonState>,
    mut open: Open,
    fire: impl Fn(&DaemonState),
) {
    let mut settings = Settings {
        sides: &[],
        delay: Duration::ZERO,
    };
    let mut sampler: Option<Box<dyn Sampler>> = None;
    let mut retry_at = Instant::now();
    let mut visit = Visit::default();
    loop {
        let change = if settings.sides.is_empty() {
            sampler = None;
            retry_at = Instant::now();
            changes.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            changes.recv_timeout(SAMPLE_EVERY)
        };
        match change {
            Ok(next) => {
                // Every config change arrives here: only one of these
                // settings starts the visit again.
                if next != settings {
                    settings = next;
                    visit = Visit::default();
                }
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if sampler.is_none() && Instant::now() >= retry_at {
            sampler = open();
            retry_at = Instant::now() + RETRY_AFTER;
        }
        let Some(reader) = sampler.as_mut() else {
            continue;
        };
        let Some(pointer) = reader.sample() else {
            sampler = None;
            continue;
        };
        let at = in_zone(settings.sides, pointer.x, pointer.y, &pointer.monitors)
            .then_some((pointer.x, pointer.y));
        let blocked = || pointer.button_down || reader.fullscreen();
        if visit.step(Instant::now(), at, blocked, settings.delay) {
            let Some(state) = state.upgrade() else {
                return;
            };
            fire(&state);
        }
    }
}

#[cfg(linux_x11)]
impl Sampler for clipmonger_backend_x11::pointer::Pointer {
    fn sample(&mut self) -> Option<PointerSample> {
        clipmonger_backend_x11::pointer::Pointer::sample(self)
    }

    fn fullscreen(&mut self) -> bool {
        self.fullscreen_in_front()
    }
}

#[cfg(linux_x11)]
fn platform_sampler() -> Option<Open> {
    // Under Wayland `DISPLAY` names XWayland, which sees the pointer only
    // over its own windows.
    crate::x11_session().then(|| -> Open {
        Box::new(|| {
            clipmonger_backend_x11::pointer::Pointer::connect(None)
                .map(|pointer| Box::new(pointer) as Box<dyn Sampler>)
        })
    })
}

/// Windows and macOS: plain calls with nothing to keep open.
#[cfg(any(all(windows, feature = "backend-windows"), macos_backend))]
struct Desktop;

#[cfg(any(all(windows, feature = "backend-windows"), macos_backend))]
impl Sampler for Desktop {
    fn sample(&mut self) -> Option<PointerSample> {
        // A query that fails now and then (the secure desktop) is a sample
        // with no monitor, not the end of the sampler.
        Some(desktop::sample().unwrap_or_default())
    }

    fn fullscreen(&mut self) -> bool {
        desktop::fullscreen_in_front()
    }
}

#[cfg(macos_backend)]
use clipmonger_backend_macos::pointer as desktop;
#[cfg(all(windows, feature = "backend-windows"))]
use clipmonger_backend_windows::pointer as desktop;

#[cfg(any(all(windows, feature = "backend-windows"), macos_backend))]
#[allow(clippy::unnecessary_wraps)] // X11 has none under Wayland
fn platform_sampler() -> Option<Open> {
    Some(Box::new(|| {
        desktop::init_thread();
        Some(Box::new(Desktop) as Box<dyn Sampler>)
    }))
}

#[cfg(not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)))]
fn platform_sampler() -> Option<Open> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &[(i32, i32, i32, i32)] = &[(0, 0, 1920, 1080)];

    fn settings(name: &str, delay_ms: u32) -> Settings {
        Settings::from(&PopupConfig {
            edge_trigger: name.to_string(),
            edge_delay_ms: delay_ms,
            ..PopupConfig::default()
        })
    }

    fn zone(name: &str, x: i32, y: i32, monitors: &[(i32, i32, i32, i32)]) -> bool {
        in_zone(settings(name, 500).sides, x, y, monitors)
    }

    #[test]
    fn each_edge_reaches_two_pixels_in() {
        for (name, inside, outside) in [
            ("left", (2, 500), (3, 500)),
            ("right", (1917, 500), (1916, 500)),
            ("top", (900, 2), (900, 3)),
            ("bottom", (900, 1077), (900, 1076)),
        ] {
            assert!(zone(name, inside.0, inside.1, ONE), "{name}");
            assert!(!zone(name, outside.0, outside.1, ONE), "{name}");
        }
    }

    #[test]
    fn a_corner_needs_both_of_its_edges() {
        for (name, x, y) in [
            ("top_left", 0, 0),
            ("top_right", 1919, 0),
            ("bottom_left", 0, 1079),
            ("bottom_right", 1919, 1079),
        ] {
            assert!(zone(name, x, y, ONE), "{name}");
            assert!(!zone(name, 900, y, ONE), "{name}");
            assert!(!zone(name, x, 500, ONE), "{name}");
        }
    }

    #[test]
    fn an_edge_another_monitor_continues_past_is_no_edge() {
        // The second monitor is shorter: below it the first one's edge stays.
        let two = [(0, 0, 960, 1080), (960, 0, 960, 600)];
        assert!(!zone("right", 959, 500, &two));
        assert!(zone("right", 959, 800, &two));
        assert!(zone("right", 1919, 500, &two));
        assert!(!zone("left", 960, 500, &two));
        assert!(!zone("top_right", 959, 0, &two));
        assert!(zone("top_right", 1919, 0, &two));
    }

    #[test]
    fn monitors_left_of_and_above_the_main_one_have_negative_places() {
        let left = [(-1280, -200, 1280, 1024), (0, 0, 1920, 1080)];
        assert!(zone("top_left", -1280, -200, &left));
        assert!(zone("left", -1279, 300, &left));
        assert!(!zone("left", 0, 300, &left));
        assert!(!zone("left", -640, 300, &left));
    }

    #[test]
    fn off_and_unknown_names_have_no_zone() {
        for name in ["off", "", "middle"] {
            assert!(!zone(name, 0, 0, ONE), "{name}");
        }
        assert!(!zone("left", 5000, 5, ONE), "a pointer on no monitor");
    }

    #[test]
    fn the_delay_is_clamped() {
        assert_eq!(settings("top", 0).delay, Duration::from_millis(100));
        assert_eq!(settings("top", 90_000).delay, Duration::from_millis(5000));
    }

    /// `(at ms, position in the zone, blocked)`.
    type Step = (u64, Option<(i32, i32)>, bool);

    /// Steps a visit on a clock of its own;
    /// the times it fired.
    fn fired(samples: &[Step]) -> Vec<u64> {
        let start = Instant::now();
        let mut visit = Visit::default();
        samples
            .iter()
            .filter(|(ms, at, blocked)| {
                visit.step(
                    start + Duration::from_millis(*ms),
                    *at,
                    || *blocked,
                    Duration::from_millis(500),
                )
            })
            .map(|(ms, ..)| *ms)
            .collect()
    }

    const AT: Option<(i32, i32)> = Some((0, 100));

    #[test]
    fn it_fires_once_after_the_delay_and_again_after_leaving() {
        assert_eq!(
            fired(&[
                (0, AT, false),
                (499, AT, false),
                (500, AT, false),
                (2000, AT, false),
                (2100, None, false),
                (2200, AT, false),
                (2700, AT, false),
            ]),
            [500, 2700]
        );
    }

    #[test]
    fn moving_more_than_eight_pixels_starts_the_time_again() {
        assert_eq!(
            fired(&[
                (0, AT, false),
                (400, Some((0, 108)), false),
                (500, AT, false)
            ]),
            [500]
        );
        assert_eq!(
            fired(&[
                (0, AT, false),
                (400, Some((0, 109)), false),
                (500, Some((0, 109)), false),
                (900, Some((0, 109)), false),
            ]),
            [900]
        );
    }

    #[test]
    fn a_button_or_a_full_screen_window_disarms_until_the_pointer_leaves() {
        for blocked_at in [0, 300] {
            let at = |ms| (ms, AT, ms == blocked_at);
            assert_eq!(
                fired(&[at(0), at(300), at(600), at(2000)]),
                Vec::<u64>::new(),
                "blocked at {blocked_at}"
            );
        }
        assert_eq!(
            fired(&[
                (0, AT, true),
                (100, None, false),
                (200, AT, false),
                (700, AT, false)
            ]),
            [700]
        );
    }

    #[test]
    fn nothing_is_asked_about_outside_the_zone_or_after_it_fired() {
        let start = Instant::now();
        let mut visit = Visit::default();
        assert!(!visit.step(start, None, || panic!("outside"), Duration::ZERO));
        assert!(!visit.step(start, AT, || false, Duration::from_millis(100)));
        assert!(visit.step(
            start + Duration::from_millis(100),
            AT,
            || false,
            Duration::from_millis(100)
        ));
        assert!(!visit.step(start, AT, || panic!("spent"), Duration::ZERO));
    }
}
