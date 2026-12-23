//! Headless controls for the production native attributes and lifecycle seams.
//! They do not create OS windows or establish compositor behavior.

#[path = "../src/test_dir.rs"]
mod test_dir;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use test_dir::TestDir;

use clipmonger_app_ui::placement::Rect;
use clipmonger_app_ui::runner::geometry::{
    self, GeometryState, GeometryWindow, Lifecycle, MonitorGeometry,
};
use clipmonger_app_ui::runner::window::{prepare_host, settings_builder, SETTINGS_CLASS};
use winit::dpi::{PhysicalPosition, PhysicalSize, Position};

fn fixture() -> (TestDir, PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "cm-geometry-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&path).unwrap();
    let state = path.join("state.json");
    (TestDir(path), state)
}

struct Native {
    size: PhysicalSize<u32>,
    scale: f64,
    position: [i32; 2],
    minimized: bool,
    maximized: bool,
    os_zoomed: Option<bool>,
    fullscreen: bool,
    position_queries: Cell<usize>,
}

impl Native {
    fn normal() -> Self {
        Self {
            size: PhysicalSize::new(1440, 1020),
            scale: 1.5,
            position: [-1800, -150],
            minimized: false,
            maximized: false,
            os_zoomed: Some(false),
            fullscreen: false,
            position_queries: Cell::new(0),
        }
    }
}
impl GeometryWindow for Native {
    fn inner_size(&self) -> PhysicalSize<u32> {
        self.size
    }
    fn outer_size(&self) -> PhysicalSize<u32> {
        PhysicalSize::new(self.size.width + 18, self.size.height + 45)
    }
    fn scale_factor(&self) -> f64 {
        self.scale
    }
    fn is_minimized(&self) -> Option<bool> {
        Some(self.minimized)
    }
    fn is_maximized(&self) -> bool {
        self.maximized
    }
    fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }
    fn outer_position(&self) -> Option<PhysicalPosition<i32>> {
        self.position_queries.set(self.position_queries.get() + 1);
        Some(PhysicalPosition::new(self.position[0], self.position[1]))
    }
    fn is_native_maximized(&self) -> Option<bool> {
        self.os_zoomed
    }
}

fn monitor() -> MonitorGeometry {
    MonitorGeometry {
        bounds: Rect {
            x: -1920,
            y: -200,
            w: 1920,
            h: 1080,
        },
        scale: 1.5,
    }
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 0.001, "{a} != {b}");
}

fn restored(
    state: &GeometryState,
    zoom: f32,
    global: bool,
) -> clipmonger_app_ui::runner::window::PreparedHost {
    restored_in_context(state, &egui::Context::default(), zoom, global)
}

fn restored_in_context(
    state: &GeometryState,
    ctx: &egui::Context,
    zoom: f32,
    global: bool,
) -> clipmonger_app_ui::runner::window::PreparedHost {
    ctx.set_zoom_factor(zoom);
    let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
    output.textures_delta.clear();
    close(f64::from(ctx.zoom_factor()), f64::from(zoom));
    let restore =
        state.normalized_for_restore([960.0, 680.0], &[monitor()], Some(monitor()), global);
    prepare_host(
        ctx,
        settings_builder("Settings", [960.0, 680.0]),
        SETTINGS_CLASS,
        Some(&restore),
    )
}

