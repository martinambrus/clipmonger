// Pure per-clip hotkey planning (GNOME Wayland permanents). No gi:// imports.
import { chordToAccel } from './config.js';
/** Permanents with a parseable hotkey from a `permanent.list` result. */
export function parsePermanents(result) {
    const reply = result;
    const list = reply?.permanents;
    if (!Array.isArray(list))
        return [];
    // Chords that are not permanent clips (paste as plain text) bind alike.
    const extra = Array.isArray(reply?.extra_hotkeys) ? reply.extra_hotkeys : [];
    const out = [];
    for (const item of [...list, ...extra]) {
        const p = item;
        if (typeof p.id !== 'string' || typeof p.hotkey !== 'string' || !p.hotkey.trim())
            continue;
        const accel = chordToAccel(p.hotkey);
        if (accel)
            out.push({ id: p.id, accel });
    }
    return out;
}
/** What to grab and release so `bound` (id -> accel) matches `wanted`. */
export function bindPlan(bound, wanted) {
    const want = new Map(wanted.map((p) => [p.id, p.accel]));
    const release = Object.keys(bound).filter((id) => want.get(id) !== bound[id]);
    const grab = wanted.filter((p) => bound[p.id] !== p.accel);
    return { grab, release };
}
/** Flags for a permanent hotkey grab. Mutter repeats a held accelerator unless
 *  told not to, and one press must run one paste. */
export function grabFlags(flags) {
    return flags.IGNORE_AUTOREPEAT ?? flags.NONE;
}
