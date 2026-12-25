// Shell glue: place the app-ui popup on Wayland, where a client cannot
// position its own window (seg-09: Wayland delegates placement to the
// compositor). X11 sessions keep the UI's own placement.
import GLib from 'gi://GLib?version=2.0';
import Meta from 'gi://Meta';
import { POPUP_TITLE } from './config.js';
import { overWindow, placePopup, popupHeight } from './placement.js';
import { isWaylandSession } from './session.js';
/** How long after the first placement Mutter's own moves are undone. */
const SETTLE_MS = 1500;
export class PopupPlacer {
    placement = 'cursor';
    handler = null;
    focusHandler = null;
    /** The window that last had the focus, our popup aside; null for none. */
    focused = null;
    /** Lets disable() drop what watch() connected and scheduled. */
    watches = new Set();
    enable() {
        if (!isWaylandSession(Meta))
            return;
        const display = globalThis.global?.display;
        this.handler = display?.connect('window-created', (_display, win) => this.watch(win)) ?? null;
        const follow = () => {
            const win = display.get_focus_window() ?? null;
            if (win?.get_title?.() !== POPUP_TITLE)
                this.focused = win;
        };
        this.focusHandler = display?.connect('notify::focus-window', follow) ?? null;
        if (display)
            follow();
    }
    /** Mutter places a new window after it is shown and the UI then sizes
     * the popup to its clips, so the position is re-applied whenever the
     * window moves or resizes during SETTLE_MS; afterwards the user may drag
     * it, and growth for a taller page only stops at the bottom of the work
     * area. The pointer is read once, at the first attempt. Other windows stop
     * being watched as soon as their title is known. */
    watch(win) {
        let pointer = null;
        // Read now: the popup takes the focus once it is shown.
        const target = this.focused;
        let settle = null;
        let activated = false;
        let settled = false;
        const ids = [];
        let actor = null;
        // Once the window is unmanaged its actor is already disposed: touching
        // it logs a GJS error, and its handlers went with it anyway.
        const done = (unmanaged = false) => {
            for (const [obj, id] of ids) {
                if (unmanaged && obj === actor)
                    continue;
                try {
                    obj.disconnect(id);
                }
                catch { /* gone */ }
            }
            ids.length = 0;
            if (settle !== null) {
                GLib.source_remove(settle);
                settle = null;
            }
            this.watches.delete(done);
        };
        this.watches.add(done);
        const attempt = () => {
            const title = win.get_title?.();
            if (title !== POPUP_TITLE) {
                if (title)
                    done();
                return;
            }
            pointer ??= globalThis.global.get_pointer().slice(0, 2);
            // Mutter's focus-stealing prevention (GNOME 48+) can map the popup
            // behind the focused window's input: it shows, but typing goes to
            // the window below. The popup opens on the user's own hotkey, so
            // give it the focus once it is on screen.
            if (!activated && win.showing_on_its_workspace?.() !== false && win.get_compositor_private?.()) {
                activated = true;
                try {
                    win.activate(globalThis.global.get_current_time());
                }
                catch { /* best effort */ }
            }
            if (settled)
                return;
            if (this.place(win, pointer, target) && settle === null) {
                settle = GLib.timeout_add(GLib.PRIORITY_DEFAULT, SETTLE_MS, () => { settle = null; settled = true; return GLib.SOURCE_REMOVE; });
            }
        };
        actor = win?.get_compositor_private?.() ?? null;
        const signals = [[win, 'shown'], [win, 'notify::title'], [win, 'size-changed'], [win, 'position-changed'], [actor, 'first-frame']];
        for (const [obj, signal] of signals) {
            if (obj) {
                try {
                    ids.push([obj, obj.connect(signal, attempt)]);
                }
                catch { /* signal absent */ }
            }
        }
        try {
            ids.push([win, win.connect('size-changed', () => { if (settled)
                    this.trim(win); })]);
        }
        catch { /* signal absent */ }
        try {
            ids.push([win, win.connect('unmanaged', () => done(true))]);
        }
        catch { /* signal absent */ }
        attempt();
    }
    /** Keep a settled popup that grew from running past the work area. */
    trim(win) {
        try {
            const frame = win.get_frame_rect();
            // Over a window, the popup need not be on the pointer's monitor.
            const monitor = this.placement === 'program' ? win.get_monitor() : globalThis.global.display.get_current_monitor();
            const area = win.get_work_area_for_monitor(monitor);
            const bounds = { x: area.x, y: area.y, width: area.width, height: area.height };
            const height = popupHeight('cursor', [frame.x, frame.y], bounds, frame.height);
            if (height !== frame.height)
                win.move_resize_frame(false, frame.x, frame.y, frame.width, height);
        }
        catch { /* best effort */ }
    }
    /** Move the popup into place; false until its size is known. */
    place(win, pointer, target) {
        try {
            const frame = win.get_frame_rect();
            if (!(frame.width > 0 && frame.height > 0))
                return false;
            const area = win.get_work_area_for_monitor(globalThis.global.display.get_current_monitor());
            const bounds = { x: area.x, y: area.y, width: area.width, height: area.height };
            const height = popupHeight(this.placement, pointer, bounds, frame.height);
            const [x, y] = (this.placement === 'program' ? this.over(win, target, [frame.width, height]) : null)
                ?? placePopup(this.placement, pointer, bounds, [frame.width, height]);
            if (height !== frame.height)
                win.move_resize_frame(false, x, y, frame.width, height);
            else if (frame.x !== x || frame.y !== y)
                win.move_frame(true, x, y);
            return true;
        }
        catch {
            return false; /* placement is best effort; the popup still opens */
        }
    }
    /** Centred over `target` on its monitor; null when it is not on screen. */
    over(win, target, size) {
        // A window that is gone has no actor left.
        if (!target?.get_compositor_private?.() || target.minimized)
            return null;
        const type = target.get_window_type();
        if (type === Meta.WindowType.DESKTOP || type === Meta.WindowType.DOCK)
            return null;
        const monitor = target.get_monitor();
        if (monitor < 0)
            return null;
        const area = win.get_work_area_for_monitor(monitor);
        return overWindow(target.get_frame_rect(), { x: area.x, y: area.y, width: area.width, height: area.height }, size);
    }
    disable() {
        if (this.focusHandler !== null) {
            try {
                globalThis.global?.display?.disconnect(this.focusHandler);
            }
            catch { /* shell gone */ }
            this.focusHandler = null;
        }
        this.focused = null;
        if (this.handler !== null) {
            try {
                globalThis.global?.display?.disconnect(this.handler);
            }
            catch { /* shell gone */ }
            this.handler = null;
        }
        for (const done of [...this.watches])
            done();
    }
}
