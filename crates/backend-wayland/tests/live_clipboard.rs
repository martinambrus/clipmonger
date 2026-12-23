//! The guarded replacement against a private headless sway. Skips without
//! sway. One test: the compositor address is process-global.
#![cfg(unix)]

use std::io::Read as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_backend_wayland::WlLive;
use clipmonger_platform::live::{LiveClipboard, Replaced, Replacement, CLEARED_MARKER};
use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
use wl_clipboard_rs::paste;

struct Sway(Child, std::path::PathBuf);

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn sway() -> Option<Sway> {
    let dir = std::env::temp_dir().join(format!("cm-live-sway-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config");
    std::fs::write(&config, "xwayland disable\n").unwrap();
    let child = Command::new("sway")
        .arg("-c")
        .arg(&config)
        .env("XDG_RUNTIME_DIR", &dir)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        eprintln!("SKIP: no sway");
        return None;
    };
    let sway = Sway(child, dir.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("wayland-") && !name.contains('.') {
                std::env::remove_var("WAYLAND_SOCKET");
                std::env::set_var("WAYLAND_DISPLAY", dir.join(name));
                return Some(sway);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("SKIP: sway gave no socket");
    None
}

fn copy(payloads: &[(&str, &[u8])]) {
    let mut options = Options::new();
    options.omit_additional_text_mime_types(true);
    let sources = payloads
        .iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes(bytes.to_vec().into_boxed_slice()),
            mime_type: MimeType::Specific((*mime).to_string()),
        })
        .collect();
    options.copy_multi(sources).unwrap();
}

fn types() -> Vec<String> {
    let mut types: Vec<String> =
        paste::get_mime_types(paste::ClipboardType::Regular, paste::Seat::Unspecified)
            .unwrap()
            .into_iter()
            .collect();
    types.sort();
    types
}

fn text() -> String {
    let (mut pipe, _) = paste::get_contents(
        paste::ClipboardType::Regular,
        paste::Seat::Unspecified,
        paste::MimeType::Specific("text/plain"),
    )
    .unwrap();
    let mut out = String::new();
    pipe.read_to_string(&mut out).unwrap();
    out
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

#[test]
fn the_clipboard_is_replaced_only_while_unchanged() {
    let Some(_sway) = sway() else {
        return;
    };
    let live = WlLive;
    assert!(live.open(soon()).unwrap().is_none(), "nothing copied yet");

    let big = vec![b'x'; 3 << 20];
    copy(&[("text/plain", &big), ("text/html", b"<b>x</b>")]);
    let mut selection = live.open(soon()).unwrap().unwrap();
    let mut offers: Vec<_> = selection
        .event()
        .offers
        .iter()
        .map(|offer| offer.mime.clone())
        .collect();
    offers.sort();
    assert_eq!(offers, ["text/html", "text/plain"]);
    assert!(!selection.event().sensitive);
    assert_eq!(selection.read("text/plain", 4 << 20).unwrap(), big);
    assert_eq!(selection.read("text/html", 64).unwrap(), b"<b>x</b>");
    assert!(selection.read("text/plain", 64).is_err(), "over the cap");
    assert_eq!(
        selection.replace_if_unchanged(Replacement::Empty),
        Replaced::Done
    );
    assert_eq!(text(), "");
    assert!(
        types().contains(&CLEARED_MARKER.to_string()),
        "{:?}",
        types()
    );

    copy(&[("text/plain", b"old")]);
    let selection = live.open(soon()).unwrap().unwrap();
    copy(&[("text/plain", b"newer")]);
    assert_eq!(
        selection.replace_if_unchanged(Replacement::Empty),
        Replaced::Changed
    );
    assert_eq!(text(), "newer");

    let back = vec![("text/plain;charset=utf-8".to_string(), b"back".to_vec())];
    let selection = live.open(soon()).unwrap().unwrap();
    assert_eq!(
        selection.replace_if_unchanged(Replacement::Content(&back)),
        Replaced::Done
    );
    assert_eq!(text(), "back");
    assert_eq!(types(), ["text/plain", "text/plain;charset=utf-8"]);

    copy(&[
        ("text/plain", b"hidden"),
        ("x-kde-passwordManagerHint", b"secret"),
    ]);
    assert!(live.open(soon()).unwrap().unwrap().event().sensitive);
}
