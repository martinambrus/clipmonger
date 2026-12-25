//! The rectangle a window takes on screen, as its window manager frames it.

use x11rb14::protocol::xproto::{self, Atom, MapState, Window};
use x11rb14::rust_connection::RustConnection;

use crate::session;

/// `(x, y, width, height)` of `window` on the root, with the window manager's
/// decorations and without the shadows the program draws itself. `None` for a
/// window that is not shown, is the desktop or a panel, or is gone.
#[must_use]
pub fn window_rect(display: Option<&str>, window: u32) -> Option<(i32, i32, i32, i32)> {
    let (conn, _) = session::connect(session::display_name(display).as_deref()).ok()?;
    session::answered(&conn, "window rectangle", || read(&conn, window)).ok()?
}

fn atom(conn: &RustConnection, name: &str) -> Option<Atom> {
    Some(
        xproto::intern_atom(conn, false, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom,
    )
}

/// The 32-bit values of a property; empty when it is not set.
fn values(conn: &RustConnection, window: Window, name: &str) -> Option<Vec<u32>> {
    let property = atom(conn, name)?;
    let reply = xproto::get_property(conn, false, window, property, 0u32, 0, 64)
        .ok()?
        .reply()
        .ok()?;
    Some(reply.value32().map(Iterator::collect).unwrap_or_default())
}

/// `_NET_FRAME_EXTENTS` and `_GTK_FRAME_EXTENTS`: left, right, top, bottom.
fn extents(conn: &RustConnection, window: Window, name: &str) -> Option<[i32; 4]> {
    let mut sides = [0; 4];
    for (side, value) in sides.iter_mut().zip(values(conn, window, name)?) {
        // Wider than any screen means nothing sensible.
        *side = i32::from(u16::try_from(value).unwrap_or(0));
    }
    Some(sides)
}

fn read(conn: &RustConnection, window: Window) -> Option<(i32, i32, i32, i32)> {
    let attributes = xproto::get_window_attributes(conn, window)
        .ok()?
        .reply()
        .ok()?;
    if attributes.map_state != MapState::VIEWABLE {
        return None;
    }
    if values(conn, window, "_NET_WM_STATE")?.contains(&atom(conn, "_NET_WM_STATE_HIDDEN")?) {
        return None;
    }
    let kinds = values(conn, window, "_NET_WM_WINDOW_TYPE")?;
    for name in ["_NET_WM_WINDOW_TYPE_DESKTOP", "_NET_WM_WINDOW_TYPE_DOCK"] {
        if kinds.contains(&atom(conn, name)?) {
            return None;
        }
    }
    let size = xproto::get_geometry(conn, window).ok()?.reply().ok()?;
    let origin = xproto::translate_coordinates(conn, window, size.root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    let frame = extents(conn, window, "_NET_FRAME_EXTENTS")?;
    let shadow = extents(conn, window, "_GTK_FRAME_EXTENTS")?;
    let [left, right, top, bottom] = std::array::from_fn(|side| frame[side] - shadow[side]);
    let width = i32::from(size.width) + left + right;
    let height = i32::from(size.height) + top + bottom;
    (width > 0 && height > 0).then(|| {
        (
            i32::from(origin.dst_x) - left,
            i32::from(origin.dst_y) - top,
            width,
            height,
        )
    })
}
