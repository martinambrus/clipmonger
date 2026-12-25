//! The user dragging the popup by its footer, and remembering where it was
//! dropped.

use std::path::PathBuf;
use std::time::Duration;

use super::PopupApp;
use crate::popup_position;

/// How often the runner looks at a dragged popup: no platform reports the end
/// of a move to the window that asked for it.
pub(super) const DRAG_POLL: Duration = Duration::from_millis(50);

/// The open popup's drags.
#[derive(Debug)]
pub(super) struct Dragging {
    /// Where the dropped spot is stored.
    profile: PathBuf,
    active: Option<Drag>,
    /// Where the user dropped the popup; it stays there while it is open.
    pub(super) moved: Option<(i32, i32)>,
    /// The next placement follows a drop.
    pub(super) dropped: bool,
}

/// A running drag: where the window was when it began and where it was last.
#[derive(Debug, Default)]
struct Drag {
    from: Option<(i32, i32)>,
    at: Option<(i32, i32)>,
}

impl Drag {
    /// The spot the user moved the window to, if they moved it at all.
    fn moved(&self) -> Option<(i32, i32)> {
        self.at.filter(|_| self.at != self.from)
    }
}

impl Dragging {
    pub(super) fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            active: None,
            moved: None,
            dropped: false,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.active.is_some()
    }

    /// Note where the window is. When the drag is over, returns whether it
    /// moved the popup.
    fn sample(&mut self, position: Option<(i32, i32)>, over: bool) -> bool {
        let Some(drag) = self.active.as_mut() else {
            return false;
        };
        drag.from = drag.from.or(position);
        drag.at = position.or(drag.at);
        if !over {
            return false;
        }
        let moved = drag.moved();
        self.active = None;
        self.moved = moved.or(self.moved);
        moved.is_some()
    }

    /// The popup closes: store where the user left it.
    pub(super) fn close(&mut self) {
        self.sample(None, true);
        self.dropped = false;
        if let Some(spot) = self.moved.take() {
            if let Err(error) = popup_position::save(&self.profile, spot) {
                eprintln!("cannot save the popup position: {}", error.kind());
            }
        }
    }
}

/// Quitting closes an open popup without hiding it first.
impl Drop for Dragging {
    fn drop(&mut self) {
        self.close();
    }
}

impl PopupApp {
    /// Hand the pressed pointer to the window manager to move the popup.
    pub(super) fn start_drag(&mut self, ctx: &egui::Context) {
        self.drag.active = Some(Drag::default());
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        ctx.request_repaint_after(DRAG_POLL);
    }

    /// The runner's look at the dragged popup.
    pub(super) fn sample_drag(&mut self, position: Option<(i32, i32)>, over: bool) {
        if !self.drag.running() {
            return;
        }
        let moved = self.drag.sample(position, over);
        // The drag took the focus off the search box.
        self.focus_search |= over;
        if moved {
            // A snapshot taken before the drag knows the old spot.
            self.pending_desktop = None;
            self.placement_pending = true;
            self.drag.dropped = true;
        }
    }
}
