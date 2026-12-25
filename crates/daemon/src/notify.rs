//! Desktop notification for write-and-toast pastes (Linux Wayland without
//! the GNOME extension, e.g. KDE or wlroots): the daemon wrote the clip to
//! the clipboard and the user still has to press Ctrl+V. The popup has
//! already closed and permanent-hotkey pastes never show a window, so the
//! hint goes through `org.freedesktop.Notifications`. Best effort: a
//! missing notification server only loses the hint, never the paste.

use std::collections::HashMap;

use ashpd::zbus::{self, zvariant::Value};

/// How long the hint stays up, in milliseconds.
const EXPIRE_MS: i32 = 4000;

/// Arguments of `org.freedesktop.Notifications.Notify`.
type NotifyArgs<'a> = (
    &'a str,
    u32,
    &'a str,
    &'a str,
    &'a str,
    Vec<&'a str>,
    HashMap<&'a str, Value<'a>>,
    i32,
);

/// Build the `Notify` call for `body`, replacing notification `replaces`
/// (0 for a new one) so repeated pastes reuse one bubble.
fn notify_args(body: &str, replaces: u32) -> NotifyArgs<'_> {
    let mut hints = HashMap::new();
    hints.insert("transient", Value::from(true));
    hints.insert("urgency", Value::from(0u8));
    (
        "Clipmonger",
        replaces,
        clipmonger_core::DESKTOP_APP_ID,
        "Clipmonger",
        body,
        Vec::new(),
        hints,
        EXPIRE_MS,
    )
}

/// Build the `Notify` call for a failure: normal urgency, and it stays in the
/// desktop's list until it is read.
#[cfg_attr(test, allow(dead_code))]
fn failure_args(body: &str, replaces: u32) -> NotifyArgs<'_> {
    let mut args = notify_args(body, replaces);
    args.6 = HashMap::from([("urgency", Value::from(1u8))]);
    args.7 = -1;
    args
}

/// Id of the last hint shown, so the next one replaces it.
static LAST_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The same for failures, which a paste hint must not replace.
static LAST_FAILURE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

async fn send(body: &str) -> zbus::Result<()> {
    let conn = zbus::Connection::session().await?;
    deliver(&conn, body, notify_args, &LAST_ID).await
}

async fn deliver(
    conn: &zbus::Connection,
    body: &str,
    args: for<'a> fn(&'a str, u32) -> NotifyArgs<'a>,
    last: &std::sync::atomic::AtomicU32,
) -> zbus::Result<()> {
    let replaces = last.load(std::sync::atomic::Ordering::Relaxed);
    let reply = conn
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &args(body, replaces),
        )
        .await?;
    let id: u32 = reply.body().deserialize()?;
    last.store(id, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

fn notification_handle(
    fallback: Option<&tokio::runtime::Handle>,
) -> Option<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current()
        .ok()
        .or_else(|| fallback.cloned())
}

/// Show the configured clipboard-only delivery hint.
pub(crate) fn manual_paste(fallback: Option<&tokio::runtime::Handle>) {
    let Some(handle) = notification_handle(fallback) else {
        return;
    };
    handle.spawn(async {
        let _ = send(crate::texts::manual_paste_body()).await;
    });
}

/// Tell the user that capture or saving keeps failing.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn failure(fallback: Option<&tokio::runtime::Handle>, body: &'static str) {
    let Some(handle) = notification_handle(fallback) else {
        return;
    };
    handle.spawn(async move {
        let Ok(conn) = zbus::Connection::session().await else {
            return;
        };
        let _ = deliver(&conn, body, failure_args, &LAST_FAILURE_ID).await;
    });
}

/// Show the press-Ctrl+V hint without blocking the paste reply.
#[cfg(linux_wayland)]
pub(crate) fn press_ctrl_v() {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async {
        let _ = send(crate::texts::press_ctrl_v_body()).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_hotkey_worker_can_schedule_a_notice_without_its_own_runtime() {
        let runtime = tokio::runtime::Handle::current();
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            let handle =
                notification_handle(Some(&runtime)).expect("daemon runtime reaches native worker");
            handle.spawn(async {
                tx.send(()).unwrap();
            });
        })
        .join()
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn hint_is_transient_low_urgency_and_replaces_the_previous_one() {
        let (app, replaces, icon, summary, body, actions, hints, expire) =
            notify_args(crate::texts::press_ctrl_v_body(), 7);
        assert_eq!(
            (app, icon, summary),
            ("Clipmonger", "com.martinambrus.clipmonger", "Clipmonger")
        );
        assert_eq!(replaces, 7);
        assert_eq!(body, "Copied to clipboard. Press Ctrl+V to paste.");
        assert_eq!(actions, [] as [&str; 0]);
        assert_eq!(hints.get("transient"), Some(&Value::from(true)));
        assert_eq!(hints.get("urgency"), Some(&Value::from(0u8)));
        assert_eq!(expire, EXPIRE_MS);
    }
}

#[cfg(test)]
mod live {
    /// Shows a real notification; run by hand on a desktop session.
    #[tokio::test]
    #[ignore = "needs a session bus with a notification server"]
    async fn live_hint_reaches_the_notification_server() {
        super::send(crate::texts::press_ctrl_v_body())
            .await
            .unwrap();
        assert_ne!(super::LAST_ID.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

#[cfg(all(test, linux_wayland))]
mod private_bus {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};

    use ashpd::zbus::{self, zvariant::OwnedValue};
    use futures_util::StreamExt;

    type Received = (
        String,
        u32,
        String,
        String,
        String,
        Vec<String>,
        std::collections::HashMap<String, OwnedValue>,
        i32,
    );

    /// A bus of its own that can start no service.
    struct Bus(Child, String, #[allow(dead_code)] crate::test_dir::TestDir);

    impl Bus {
        fn start() -> Self {
            let dir = std::env::temp_dir().join(format!("cm-notice-bus-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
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
            .unwrap();
            let mut daemon = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("dbus-daemon starts");
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            Self(
                daemon,
                address.trim().to_string(),
                crate::test_dir::TestDir(dir),
            )
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    async fn a_failure_notice_has_normal_urgency_and_stays_listed() {
        let bus = Bus::start();
        let connect = || zbus::connection::Builder::address(bus.1.as_str()).unwrap();
        let server = connect()
            .name("org.freedesktop.Notifications")
            .unwrap()
            .build()
            .await
            .unwrap();
        let mut calls = zbus::MessageStream::from(&server);
        let client = connect().build().await.unwrap();
        let last = AtomicU32::new(0);
        let body = "Clipmonger cannot save what you copy.";
        let serve = async {
            loop {
                let call = calls.next().await.unwrap().unwrap();
                if call.header().member().is_some_and(|name| name == "Notify") {
                    server.reply(&call.header(), &(42_u32,)).await.unwrap();
                    return call.body().deserialize::<Received>().unwrap();
                }
            }
        };
        let both = async {
            tokio::join!(
                super::deliver(&client, body, super::failure_args, &last),
                serve
            )
        };
        let (sent, received) = tokio::time::timeout(std::time::Duration::from_secs(5), both)
            .await
            .unwrap();
        sent.unwrap();
        assert_eq!(last.load(Ordering::Relaxed), 42);
        assert_eq!(received.4, body);
        assert_eq!(u8::try_from(&received.6["urgency"]).unwrap(), 1);
        assert!(!received.6.contains_key("transient"));
        assert_eq!(received.7, -1);
    }
}