#[test]
fn native_attributes_survive_close_reopen_and_persisted_reload_at_dpi_and_font_zoom() {
    let (_dir, path) = fixture();
    let mut state = GeometryState::new(Some(path.clone()));
    let mut host = Some(Native::normal());
    state.handle(Lifecycle::Changed, host.as_ref(), true, |message| {
        panic!("{message}")
    });
    assert!(!path.exists(), "drag events must not write on every change");
    state.handle(Lifecycle::Close, host.as_ref(), true, |message| {
        panic!("{message}")
    });
    host.take(); // the runner destroys only the host, retaining GeometryState and Context.
    let surviving_context = egui::Context::default();
    for zoom in [0.8, 1.6, 1.6] {
        let prepared = restored_in_context(&state, &surviving_context, zoom, true);
        let size: PhysicalSize<u32> = prepared.attributes.inner_size.unwrap().to_physical(1.5);
        assert_eq!(size, PhysicalSize::new(1440, 1020));
        assert_eq!(
            prepared.attributes.position,
            Some(Position::Physical(PhysicalPosition::new(-1800, -150)))
        );
        assert!(
            prepared.after_creation.inner_size.is_none(),
            "egui must not reapply size with font zoom"
        );
        assert!(
            prepared.after_creation.position.is_none(),
            "egui must not rescale physical position"
        );
        host = Some(Native {
            size,
            ..Native::normal()
        });
        state.handle(Lifecycle::Close, host.as_ref(), true, |message| {
            panic!("{message}")
        });
        host.take();
    }
    let reloaded = GeometryState::new(Some(path));
    let prepared = restored(&reloaded, 1.6, true);
    assert_eq!(
        prepared
            .attributes
            .inner_size
            .unwrap()
            .to_physical::<u32>(1.5),
        PhysicalSize::new(1440, 1020)
    );
    close(
        f64::from(reloaded.load_for_restore().unwrap().logical_width),
        960.0,
    );
}

#[test]
fn quit_while_settings_open_captures_and_persists_current_normal_host() {
    let (_dir, path) = fixture();
    let mut state = GeometryState::new(Some(path.clone()));
    state.handle(Lifecycle::Exit, Some(&Native::normal()), true, |message| {
        panic!("{message}")
    });
    let stored = geometry::load(&path).unwrap();
    close(f64::from(stored.logical_height), 680.0);
    assert_eq!(
        (stored.physical_x, stored.physical_y),
        (Some(-1800), Some(-150))
    );
}

#[test]
fn event_close_and_quit_keep_last_normal_geometry_for_all_non_normal_states() {
    for lifecycle in [Lifecycle::Changed, Lifecycle::Close, Lifecycle::Exit] {
        for mode in 0..4 {
            let (_dir, path) = fixture();
            let mut state = GeometryState::new(Some(path.clone()));
            state.handle(Lifecycle::Close, Some(&Native::normal()), true, |message| {
                panic!("{message}")
            });
            let before = std::fs::read(&path).unwrap();
            let mut transient = Native {
                size: PhysicalSize::new(2880, 1620),
                position: [0, 0],
                ..Native::normal()
            };
            match mode {
                0 => transient.minimized = true,
                1 => transient.maximized = true,
                2 => transient.fullscreen = true,
                _ => transient.size.width = 0,
            }
            state.handle(lifecycle, Some(&transient), true, |message| {
                panic!("{message}")
            });
            assert_eq!(state.load_for_restore(), geometry::load(&path));
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(transient.position_queries.get(), 0);
        }
    }
}

#[test]
fn wayland_size_only_capture_and_attributes_never_query_or_set_global_position() {
    let (_dir, path) = fixture();
    let mut state = GeometryState::new(Some(path.clone()));
    let native = Native::normal();
    state.handle(Lifecycle::Exit, Some(&native), false, |message| {
        panic!("{message}")
    });
    assert_eq!(
        native.position_queries.get(),
        0,
        "Wayland must never call a global position getter"
    );
    let stored = geometry::load(&path).unwrap();
    assert_eq!((stored.physical_x, stored.physical_y), (None, None));
    let prepared = restored(&state, 1.6, false);
    assert!(prepared.attributes.position.is_none());
    assert!(prepared.after_creation.position.is_none());
    assert_eq!(
        prepared
            .attributes
            .inner_size
            .unwrap()
            .to_physical::<u32>(1.5),
        PhysicalSize::new(1440, 1020)
    );
}

