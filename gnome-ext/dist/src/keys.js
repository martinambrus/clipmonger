// Macro sessions: keys and pastes into one window. No gi:// imports; paste.ts
// supplies the Shell side as a MacroHost.
//
// Requests arrive on `paste.assist` with an `op` field and are answered on
// `paste.assist_done`. `id` is new for each request; `target` is the window a
// `begin` replied with and names the session.
//
//   {id, op: 'begin', picked?}                       picked: chosen in the popup or by its hotkey
//   {id, op: 'keys', target, strokes: [{key: 'Tab', mods?: ['ctrl','alt','shift','super']}]}
//   {id, op: 'paste', target, methods?}                the paste chord alone
//   {id, op: 'paste', target, methods?, restore_primary?, mime,
//    data_b64 | size + chunks, files_b64?}             a clip
//   {id, op: 'stop', target}                           interrupt keys or paste
//   {id, op: 'end', target}
//
//   {id, ok, injected, target?, programs?, sent?, reason?, error?, token?}
//
// `key` is a name as crates/platform/src/chord.rs spells it. Only a picked
// `begin` goes where the popup or hotkey took place. `begin` replies
// `target` and `programs`; `keys` and `paste` reply `sent`, the strokes that
// went out. A new `begin` replaces the session. `reason` when `ok` is false:
// malformed, no_window, refused_window, focus, stopped, unknown_session, busy,
// too_many, bad_key, modifiers, timeout, paste_off, not_pasted, failed.
import { POPUP_TITLE } from './config.js';
import { FOCUS_WAIT_MS, pasteKeys, requestedPasteMethod, resolvePasteMethod } from './pasteplan.js';
// The same limits as crates/platform/src/keys.rs.
export const MAX_STROKES = 200;
export const SEND_LIMIT_MS = 10_000;
export const MODIFIER_WAIT_MS = 2000;
export const KEY_GAP_MS = 12;
const POLL_MS = 10;
const FOCUS_POLL_MS = 25;
export const SESSION_IDLE_MS = 2 * 60 * 1000;
const OWN_APPS = /^(com\.martinambrus\.)?clipmonger(-ui)?$/i;
const MODS = [
    ['ctrl', 0xffe3], ['alt', 0xffe9], ['shift', 0xffe1], ['super', 0xffeb],
];
const NAMED = {
    Space: 0x20, Tab: 0xff09, Enter: 0xff0d, Escape: 0xff1b, Backspace: 0xff08, Delete: 0xffff,
    Insert: 0xff63, Home: 0xff50, End: 0xff57, PageUp: 0xff55, PageDown: 0xff56,
    ArrowUp: 0xff52, ArrowDown: 0xff54, ArrowLeft: 0xff51, ArrowRight: 0xff53,
    Comma: 0x2c, Period: 0x2e, Slash: 0x2f, Semicolon: 0x3b, Quote: 0x27, Backquote: 0x60,
    Backslash: 0x5c, Minus: 0x2d, Equal: 0x3d, BracketLeft: 0x5b, BracketRight: 0x5d,
};
/** X keyval of a canonical key name. */
export function keyval(key) {
    if (/^[a-z]$/.test(key))
        return key.charCodeAt(0);
    const digit = /^Digit([0-9])$/.exec(key);
    if (digit)
        return digit[1].charCodeAt(0);
    const fn = /^F([1-9]|1[0-2])$/.exec(key);
    if (fn)
        return 0xffbe + Number(fn[1]) - 1;
    return Object.hasOwn(NAMED, key) ? NAMED[key] : null;
}
/** The keyvals of each stroke, modifiers first, or why none may be sent. */
function resolveStrokes(strokes) {
    if (!Array.isArray(strokes))
        return 'malformed';
    if (strokes.length > MAX_STROKES)
        return 'too_many';
    const out = [];
    for (const stroke of strokes) {
        const { key, mods = [] } = (stroke ?? {});
        if (typeof key !== 'string' || !Array.isArray(mods) || mods.some((m) => !MODS.some(([name]) => name === m)))
            return 'malformed';
        const value = keyval(key);
        if (value === null)
            return 'bad_key';
        out.push([...MODS.filter(([name]) => mods.includes(name)).map(([, held]) => held), value]);
    }
    return out;
}
export function isMacroOp(params) {
    return typeof params === 'object' && params !== null && params.op !== undefined;
}
export class MacroKeys {
    host;
    session = null;
    running = null;
    /** Counts what makes a waiting `begin` obsolete. */
    generation = 0;
    disabled = false;
    constructor(host) {
        this.host = host;
    }
    async handle(params, fetchChunk) {
        const req = params;
        if (!Number.isSafeInteger(req.id))
            return refusal(0, 'malformed');
        const id = req.id;
        if (this.disabled)
            return refusal(id, 'stopped');
        try {
            if (req.op === 'begin')
                return await this.begin(id, req.picked === true);
            if (req.op !== 'keys' && req.op !== 'paste' && req.op !== 'stop' && req.op !== 'end')
                return refusal(id, 'malformed');
            if (this.session && this.host.now() - this.session.used > SESSION_IDLE_MS)
                this.end();
            const session = this.session;
            if (!session || session.window !== req.target)
                return refusal(id, 'unknown_session');
            session.used = this.host.now();
            if (req.op === 'stop' || req.op === 'end') {
                if (req.op === 'end')
                    this.end();
                else if (this.running)
                    this.running.cancelled = true;
                return { id, ok: true, injected: false };
            }
            if (this.running)
                return refusal(id, 'busy');
            const run = { cancelled: false };
            this.running = run;
            try {
                if (req.op === 'keys') {
                    const strokes = resolveStrokes(req.strokes);
                    return typeof strokes === 'string' ? { ...refusal(id, strokes), sent: 0 } : await this.send(id, session, run, strokes);
                }
                if (req.mime !== undefined)
                    return await this.pasteClip(id, params, session, run, fetchChunk);
                const rules = Array.isArray(req.methods) ? req.methods : undefined;
                let method = resolvePasteMethod(rules, session.ids);
                if (method === 'none')
                    return { ...refusal(id, 'paste_off'), sent: 0 };
                // Shift+Insert would paste the primary selection, not the clipboard.
                if (method === 'shift+insert')
                    method = requestedPasteMethod(undefined, session.ids);
                return await this.send(id, session, run, [pasteKeys(method)]);
            }
            finally {
                session.used = this.host.now();
                if (this.running === run)
                    this.running = null;
            }
        }
        catch (e) {
            return { ...refusal(id, 'failed'), error: e instanceof Error ? e.message : String(e) };
        }
    }
    disable() {
        this.disabled = true;
        this.end();
    }
    end() {
        this.generation++;
        if (this.running)
            this.running.cancelled = true;
        this.running = null;
        this.session = null;
    }
    async begin(id, picked) {
        this.end();
        const mine = this.generation;
        // Otherwise it would be the target a dismissed popup left behind, and a
        // macro started elsewhere would be refused.
        const target = picked ? this.host.takeTarget() : null;
        let window = this.host.focused();
        // The popup that started the macro may still be closing.
        for (let waited = 0; (!window || window.title === POPUP_TITLE) && waited < FOCUS_WAIT_MS; waited += FOCUS_POLL_MS) {
            await this.host.sleep(FOCUS_POLL_MS);
            if (mine !== this.generation)
                return refusal(id, 'stopped');
            window = this.host.focused();
        }
        if (!window)
            return refusal(id, 'no_window');
        if (window.title === POPUP_TITLE || window.shell || window.ids.some((app) => OWN_APPS.test(app)))
            return refusal(id, 'refused_window');
        if (target && target.id !== window.id)
            return refusal(id, 'focus');
        this.session = { window: window.id, ids: window.ids, used: this.host.now() };
        return { id, ok: true, injected: false, target: window.id, programs: window.ids };
    }
    async send(id, session, run, strokes) {
        const deadline = this.host.now() + SEND_LIMIT_MS;
        let sent = 0;
        const stopped = (reason) => ({ ...refusal(id, reason), injected: sent > 0, sent });
        const blocked = () => run.cancelled ? 'stopped' : this.host.focusedId() !== session.window ? 'focus' : null;
        for (const keyvals of strokes) {
            if (sent > 0)
                await this.host.sleep(KEY_GAP_MS);
            const heldUntil = Math.min(this.host.now() + MODIFIER_WAIT_MS, deadline);
            while (this.host.modifiersHeld()) {
                const why = blocked();
                if (why)
                    return stopped(why);
                if (this.host.now() >= heldUntil)
                    return stopped('modifiers');
                await this.host.sleep(POLL_MS);
            }
            if (this.host.now() >= deadline)
                return stopped('timeout');
            const why = blocked();
            if (why)
                return stopped(why);
            try {
                this.host.press(keyvals);
            }
            catch (e) {
                return { ...stopped('failed'), error: e instanceof Error ? e.message : String(e) };
            }
            sent++;
        }
        return { id, ok: true, injected: sent > 0, sent };
    }
    async pasteClip(id, params, session, run, fetchChunk) {
        const focused = () => this.host.focusedId() === session.window;
        const done = await this.host.paste({ ...params, inject: true, clipboard_only: false }, { id: session.window, at: Date.now(), ids: session.ids, alive: () => !run.cancelled && focused() }, fetchChunk);
        if (done.injected)
            return { ...done, sent: 1 };
        const reason = run.cancelled ? 'stopped' : !focused() ? 'focus'
            : done.clipboard_only ? 'paste_off' : done.ok ? 'not_pasted' : 'failed';
        return { ...done, ok: false, sent: 0, reason };
    }
}
function refusal(id, reason) {
    return { id, ok: false, injected: false, reason };
}
