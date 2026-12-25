//! Linux X11 backend (seg-05): pure logic plus the X session backend.
//!
//! Pure modules (no X connection) work everywhere; session modules
//! (`monitor`, `transfer`, `hotkeys`, `paste`, `autostart`, `foreground`)
//! need a Unix X11 session and report `Unavailable` elsewhere.

pub mod caps;
pub mod desktop;
pub mod incr;
#[cfg(unix)]
pub mod live;
pub mod lockmods;
pub mod manager_logic;
pub mod mime;
pub mod primary;

#[cfg(unix)]
mod abandoned;
#[cfg(unix)]
pub mod autostart;
#[cfg(unix)]
pub mod foreground;
#[cfg(unix)]
pub mod hotkeys;
#[cfg(unix)]
pub mod keys;
#[cfg(unix)]
pub mod monitor;
#[cfg(unix)]
pub mod paste;
#[cfg(unix)]
pub mod pointer;
#[cfg(unix)]
mod selection_watch;
#[cfg(unix)]
mod session;
#[cfg(unix)]
mod source_identity;
#[cfg(unix)]
pub mod transfer;
#[cfg(unix)]
mod watch_policy;
#[cfg(unix)]
pub mod window_rect;

#[cfg(unix)]
pub use autostart::X11Autostart;
#[cfg(unix)]
pub use foreground::X11Foreground;
#[cfg(unix)]
pub use hotkeys::X11Hotkeys;
#[cfg(unix)]
pub use keys::XtestKeys;
#[cfg(unix)]
pub use live::X11Live;
#[cfg(unix)]
pub use monitor::{MonitorOpts, X11Monitor};
#[cfg(unix)]
pub use paste::{ClipboardSnapshot, X11Paste};
#[cfg(unix)]
pub use transfer::X11Transfer;

/// Block until the X server for `display` (`None` = `$DISPLAY`) closes our
/// connection, as it does when the session ends. The daemon uses this to
/// stop with the session it started in.
///
/// # Errors
///
/// [`clipmonger_platform::types::Error::Unavailable`] when the display
/// cannot be reached at all.
#[cfg(unix)]
pub fn wait_display_closed(display: Option<&str>) -> clipmonger_platform::types::Result<()> {
    use x11rb14::connection::Connection as _;
    let (conn, _) = session::connect(display)?;
    // No events are selected, so this only returns once the server goes.
    while conn.wait_for_event().is_ok() {}
    Ok(())
}

/// Capability probe for `display` (`None` = `$DISPLAY`): the `XTest`
/// extension decides whether paste is `Full` or `Degraded`. A display that
/// cannot be asked also degrades paste, under its own reason.
///
/// The probe argument replaces the earlier zero-arg constructor (the
/// frozen harness API is `caps(display)`).
#[must_use]
pub fn caps(display: Option<&str>) -> clipmonger_platform::types::BackendCaps {
    #[cfg(not(unix))]
    {
        let _ = display;
        caps::caps_for(false, false)
    }
    #[cfg(unix)]
    {
        match probe_xtest(display) {
            Xtest::Present => caps::caps_for(true, false),
            Xtest::Absent => caps::caps_for(false, false),
            Xtest::Unreachable => caps::unreachable_display_caps(),
        }
    }
}

/// What the display said about the `XTest` extension.
#[cfg(unix)]
enum Xtest {
    Present,
    Absent,
    /// No answer, so nothing is known about the extension.
    Unreachable,
}

/// Ask `display` for the `XTest` extension (paste needs it for synthetic
/// input; its absence degrades paste, never the backend).
#[cfg(unix)]
fn probe_xtest(display: Option<&str>) -> Xtest {
    let name = session::display_name(display);
    let connect = || session::connect(name.as_deref());
    // One retry: a connect can fail for a moment on a healthy display. A
    // server that let the whole budget pass is not asked again.
    let started = std::time::Instant::now();
    let connected = connect().or_else(|error| {
        if started.elapsed() >= session::TRANSFER_TIMEOUT {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        connect()
    });
    connected.map_or(Xtest::Unreachable, |(conn, _)| xproto_query(&conn))
}

/// Query the XTEST extension presence on `conn`.
#[cfg(unix)]
fn xproto_query(conn: &x11rb14::rust_connection::RustConnection) -> Xtest {
    let deadline = std::time::Instant::now() + session::TRANSFER_TIMEOUT;
    x11rb14::protocol::xproto::query_extension(conn, b"XTEST")
        .ok()
        .and_then(|cookie| session::reply_before(conn, cookie, deadline))
        .map_or(Xtest::Unreachable, |reply| {
            if reply.present {
                Xtest::Present
            } else {
                Xtest::Absent
            }
        })
}

#[cfg(all(test, unix))]
mod caps_probe_tests {
    #[test]
    fn a_probe_gives_up_on_a_silent_server() {
        use crate::session::silent_server::{connection, finishes};
        let (conn, _server) = connection(&[]);
        let unreachable =
            finishes(move || matches!(super::xproto_query(&conn), super::Xtest::Unreachable));
        assert_eq!(unreachable, Some(true));
    }

    #[test]
    fn unreachable_display_is_not_reported_as_missing_xtest() {
        // Display numbers this high have no socket and no TCP port.
        let caps = super::caps(Some(":59000"));
        assert_eq!(
            caps.paste.level,
            clipmonger_platform::types::Level::Degraded
        );
        assert!(
            !caps.paste.reason.contains("XTest"),
            "{}",
            caps.paste.reason
        );
        assert!(
            caps.paste.reason.contains("X display unreachable"),
            "{}",
            caps.paste.reason
        );
        let notes = caps.notes.join("\n");
        assert!(!notes.contains("XTest"), "{notes}");
        assert!(
            notes.contains("paste Degraded: X display unreachable"),
            "{notes}"
        );
    }
}