#[test]
fn size_only_and_removed_monitor_restore_clamp_physical_size_with_observed_decorations() {
    for global in [false, true] {
        let mut state = GeometryState::new(None);
        let native = Native {
            size: PhysicalSize::new(12000, 12000),
            position: [i32::MAX, i32::MIN],
            ..Native::normal()
        };
        state.handle(Lifecycle::Changed, Some(&native), global, |message| {
            panic!("{message}")
        });
        let prepared = restored(&state, 1.6, global);
        let physical = prepared
            .attributes
            .inner_size
            .unwrap()
            .to_physical::<u32>(1.5);
        assert_eq!(physical, PhysicalSize::new(1902, 1035)); // plus 18x45 decoration fits 1920x1080.
        if global {
            let Position::Physical(position) = prepared.attributes.position.unwrap() else {
                panic!("physical position required")
            };
            assert_eq!(position, PhysicalPosition::new(-50, -200));
        } else {
            assert!(prepared.attributes.position.is_none());
        }
    }
}

#[test]
fn sibling_write_failure_keeps_previous_file_and_new_memory_and_reports_then_retries() {
    let (_dir, path) = fixture();
    let mut state = GeometryState::new(Some(path.clone()));
    let original = Native::normal();
    state.handle(Lifecycle::Close, Some(&original), true, |message| {
        panic!("{message}")
    });
    let before = std::fs::read(&path).unwrap();
    std::fs::create_dir(path.with_extension("tmp")).unwrap(); // actual sibling-write failure, no permission tricks.
    let changed = Native {
        size: PhysicalSize::new(1200, 900),
        ..Native::normal()
    };
    for lifecycle in [Lifecycle::Close, Lifecycle::Exit] {
        let mut diagnostics = Vec::new();
        state.handle(lifecycle, Some(&changed), true, |message| {
            diagnostics.push(message.to_owned());
        });
        assert_eq!(std::fs::read(&path).unwrap(), before);
        close(
            f64::from(state.load_for_restore().unwrap().logical_width),
            800.0,
        );
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("cannot save Settings window geometry:"));
    }
    // Preserve the failed fixture and remove the obstacle by moving it aside.
    std::fs::rename(
        path.with_extension("tmp"),
        path.with_extension("blocked-sibling"),
    )
    .unwrap();
    state.handle(Lifecycle::Exit, None::<&Native>, true, |message| {
        panic!("{message}")
    });
    close(
        f64::from(geometry::load(&path).unwrap().logical_width),
        800.0,
    );
}

