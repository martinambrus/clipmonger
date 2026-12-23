//! Selection helpers often put their application identity on another window.
use x11rb14::protocol::xproto::Window;

fn identities(
    owner: Window,
    mut property: impl FnMut(Window, &str) -> Option<Vec<u8>>,
    hostname: &str,
    mut process: impl FnMut(u32) -> Vec<String>,
    client: impl FnOnce() -> Option<u32>,
) -> Vec<String> {
    let ids = window_ids(owner, &mut property);
    if !ids.is_empty() {
        return ids;
    }
    if let Some(leader) = property(owner, "WM_CLIENT_LEADER").and_then(|bytes| cardinal(&bytes)) {
        let ids = window_ids(leader, &mut property);
        if !ids.is_empty() {
            return ids;
        }
    }
    let local = property(owner, "WM_CLIENT_MACHINE").is_some_and(|bytes| {
        !hostname.is_empty() && bytes.strip_suffix(&[0]).unwrap_or(&bytes) == hostname.as_bytes()
    });
    if local {
        if let Some(pid) = property(owner, "_NET_WM_PID")
            .and_then(|bytes| cardinal(&bytes))
            .filter(|pid| *pid != 0)
        {
            return process(pid);
        }
    }
    // Qt owns selections through a window that says nothing about its
    // program, so the server is the only one left to ask.
    client().map(process).unwrap_or_default()
}

/// The process of the program behind `owner`, from what the server knows of
/// its clients. The window manager and Clipmonger are never that program:
/// under Xwayland the compositor owns the selection for every Wayland client.
fn client_process(
    owner: Window,
    wm_check: impl FnOnce() -> Option<Window>,
    own_pid: u32,
    mut local_pid: impl FnMut(Window) -> Option<u32>,
) -> Option<u32> {
    let pid = local_pid(owner).filter(|pid| *pid != own_pid)?;
    (wm_check().and_then(local_pid) != Some(pid)).then_some(pid)
}

fn window_ids(
    window: Window,
    property: &mut impl FnMut(Window, &str) -> Option<Vec<u8>>,
) -> Vec<String> {
    ["WM_CLASS", "_GTK_APPLICATION_ID"]
        .into_iter()
        .filter_map(|name| property(window, name))
        .flat_map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .split('\0')
                .filter(|id| !id.trim().is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn process_ids(pid: u32, mut read: impl FnMut(&str) -> Option<String>) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(comm) = read(&format!("/proc/{pid}/comm")) {
        let comm = comm.trim();
        if !comm.is_empty() {
            ids.push(comm.to_string());
        }
    }
    if let Some(exe) = read(&format!("/proc/{pid}/exe")) {
        if let Some(name) = std::path::Path::new(&exe)
            .file_name()
            .and_then(|name| name.to_str())
        {
            if !name.is_empty() && !ids.iter().any(|id| id == name) {
                ids.push(name.to_string());
            }
        }
    }
    ids
}

fn cardinal(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?))
}

