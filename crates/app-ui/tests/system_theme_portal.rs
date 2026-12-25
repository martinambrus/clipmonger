//! The desktop's colour scheme, read from a fake settings portal on a private
//! message bus.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipmonger_app_ui::system_theme::{watch_on, SystemTheme};
use zbus::blocking::{connection, Connection};
use zbus::zvariant::{OwnedValue, Value};

const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.Settings";
const ASKED: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");

/// A bus of its own that can start no service.
struct Bus {
    daemon: Child,
    address: String,
    dir: PathBuf,
}

impl Bus {
    fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cm-portal-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("bus dir");
        let config = dir.join("bus.conf");
        std::fs::write(
            &config,
            format!(
                "<busconfig><type>session</type><listen>unix:dir={}</listen>\
                 <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
                 <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
                dir.display()
            ),
        )
        .expect("bus config");
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon starts");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().expect("stdout"))
            .read_line(&mut address)
            .expect("bus address");
        Self {
            daemon,
            address: address.trim().to_string(),
            dir,
        }
    }

    fn builder(&self) -> connection::Builder<'static> {
        connection::Builder::address(self.address.as_str()).expect("address")
    }

    /// Follow the theme on this bus, counting the wakes.
    fn watch(&self) -> (SystemTheme, Arc<AtomicUsize>) {
        let builder = self.builder();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let theme = watch_on(
            move || builder.build(),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (theme, wakes)
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A portal of the current version.
struct Portal {
    scheme: u32,
    reads: Arc<AtomicUsize>,
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Portal {
    fn read_one(&self, namespace: &str, key: &str) -> OwnedValue {
        assert_eq!((namespace, key), ASKED);
        self.reads.fetch_add(1, Ordering::SeqCst);
        OwnedValue::from(self.scheme)
    }
}

/// A portal from before `ReadOne`: `Read` wraps the value once more.
struct OldPortal {
    scheme: u32,
    reads: Arc<AtomicUsize>,
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl OldPortal {
    fn read(&self, namespace: &str, key: &str) -> OwnedValue {
        assert_eq!((namespace, key), ASKED);
        self.reads.fetch_add(1, Ordering::SeqCst);
        OwnedValue::try_from(Value::Value(Box::new(Value::U32(self.scheme)))).expect("no handles")
    }
}

fn serve(bus: &Bus, portal: impl zbus::object_server::Interface) -> Connection {
    bus.builder()
        .name("org.freedesktop.portal.Desktop")
        .expect("name")
        .serve_at(PATH, portal)
        .expect("path")
        .build()
        .expect("portal connects")
}

fn changed(portal: &Connection, namespace: &str, key: &str, scheme: u32) {
    portal
        .emit_signal(
            None::<()>,
            PATH,
            INTERFACE,
            "SettingChanged",
            &(namespace, key, Value::U32(scheme)),
        )
        .expect("signal");
}

#[track_caller]
fn wait_until(what: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    while !what() {
        assert!(Instant::now() < limit, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_first_value_is_read_and_changes_are_followed() {
    let bus = Bus::start("follow");
    let reads = Arc::new(AtomicUsize::new(0));
    let portal = serve(
        &bus,
        Portal {
            scheme: 2,
            reads: Arc::clone(&reads),
        },
    );
    let (theme, wakes) = bus.watch();
    wait_until(|| theme.is_light() && wakes.load(Ordering::SeqCst) == 1);
    changed(&portal, "org.freedesktop.appearance", "color-scheme", 1);
    wait_until(|| !theme.is_light() && wakes.load(Ordering::SeqCst) == 2);
    // No preference looks light.
    changed(&portal, "org.freedesktop.appearance", "color-scheme", 0);
    wait_until(|| theme.is_light() && wakes.load(Ordering::SeqCst) == 3);
    // Other settings are not the colour scheme.
    changed(&portal, "org.freedesktop.appearance", "contrast", 1);
    changed(&portal, "org.gnome.desktop.interface", "color-scheme", 1);
    changed(&portal, "org.freedesktop.appearance", "color-scheme", 1);
    wait_until(|| !theme.is_light());
    assert_eq!(wakes.load(Ordering::SeqCst), 4);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn an_older_portal_is_read_with_read() {
    let bus = Bus::start("old");
    let reads = Arc::new(AtomicUsize::new(0));
    let _portal = serve(
        &bus,
        OldPortal {
            scheme: 2,
            reads: Arc::clone(&reads),
        },
    );
    let (theme, _) = bus.watch();
    wait_until(|| theme.is_light());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_portal_or_a_bus_the_theme_is_dark() {
    let bus = Bus::start("none");
    let (theme, wakes) = bus.watch();
    let lost = watch_on(
        || Err(zbus::Error::Address("no bus".into())),
        Arc::new(|| {}),
    );
    // Long enough for both reads to have failed.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!theme.is_light());
    assert!(!lost.is_light());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}