#[test]
fn missing_corrupt_unknown_and_zero_state_restore_default_native_size() {
    for data in [
        None,
        Some("not json"),
        Some(r#"{"version":99,"logical_width":960,"logical_height":680}"#),
        Some(r#"{"version":1,"logical_width":0,"logical_height":680}"#),
    ] {
        let (_dir, path) = fixture();
        if let Some(data) = data {
            std::fs::write(&path, data).unwrap();
        }
        let state = GeometryState::new(Some(path));
        let prepared = restored(&state, 1.6, true);
        assert!(state.load_for_restore().is_none());
        assert_eq!(
            prepared
                .attributes
                .inner_size
                .unwrap()
                .to_physical::<u32>(1.5),
            PhysicalSize::new(1440, 1020)
        );
        assert!(prepared.attributes.position.is_none());
    }
}

#[test]
fn size_only_prefers_primary_monitor_scale_and_unknown_monitor_preserves_native_size() {
    let mut state = GeometryState::new(None);
    state.handle(
        Lifecycle::Changed,
        Some(&Native {
            size: PhysicalSize::new(12000, 12000),
            ..Native::normal()
        }),
        false,
        |message| panic!("{message}"),
    );
    let primary = MonitorGeometry {
        bounds: Rect {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        },
        scale: 2.0,
    };
    let restore =
        state.normalized_for_restore([960.0, 680.0], &[monitor(), primary], Some(primary), false);
    close(restore.logical_size[0], 1271.0);
    close(restore.logical_size[1], 697.5);
    let mut positioned = GeometryState::new(None);
    positioned.handle(
        Lifecycle::Changed,
        Some(&Native {
            size: PhysicalSize::new(12000, 12000),
            position: [i32::MAX, i32::MIN],
            ..Native::normal()
        }),
        true,
        |message| panic!("{message}"),
    );
    let nearest = positioned.normalized_for_restore(
        [960.0, 680.0],
        &[monitor(), primary],
        Some(monitor()),
        true,
    );
    close(nearest.logical_size[0], 1271.0);
    close(nearest.logical_size[1], 697.5);
    assert_eq!(nearest.physical_position, Some([2510, 0]));
    let unknown = state.normalized_for_restore([960.0, 680.0], &[], None, false);
    close(unknown.logical_size[0], 8000.0);
    assert!(unknown.physical_position.is_none());
}

#[test]
fn maximized_changed_disagreement_then_exit_preserves_g3() {
    let (_dir, path) = fixture();
    let g2 = Native {
        size: PhysicalSize::new(1136, 580),
        scale: 1.0,
        position: [230, 123],
        maximized: false,
        os_zoomed: Some(false),
        minimized: false,
        fullscreen: false,
        position_queries: Cell::new(0),
    };
    let mut seed = GeometryState::new(Some(path.clone()));
    seed.handle(Lifecycle::Close, Some(&g2), true, |m| panic!("{m}"));
    assert!(path.exists());
    let persisted_g2 = geometry::load(&path).unwrap();
    assert_eq!(persisted_g2.logical_width, 1136.0);
    assert_eq!(persisted_g2.logical_height, 580.0);
    assert_eq!(persisted_g2.physical_x, Some(230));
    assert_eq!(persisted_g2.physical_y, Some(123));

    let mut state = GeometryState::new(Some(path.clone()));
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1136.0);

    let g3 = Native {
        size: PhysicalSize::new(1280, 720),
        scale: 1.0,
        position: [100, 100],
        maximized: false,
        os_zoomed: Some(false),
        minimized: false,
        fullscreen: false,
        position_queries: Cell::new(0),
    };
    state.handle(Lifecycle::Changed, Some(&g3), true, |m| panic!("{m}"));
    assert_eq!(
        geometry::load(&path).unwrap().logical_width,
        1136.0,
        "Changed must not eagerly write"
    );
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);
    assert_eq!(state.load_for_restore().unwrap().physical_x, Some(100));
    assert_eq!(g3.position_queries.get(), 1);

    let maximized_disagreement = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: false,
        os_zoomed: Some(true),
        minimized: false,
        fullscreen: false,
        position_queries: Cell::new(0),
    };
    state.handle(
        Lifecycle::Changed,
        Some(&maximized_disagreement),
        true,
        |m| panic!("{m}"),
    );

    let maximized_agreed = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: true,
        os_zoomed: Some(true),
        minimized: false,
        fullscreen: false,
        position_queries: Cell::new(0),
    };
    state.handle(Lifecycle::Changed, Some(&maximized_agreed), true, |m| {
        panic!("{m}")
    });
    state.handle(Lifecycle::Exit, Some(&maximized_agreed), true, |m| {
        panic!("{m}")
    });
    let saved = geometry::load(&path).unwrap();
    assert_eq!(saved.logical_width, 1280.0);
    assert_eq!(saved.logical_height, 720.0);
    assert_eq!(saved.physical_x, Some(100));
    assert_eq!(saved.physical_y, Some(100));
    assert_ne!(saved.logical_width, 1136.0);
    assert_ne!(saved.logical_width, 1920.0);
    let reloaded = GeometryState::new(Some(path.clone()));
    assert_eq!(reloaded.load_for_restore().unwrap(), saved);
    assert_eq!(reloaded.load_for_restore().unwrap().physical_x, Some(100));
    assert_eq!(
        maximized_disagreement.position_queries.get(),
        0,
        "rejected maximized must not query position"
    );
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);
    assert_eq!(state.load_for_restore().unwrap().logical_height, 720.0);
    assert_eq!(state.load_for_restore().unwrap().physical_x, Some(100));
    assert_eq!(maximized_agreed.position_queries.get(), 0);
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);
    assert_eq!(maximized_agreed.position_queries.get(), 0);
}

