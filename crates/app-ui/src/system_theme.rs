//! Whether the desktop asks for a light look. On Linux the windows do not
//! say, so it comes from the settings portal.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The last answer of the desktop; dark until it has given one.
#[derive(Clone, Debug, Default)]
pub struct SystemTheme(Arc<AtomicBool>);

impl SystemTheme {
    #[must_use]
    pub fn is_light(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(target_os = "linux")]
pub use portal::{watch, watch_on};

#[cfg(target_os = "linux")]
mod portal {
    use std::sync::atomic::Ordering;

    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedValue, Value};

    use super::SystemTheme;
    use crate::push::Wake;

    const BUS_NAME: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.portal.Settings";
    const NAMESPACE: &str = "org.freedesktop.appearance";
    const KEY: &str = "color-scheme";

    /// Follow the portal of the session bus.
    #[must_use]
    pub fn watch(wake: Wake) -> SystemTheme {
        watch_on(Connection::session, wake)
    }

    /// Follow the portal of the bus `connect` opens, on a thread of its own:
    /// a slow or missing portal must not hold up the start. `wake` runs after
    /// each change.
    #[must_use]
    pub fn watch_on(
        connect: impl FnOnce() -> zbus::Result<Connection> + Send + 'static,
        wake: Wake,
    ) -> SystemTheme {
        let theme = SystemTheme::default();
        let shared = theme.clone();
        std::thread::spawn(move || {
            // Without a bus or a portal the theme stays dark.
            let _ = follow(connect, &shared, &wake);
        });
        theme
    }

    fn follow(
        connect: impl FnOnce() -> zbus::Result<Connection>,
        theme: &SystemTheme,
        wake: &Wake,
    ) -> zbus::Result<()> {
        let connection = connect()?;
        let portal = Proxy::new(&connection, BUS_NAME, PATH, INTERFACE)?;
        // Before the first read, so that no change falls between them.
        let changes =
            portal.receive_signal_with_args("SettingChanged", &[(0, NAMESPACE), (1, KEY)])?;
        let set = |value: &Value<'_>| {
            if let Some(scheme) = scheme(value) {
                // 1 asks for dark, 2 for light; no preference looks light.
                let light = scheme != 1;
                if theme.0.swap(light, Ordering::Relaxed) != light {
                    wake();
                }
            }
        };
        // Portals before version 2 have `Read` alone.
        let first: zbus::Result<OwnedValue> = portal
            .call("ReadOne", &(NAMESPACE, KEY))
            .or_else(|_| portal.call("Read", &(NAMESPACE, KEY)));
        if let Ok(value) = first {
            set(&value);
        }
        for message in changes {
            let body = message.body();
            if let Ok((_, _, value)) = body.deserialize::<(String, String, OwnedValue)>() {
                set(&value);
            }
        }
        Ok(())
    }

    /// The number inside `value`; `Read` wraps it in one more variant.
    fn scheme(value: &Value<'_>) -> Option<u32> {
        match value {
            Value::U32(scheme) => Some(*scheme),
            Value::Value(inner) => scheme(inner),
            _ => None,
        }
    }
}
