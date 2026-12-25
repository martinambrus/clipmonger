// Shell glue: paste-assist. Write the clip to the clipboard, then press
// Ctrl+V through a Clutter virtual keyboard into the window that had the
// focus right before the popup took it (pasteplan.ts decides), else toast
// "press Ctrl+V".
import St from 'gi://St';
import Meta from 'gi://Meta';
import GLib from 'gi://GLib?version=2.0';
import Clutter from 'gi://Clutter';
import { notify } from 'resource:///org/gnome/shell/ui/main.js';
import { windowAppIds } from './capture.js';
import { base64Decode } from './codec.js';
import { POPUP_TITLE } from './config.js';
import { text } from './i18n.js';
import { MacroKeys, isMacroOp } from './keys.js';
import { withMethodCapability, parseAssist, isTextMime, assistStep, resolvePasteMethod, requestedPasteMethod, pasteKeys, pasteWantsFiles, copiedFiles, COPIED_FILES_MIME, joinChunks, injectSettleMs, PRESS_TARGET_MAX_AGE_MS } from './pasteplan.js';
/** Pause between the focus settling and the injected Ctrl+V. */
const POLL_MS = 25;
function modifiersHeld() {
    const held = Clutter.ModifierType.CONTROL_MASK | Clutter.ModifierType.MOD1_MASK
        | Clutter.ModifierType.SHIFT_MASK | Clutter.ModifierType.SUPER_MASK | Clutter.ModifierType.MOD4_MASK;
    try {
        const [, , mods] = globalThis.global.get_pointer();
        return (mods & held) !== 0;
    }
    catch {
        return false;
    }
}
/** Module memory: every screen unlock makes a new PasteAssist. */
let primaryWarned = false;
export class PasteAssist {
    /** `ui.native_notices`: whether the hints to paste by hand are shown. */
    notices = true;
    capture;
    keyboard = null;
    focusHandler = null;
    /** Last focused window that is not the popup: stable sequence, time and
     * app identities. */
    lastFocus = null;
    /** `lastFocus`, stamped when the popup took the focus or a per-clip hotkey
     * was pressed: the paste target. */
    popupTarget = null;
    /** Set for good: every enable() of the extension makes a new PasteAssist. */
    disabled = false;
    /** disable() ends the pending waits and drops their sources and handlers. */
    cleanups = new Set();
    macros = new MacroKeys(this.macroHost());
    constructor(capture = null) { this.capture = capture; }
    /** Track the focus so each popup knows the window it was opened over
     * (hotkey, tray or CLI alike). */
    enable() {
        const display = globalThis.global?.display;
        this.focusHandler = display?.connect('notify::focus-window', () => this.onFocus()) ?? null;
        this.onFocus();
    }
    /** A per-clip hotkey press: paste into the window focused now. */
    targetFocused() {
        const focus = globalThis.global?.display?.get_focus_window?.();
        if (!focus || focus.get_title?.() === POPUP_TITLE)
            return;
        try {
            this.popupTarget = { id: focus.get_stable_sequence(), at: Date.now(), ids: windowAppIds(focus) };
        }
        catch { /* toast */ }
    }
    onFocus() {
        try {
            const focus = globalThis.global?.display?.get_focus_window?.();
            if (!focus)
                return;
            if (focus.get_title?.() === POPUP_TITLE) {
                // The target ages from now, however long the window had the focus.
                this.popupTarget = this.lastFocus && { ...this.lastFocus, at: Date.now() };
            }
            else {
                this.lastFocus = { id: focus.get_stable_sequence(), at: Date.now(), ids: windowAppIds(focus) };
            }
        }
        catch { /* no focus info: the paste toasts */ }
    }
    /** Handle one daemon `paste.assist`; never throws. `fetchChunk` pulls
     * chunk `seq` of a clip too large to arrive inline (base64). */
    async assist(params, fetchChunk) {
        if (isMacroOp(params))
            return withMethodCapability(await this.macros.handle(params, fetchChunk));
        return this.assistClip(params, fetchChunk);
    }
    async assistClip(params, fetchChunk, into) {
        const wrote = {};
        const done = await this.assistRequest(params, wrote, fetchChunk, into);
        return withMethodCapability(done.ok && wrote.token !== undefined ? { ...done, token: wrote.token } : done);
    }
    /** Handle one `clipboard.clear_if`; never throws. The comparison and the
     * write happen in one turn, so nothing can be copied in between. */
    replaceIf(params) {
        const req = (params ?? {});
        const id = typeof req.id === 'number' ? req.id : 0;
        if (typeof req.token !== 'string' || !this.capture)
            return { id, result: 'failed' };
        try {
            if (!this.capture.holds(req.token))
                return { id, result: 'changed' };
            if (typeof req.mime === 'string' && typeof req.data_b64 === 'string')
                this.write(req.mime, base64Decode(req.data_b64));
            else
                this.capture.emptyClipboard(() => St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, ''));
            const token = this.capture.clipboardToken();
            return { id, result: 'done', ...(token === undefined ? {} : { token }) };
        }
        catch {
            return { id, result: 'failed' };
        }
    }
    async assistRequest(params, wrote, fetchChunk, into) {
        const req = parseAssist(params);
        const id = req?.id ?? 0;
        if (!req)
            return { id, ok: false, injected: false, error: 'malformed paste request' };
        let bytes;
        if (req.data_b64 !== undefined) {
            bytes = base64Decode(req.data_b64);
        }
        else {
            if (!fetchChunk)
                return { id, ok: false, injected: false, error: 'clip too large for this extension' };
            const parts = [];
            try {
                for (let seq = 0; seq < (req.chunks ?? 0); seq++)
                    parts.push(base64Decode(await fetchChunk(id, seq)));
            }
            catch (e) {
                return { id, ok: false, injected: false, error: `paste data unavailable: ${e instanceof Error ? e.message : String(e)}` };
            }
            const joined = joinChunks(parts, req.size ?? 0);
            if (!joined)
                return { id, ok: false, injected: false, error: 'paste data incomplete' };
            bytes = joined;
        }
        if (this.disabled)
            return { id, ok: false, injected: false, error: 'extension disabled' };
        // A target left by an old popup says nothing about where this goes.
        const recent = into ? into.ids
            : this.popupTarget && Date.now() - this.popupTarget.at <= PRESS_TARGET_MAX_AGE_MS ? this.popupTarget.ids : [];
        const method = resolvePasteMethod(req.methods, recent);
        const unsupported = requestedPasteMethod(req.methods, recent) === 'type';
        const clipboardOnly = req.clipboard_only || method === 'none';
        // A file list pastes into a file manager as files: Shell's clipboard
        // holds one format, and the paths as text paste nothing there.
        const files = !clipboardOnly && req.files_b64 && pasteWantsFiles(recent)
            ? copiedFiles(new TextDecoder().decode(base64Decode(req.files_b64))) : null;
        // A macro's paste may have been stopped while its data was on the way.
        if (into && !into.alive())
            return { id, ok: true, injected: false };
        try {
            if (files !== null)
                this.write(COPIED_FILES_MIME, new TextEncoder().encode(files));
            else
                this.write(req.mime, bytes);
            wrote.token = this.capture?.clipboardToken?.();
        }
        catch (e) {
            return { id, ok: false, injected: false, error: `clipboard write failed: ${e instanceof Error ? e.message : String(e)}` };
        }
        // A copy must leave a pending popup target intact and never touch focus.
        if (clipboardOnly) {
            // A macro's pastes are reported by the daemon.
            if (!req.clipboard_only && !into)
                this.hint(text('paste.manual'));
            return { id, ok: true, injected: false, ...(method === 'none' ? { clipboard_only: true } : {}) };
        }
        // Each popup's target serves one paste. A macro's paste leaves it alone.
        const target = into ?? this.popupTarget;
        if (!into)
            this.popupTarget = null;
        for (let waited = 0;; waited += POLL_MS) {
            // Every wait below ends early on disable(): no key, no notice.
            if (this.disabled)
                return { id, ok: true, injected: false };
            const focus = globalThis.global?.display?.get_focus_window?.() ?? null;
            const step = assistStep({
                inject: req.inject,
                pressTarget: target?.id ?? null,
                pressAgeMs: target ? Date.now() - target.at : 0,
                focused: focus?.get_stable_sequence?.() ?? null,
                popupFocused: focus?.get_title?.() === POPUP_TITLE,
                waitedMs: waited,
            });
            if (step === 'wait') {
                await this.sleep(POLL_MS);
                continue;
            }
            if (step === 'inject') {
                await this.sleep(injectSettleMs(req.mime, bytes.length));
                // A per-clip hotkey's own Ctrl/Alt may still be held: wait, or the
                // injected Ctrl+V would arrive as Ctrl+Alt+V.
                const released = await this.modifiersReleased();
                if (this.disabled)
                    continue;
                // The focus may have moved during the waits: no key for another window.
                const focused = globalThis.global?.display?.get_focus_window?.()?.get_stable_sequence?.();
                if (!released || focused !== target?.id) {
                    if (!into)
                        this.hint(text('gext.copied_press_ctrl_v'));
                    return { id, ok: true, injected: false, ...(unsupported ? { method_unsupported: true } : {}) };
                }
                if (into && !into.alive())
                    return { id, ok: true, injected: false };
                // Terminals paste with Ctrl+Shift+V; Ctrl+V would do nothing there.
                try {
                    if (method === 'shift+insert')
                        await this.pressWithPrimary(req.mime, bytes, req.restore_primary !== false, target?.id ?? null, requestedPasteMethod(undefined, target?.ids ?? []), into?.alive);
                    else
                        this.pressKeys(pasteKeys(method));
                    return { id, ok: true, injected: true, programs: target?.ids ?? [], ...(unsupported ? { method_unsupported: true } : {}) };
                }
                catch { /* fall back to the toast */ }
                if (this.disabled)
                    continue;
            }
            if (!into)
                this.hint(text('gext.copied_press_ctrl_v'));
            return { id, ok: true, injected: false, ...(unsupported ? { method_unsupported: true } : {}) };
        }
    }
    hint(body) {
        if (this.notices)
            notify('Clipmonger', body);
    }
    async pressWithPrimary(mime, bytes, restore, target, fallback, alive = () => true) {
        let selection;
        let type;
        let currentOwner = null;
        let saved = null;
        let handler = null;
        try {
            type = Meta.SelectionType.SELECTION_PRIMARY;
            if (type === undefined || St.ClipboardType.PRIMARY === undefined)
                throw new Error('PRIMARY unavailable');
            selection = globalThis.global.display.get_selection();
            const id = selection.connect('owner-changed', (_s, changed, owner) => {
                if (changed === type)
                    currentOwner = owner;
            });
            const drop = () => { if (this.cleanups.delete(drop))
                selection.disconnect(id); };
            this.cleanups.add(drop);
            handler = drop;
            saved = restore ? await this.readPrimary() : null;
            if (this.disabled)
                throw new Error('extension disabled');
            this.write(mime, bytes, true);
        }
        catch {
            handler?.();
            if (this.disabled)
                throw new Error('extension disabled');
            if (!primaryWarned) {
                primaryWarned = true;
                console.warn('paste.primary_unsupported: using the program clipboard shortcut');
            }
            const focused = globalThis.global.display.get_focus_window?.()?.get_stable_sequence?.();
            if (focused !== target || !alive())
                throw new Error('paste target changed');
            this.pressKeys(pasteKeys(fallback));
            return;
        }
        const writtenOwner = currentOwner;
        try {
            await this.sleep(injectSettleMs(mime, bytes.length));
            if (this.disabled)
                throw new Error('extension disabled');
            const focused = globalThis.global.display.get_focus_window?.()?.get_stable_sequence?.();
            if (focused !== target || !alive())
                throw new Error('paste target changed');
            this.pressKeys(pasteKeys('shift+insert'));
            if (restore)
                await this.sleep(1200);
        }
        finally {
            try {
                if (!this.disabled && restore && writtenOwner && currentOwner === writtenOwner) {
                    if (saved !== null)
                        this.write('text/plain', new TextEncoder().encode(saved), true);
                    else
                        selection.unset_owner(type, writtenOwner);
                }
            }
            finally {
                handler?.();
            }
        }
    }
    readPrimary() {
        return new Promise((resolve) => {
            let settled = false;
            let timer = null;
            const abandon = () => finish(null);
            const finish = (text) => {
                if (settled)
                    return;
                settled = true;
                this.cleanups.delete(abandon);
                if (timer !== null)
                    GLib.source_remove(timer);
                resolve(text);
            };
            this.cleanups.add(abandon);
            timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => { timer = null; finish(null); return GLib.SOURCE_REMOVE; });
            try {
                const returned = St.Clipboard.get_default().get_text(St.ClipboardType.PRIMARY, (_c, text) => finish(text));
                if (returned && typeof returned.then === 'function') {
                    returned.then(finish, () => finish(null));
                }
            }
            catch {
                finish(null);
            }
        });
    }
    /** A pause that disable() cuts short. */
    sleep(ms) {
        return new Promise((resolve) => {
            const cancel = () => { this.cleanups.delete(cancel); GLib.source_remove(timer); resolve(); };
            const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { this.cleanups.delete(cancel); resolve(); return GLib.SOURCE_REMOVE; });
            this.cleanups.add(cancel);
        });
    }
    /** Wait up to a second for Ctrl/Alt/Shift/Super to be released. */
    async modifiersReleased() {
        for (let waited = 0; waited <= 1000 && !this.disabled; waited += POLL_MS) {
            if (!modifiersHeld())
                return true;
            await this.sleep(POLL_MS);
        }
        return false;
    }
    write(mime, bytes, primary = false) {
        const clipboard = St.Clipboard.get_default();
        const selection = primary ? St.ClipboardType.PRIMARY : St.ClipboardType.CLIPBOARD;
        if (isTextMime(mime)) {
            clipboard.set_text(selection, new TextDecoder().decode(bytes));
            if (!primary)
                this.capture?.markSelfWrite([{ mime: 'text/plain', bytes }]);
        }
        else {
            clipboard.set_content(selection, mime, GLib.Bytes.new(bytes));
            if (!primary)
                this.capture?.markSelfWrite([{ mime, bytes }]);
        }
    }
    pressKeys(keys) {
        if (!this.keyboard) {
            // GNOME 51 dropped Clutter.get_default_backend(); the stage's
            // context has the backend since GNOME 46.
            const backend = globalThis.global?.stage?.context?.get_backend?.()
                ?? Clutter.get_default_backend?.();
            const seat = backend.get_default_seat();
            this.keyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
        }
        const now = () => GLib.get_monotonic_time();
        const pressed = [];
        let failure = null;
        for (const key of keys) {
            try {
                this.keyboard.notify_keyval(now(), key, Clutter.KeyState.PRESSED);
                pressed.push(key);
            }
            catch (error) {
                failure = error;
                break;
            }
        }
        for (const key of pressed.reverse()) {
            try {
                this.keyboard.notify_keyval(now(), key, Clutter.KeyState.RELEASED);
            }
            catch (error) {
                failure ??= error;
            }
        }
        if (failure !== null)
            throw failure;
    }
    macroHost() {
        const window = () => globalThis.global?.display?.get_focus_window?.() ?? null;
        return {
            now: () => GLib.get_monotonic_time() / 1000,
            sleep: (ms) => this.sleep(ms),
            focused: () => {
                const win = window();
                if (!win)
                    return null;
                const type = win.get_window_type?.();
                return {
                    id: win.get_stable_sequence(), title: win.get_title?.() ?? '', ids: windowAppIds(win),
                    shell: type !== undefined && (type === Meta.WindowType?.DOCK || type === Meta.WindowType?.DESKTOP),
                };
            },
            focusedId: () => window()?.get_stable_sequence?.() ?? null,
            modifiersHeld,
            press: (keyvals) => this.pressKeys(keyvals),
            takeTarget: () => {
                const target = this.popupTarget;
                this.popupTarget = null;
                return target && Date.now() - target.at <= PRESS_TARGET_MAX_AGE_MS ? target : null;
            },
            paste: (params, into, fetchChunk) => this.assistClip(params, fetchChunk, into),
        };
    }
    disable() {
        this.disabled = true;
        for (const cleanup of [...this.cleanups])
            cleanup();
        this.macros.disable();
        if (this.focusHandler !== null) {
            try {
                globalThis.global?.display?.disconnect(this.focusHandler);
            }
            catch { /* shell gone */ }
            this.focusHandler = null;
        }
        // Disposing releases any key a failed release left down and removes the
        // device from the seat now, not whenever the garbage collector gets to it.
        try {
            this.keyboard?.run_dispose?.();
        }
        catch { /* already gone */ }
        this.keyboard = null;
    }
}