#[test]
fn maximized_close_and_direct_exit_disagreement_preserves_g3() {
    for lifecycle in [Lifecycle::Close, Lifecycle::Exit] {
        let (_dir, path) = fixture();
        let g2 = Native {
            size: PhysicalSize::new(1136, 580),
            scale: 1.0,
            position: [230, 123],
            maximized: false,
            os_zoomed: Some(false),
            ..Native::normal()
        };
        let mut seed = GeometryState::new(Some(path.clone()));
        seed.handle(Lifecycle::Close, Some(&g2), true, |m| panic!("{m}"));
        let mut state = GeometryState::new(Some(path.clone()));
        let g3 = Native {
            size: PhysicalSize::new(1280, 720),
            scale: 1.0,
            position: [100, 100],
            maximized: false,
            os_zoomed: Some(false),
            ..Native::normal()
        };
        state.handle(Lifecycle::Changed, Some(&g3), true, |m| panic!("{m}"));
        assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);
        let maximized_disagreement = Native {
            size: PhysicalSize::new(1920, 1009),
            scale: 1.0,
            position: [-8, -8],
            maximized: false,
            os_zoomed: Some(true),
            ..Native::normal()
        };
        state.handle(lifecycle, Some(&maximized_disagreement), true, |m| {
            panic!("{m}")
        });
        assert_eq!(maximized_disagreement.position_queries.get(), 0);
        let saved = geometry::load(&path).unwrap();
        assert_eq!(
            saved.logical_width, 1280.0,
            "lifecycle {lifecycle:?} must preserve G3"
        );
        assert_eq!(saved.physical_x, Some(100));
    }
}

#[test]
fn cached_true_native_false_restore_still_rejected() {
    let (_dir, path) = fixture();
    let normal = Native {
        size: PhysicalSize::new(1280, 720),
        scale: 1.0,
        position: [100, 100],
        maximized: false,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    let mut state = GeometryState::new(Some(path.clone()));
    state.handle(Lifecycle::Changed, Some(&normal), true, |m| panic!("{m}"));
    state.handle(Lifecycle::Close, Some(&normal), true, |m| panic!("{m}"));
    assert_eq!(geometry::load(&path).unwrap().logical_width, 1280.0);

    let mut state2 = GeometryState::new(Some(path.clone()));
    let restore_disagreement = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: true,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    state2.handle(Lifecycle::Changed, Some(&restore_disagreement), true, |m| {
        panic!("{m}")
    });
    assert_eq!(restore_disagreement.position_queries.get(), 0);
    assert_eq!(state2.load_for_restore().unwrap().logical_width, 1280.0);
    state2.handle(Lifecycle::Exit, Some(&restore_disagreement), true, |m| {
        panic!("{m}")
    });
    assert_eq!(geometry::load(&path).unwrap().logical_width, 1280.0);
}

#[test]
fn unknown_native_observation_preserves_g3_and_recovers() {
    for lifecycle in [Lifecycle::Close, Lifecycle::Exit] {
        let (_dir, path) = fixture();
        let g2 = Native {
            size: PhysicalSize::new(1136, 580),
            scale: 1.0,
            position: [230, 123],
            ..Native::normal()
        };
        let mut seed = GeometryState::new(Some(path.clone()));
        seed.handle(Lifecycle::Close, Some(&g2), true, |m| panic!("{m}"));
        let mut state = GeometryState::new(Some(path.clone()));
        let g3 = Native {
            size: PhysicalSize::new(1280, 720),
            scale: 1.0,
            position: [100, 100],
            ..Native::normal()
        };
        state.handle(Lifecycle::Changed, Some(&g3), true, |m| panic!("{m}"));
        assert_eq!(geometry::load(&path).unwrap().logical_width, 1136.0);
        let unknown = Native {
            size: PhysicalSize::new(1920, 1009),
            scale: 1.0,
            position: [-8, -8],
            os_zoomed: None,
            ..Native::normal()
        };
        state.handle(Lifecycle::Changed, Some(&unknown), true, |m| panic!("{m}"));
        assert_eq!(unknown.position_queries.get(), 0);
        assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);
        state.handle(lifecycle, Some(&unknown), true, |m| panic!("{m}"));
        assert_eq!(unknown.position_queries.get(), 0);
        let saved = geometry::load(&path).unwrap();
        assert_eq!(saved.logical_width, 1280.0);
        assert_eq!(saved.logical_height, 720.0);
        assert_eq!((saved.physical_x, saved.physical_y), (Some(100), Some(100)));
        assert_eq!(
            GeometryState::new(Some(path.clone())).load_for_restore(),
            Some(saved)
        );

        let normal = Native {
            size: PhysicalSize::new(1400, 800),
            scale: 1.0,
            position: [200, 200],
            ..Native::normal()
        };
        state.handle(Lifecycle::Changed, Some(&normal), true, |m| panic!("{m}"));
        assert_eq!(normal.position_queries.get(), 1);
        state.handle(lifecycle, Some(&normal), true, |m| panic!("{m}"));
        let recovered = geometry::load(&path).unwrap();
        assert_eq!(recovered.logical_width, 1400.0);
        assert_eq!(
            (recovered.physical_x, recovered.physical_y),
            (Some(200), Some(200))
        );
    }
}

