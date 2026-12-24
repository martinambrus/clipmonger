// Shell glue: per-clip (permanent) hotkeys on GNOME Wayland, where only the
// Shell can bind global shortcuts. X11 sessions keep the daemon's own grab
// (binding both would paste twice). A press remembers the focused window as
// the paste target and asks the daemon to run the clip; the daemon pastes it
// back through `paste.assist`.
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import { wm } from 'resource:///org/gnome/shell/ui/main.js';
import { permanentExecRequest } from './codec.js';
import { bindPlan, grabFlags } from './permbind.js';
import { isWaylandSession } from './session.js';
export class PermanentHotkeys {
    ipc;
    paste;
    handler = null;
    /** Permanent id -> bound accelerator, and Mutter action -> id. */
    bound = {};
    actions = new Map();
    ids = new Map();
    /** Refused accelerators already logged: every resync tries them again. */
    taken = new Map();
    constructor(ipc, paste) { this.ipc = ipc; this.paste = paste; }
    /** Only a Wayland session needs the Shell to bind these. */
    get active() { return isWaylandSession(Meta); }
    enable() {
        if (!this.active)
            return;
        const display = globalThis.global?.display;
        this.handler = display?.connect('accelerator-activated', (_d, action) => this.fire(action)) ?? null;
    }
    /** Bind exactly `wanted`; a refused accelerator stays unbound. */
    sync(wanted) {
        if (!this.active)
            return;
        const display = globalThis.global?.display;
        const plan = bindPlan(this.bound, wanted);
        for (const id of plan.release)
            this.release(display, id);
        for (const [id, accel] of this.taken) {
            if (!wanted.some((p) => p.id === id && p.accel === accel))
                this.taken.delete(id);
        }
        for (const p of plan.grab) {
            const action = display?.grab_accelerator?.(p.accel, grabFlags(Meta.KeyBindingFlags)) ?? 0;
            if (!action) {
                if (!this.taken.has(p.id))
                    console.log(`clipmonger: permanent hotkey ${p.accel} is already in use`);
                this.taken.set(p.id, p.accel);
                continue;
            }
            this.taken.delete(p.id);
            wm.allowKeybinding(Meta.external_binding_name_for_action(action), Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW);
            this.bound[p.id] = p.accel;
            this.actions.set(action, p.id);
            this.ids.set(p.id, action);
        }
    }
    release(display, id) {
        const action = this.ids.get(id);
        if (action !== undefined) {
            try {
                display?.ungrab_accelerator?.(action);
            }
            catch { /* already gone */ }
            this.actions.delete(action);
            this.ids.delete(id);
        }
        delete this.bound[id];
    }
    fire(action) {
        const id = this.actions.get(action);
        if (!id)
            return;
        this.paste.targetFocused();
        void this.ipc.request(permanentExecRequest(this.ipc.nextId(), id)).catch(() => { });
    }
    disable() {
        const display = globalThis.global?.display;
        for (const id of Object.keys(this.bound))
            this.release(display, id);
        if (this.handler !== null) {
            try {
                display?.disconnect(this.handler);
            }
            catch { /* shell gone */ }
            this.handler = null;
        }
    }
}