/// The replies are awaited without a deadline of their own: call this inside
/// [`crate::session::bounded`], with the same `deadline`.
pub(crate) fn owner_identities(
    conn: &x11rb14::rust_connection::RustConnection,
    atoms: &crate::session::Atoms,
    owner: Window,
    deadline: std::time::Instant,
) -> Vec<String> {
    use std::time::Instant;
    use x11rb14::protocol::xproto;
    let property = |window: Window, name: &str| {
        let atom = match name {
            "WM_CLASS" => atoms.wm_class,
            "_GTK_APPLICATION_ID" => atoms.gtk_application_id,
            "WM_CLIENT_LEADER" => atoms.wm_client_leader,
            "WM_CLIENT_MACHINE" => atoms.wm_client_machine,
            "_NET_WM_PID" => atoms.net_wm_pid,
            "_NET_SUPPORTING_WM_CHECK" => atoms.net_supporting_wm_check,
            _ => return None,
        };
        let reply = xproto::get_property(conn, false, window, atom, 0u32, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        (reply.bytes_after == 0).then_some(reply.value)
    };
    identities(
        owner,
        property,
        &hostname(),
        |pid| {
            process_ids(pid, |path| {
                if Instant::now() >= deadline {
                    return None;
                }
                if path.ends_with("/exe") {
                    std::fs::read_link(path).ok()?.to_str().map(str::to_string)
                } else {
                    std::fs::read_to_string(path).ok()
                }
            })
        },
        || {
            let wm_check = || {
                let root = xproto::query_tree(conn, owner).ok()?.reply().ok()?.root;
                property(root, "_NET_SUPPORTING_WM_CHECK").and_then(|bytes| cardinal(&bytes))
            };
            client_process(owner, wm_check, std::process::id(), |window| {
                local_client_pid(conn, window)
            })
        },
    )
}

/// The X-Resource extension's answer, which it only has for local clients.
fn local_client_pid(
    conn: &x11rb14::rust_connection::RustConnection,
    window: Window,
) -> Option<u32> {
    use x11rb14::protocol::res::{self, ClientIdMask, ClientIdSpec};
    // No window would ask for every client at once.
    if window == 0 {
        return None;
    }
    let spec = ClientIdSpec {
        client: window,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let reply = res::query_client_ids(conn, &[spec]).ok()?.reply().ok()?;
    reply
        .ids
        .iter()
        .filter(|id| u32::from(id.spec.mask) & u32::from(ClientIdMask::LOCAL_CLIENT_PID) != 0)
        .find_map(|id| id.value.first().copied())
        .filter(|pid| *pid != 0)
}

fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // Safety: the buffer is writable for exactly the length passed to gethostname.
    #[allow(unsafe_code)]
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return String::new();
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_split_identity_uses_helper_leader() {
        let ids = identities(
            10,
            |win, name| match (win, name) {
                (10, "WM_CLIENT_LEADER") => Some(20u32.to_ne_bytes().to_vec()),
                (20, "WM_CLASS") => Some(b"soffice\0Soffice\0".to_vec()),
                _ => None,
            },
            "local",
            |_| panic!("leader must avoid proc"),
            || panic!("the leader must avoid the server"),
        );
        assert_eq!(ids, ["soffice", "Soffice"]);
    }

    #[test]
    fn office_split_identity_prefers_the_owner_class_over_the_leader() {
        let ids = identities(
            10,
            |win, name| match (win, name) {
                (10, "WM_CLASS") => Some(b"owner\0Owner\0".to_vec()),
                (10, "WM_CLIENT_LEADER") => Some(20u32.to_ne_bytes().to_vec()),
                (20, "WM_CLASS") => Some(b"leader\0Leader\0".to_vec()),
                _ => None,
            },
            "local",
            |_| panic!("the owner class must avoid proc"),
            || panic!("the owner class must avoid the server"),
        );
        assert_eq!(ids, ["owner", "Owner"]);
    }

    #[test]
    fn office_split_identity_classless_leader_falls_back_to_the_local_process() {
        let ids = identities(
            10,
            |win, name| match (win, name) {
                (10, "WM_CLIENT_LEADER") => Some(20u32.to_ne_bytes().to_vec()),
                (10, "WM_CLIENT_MACHINE") => Some(b"local".to_vec()),
                (10, "_NET_WM_PID") => Some(123u32.to_ne_bytes().to_vec()),
                _ => None,
            },
            "local",
            |pid| {
                assert_eq!(pid, 123);
                vec!["soffice.bin".into()]
            },
            || panic!("the named process must avoid the server"),
        );
        assert_eq!(ids, ["soffice.bin"]);
    }

    #[test]
    fn office_split_identity_reads_only_local_process() {
        for machine in ["local", "remote", ""] {
            let calls = std::cell::Cell::new(0);
            let ids = identities(
                10,
                |_, name| match name {
                    "WM_CLIENT_MACHINE" => Some(machine.as_bytes().to_vec()),
                    "_NET_WM_PID" => Some(123u32.to_ne_bytes().to_vec()),
                    _ => None,
                },
                "local",
                |pid| {
                    calls.set(calls.get() + 1);
                    assert_eq!(pid, 123);
                    vec!["soffice.bin".into(), "soffice".into()]
                },
                || None,
            );
            assert_eq!(calls.get(), usize::from(machine == "local"));
            assert_eq!(ids.len(), if machine == "local" { 2 } else { 0 });
        }
    }

    #[test]
    fn a_window_that_names_nothing_is_named_by_its_client() {
        let ids = identities(
            10,
            |_, _| None,
            "local",
            |pid| vec![format!("program-{pid}")],
            || Some(7),
        );
        assert_eq!(ids, ["program-7"]);
        let ids = identities(10, |_, _| None, "local", |_| panic!("no pid"), || None);
        assert_eq!(ids, Vec::<String>::new());
    }

    #[test]
    fn a_client_is_not_the_program_when_it_is_the_window_manager_or_us() {
        // Window 10 owns the selection, window 20 is the window manager's.
        let ask = |owner_pid: Option<u32>, wm_check: Option<Window>| {
            client_process(
                10,
                || wm_check,
                1,
                |window| match window {
                    10 => owner_pid,
                    20 => Some(5),
                    _ => None,
                },
            )
        };
        assert_eq!(ask(Some(7), Some(20)), Some(7));
        assert_eq!(ask(Some(7), None), Some(7));
        assert_eq!(ask(Some(7), Some(99)), Some(7));
        assert_eq!(ask(Some(5), Some(20)), None);
        assert_eq!(ask(Some(1), None), None);
        assert_eq!(ask(None, Some(20)), None);
    }
}

#[cfg(test)]
mod proc_tests {
    #[test]
    fn office_split_identity_proc_reader_uses_comm_and_exe_basename() {
        let mut paths = Vec::new();
        let ids = super::process_ids(123, |path| {
            paths.push(path.to_string());
            match path {
                "/proc/123/comm" => Some("soffice.bin\n".into()),
                "/proc/123/exe" => Some("/usr/lib/libreoffice/program/soffice".into()),
                _ => panic!("unexpected path: {path}"),
            }
        });
        assert_eq!(paths, ["/proc/123/comm", "/proc/123/exe"]);
        assert_eq!(ids, ["soffice.bin", "soffice"]);
    }
}