#[test]
fn subsequent_normal_capture_after_rejected_succeeds_and_wayland_no_position() {
    let (_dir, path) = fixture();
    let g3 = Native {
        size: PhysicalSize::new(1280, 720),
        scale: 1.0,
        position: [100, 100],
        maximized: false,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    let mut state = GeometryState::new(Some(path.clone()));
    state.handle(Lifecycle::Changed, Some(&g3), true, |m| panic!("{m}"));
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);

    let maximized = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: false,
        os_zoomed: Some(true),
        ..Native::normal()
    };
    state.handle(Lifecycle::Changed, Some(&maximized), true, |m| {
        panic!("{m}")
    });
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1280.0);

    let g4 = Native {
        size: PhysicalSize::new(1400, 800),
        scale: 1.0,
        position: [200, 200],
        maximized: false,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    state.handle(Lifecycle::Changed, Some(&g4), true, |m| panic!("{m}"));
    assert_eq!(g4.position_queries.get(), 1);
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1400.0);
    assert_eq!(state.load_for_restore().unwrap().physical_x, Some(200));
    state.handle(Lifecycle::Close, Some(&g4), true, |m| panic!("{m}"));
    assert_eq!(geometry::load(&path).unwrap().logical_width, 1400.0);

    let mut state_wayland = GeometryState::new(None);
    let normal_no_global = Native {
        size: PhysicalSize::new(1280, 720),
        scale: 1.0,
        position: [100, 100],
        maximized: false,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    state_wayland.handle(Lifecycle::Changed, Some(&normal_no_global), false, |m| {
        panic!("{m}")
    });
    assert_eq!(
        normal_no_global.position_queries.get(),
        0,
        "Wayland/global_position false must not query outer position"
    );
    assert_eq!(
        state_wayland.load_for_restore().unwrap().logical_width,
        1280.0
    );
    assert_eq!(state_wayland.load_for_restore().unwrap().physical_x, None);

    let maximized_no_global = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: false,
        os_zoomed: Some(true),
        ..Native::normal()
    };
    state_wayland.handle(Lifecycle::Changed, Some(&maximized_no_global), false, |m| {
        panic!("{m}")
    });
    assert_eq!(
        maximized_no_global.position_queries.get(),
        0,
        "rejected maximized with no global must not query position"
    );
    assert_eq!(
        state_wayland.load_for_restore().unwrap().logical_width,
        1280.0
    );
}

#[test]
fn large_truly_normal_window_persists() {
    let (_dir, path) = fixture();
    let large_normal = Native {
        size: PhysicalSize::new(1920, 1009),
        scale: 1.0,
        position: [-8, -8],
        maximized: false,
        os_zoomed: Some(false),
        ..Native::normal()
    };
    let mut state = GeometryState::new(Some(path.clone()));
    state.handle(Lifecycle::Changed, Some(&large_normal), true, |m| {
        panic!("{m}")
    });
    assert_eq!(large_normal.position_queries.get(), 1);
    assert_eq!(state.load_for_restore().unwrap().logical_width, 1920.0);
    assert_eq!(state.load_for_restore().unwrap().physical_x, Some(-8));
    state.handle(Lifecycle::Close, Some(&large_normal), true, |m| {
        panic!("{m}")
    });
    assert_eq!(geometry::load(&path).unwrap().logical_width, 1920.0);
}
