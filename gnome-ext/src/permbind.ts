// Pure per-clip hotkey planning (GNOME Wayland permanents). No gi:// imports.
import { chordToAccel } from './config.js';

/** One permanent clip with a hotkey, as `permanent.list` reports it. */
export interface PermanentChord { id: string; accel: string }

/** Permanents with a parseable hotkey from a `permanent.list` result. */
export function parsePermanents(result: unknown): PermanentChord[] {
  const reply = result as { permanents?: unknown; extra_hotkeys?: unknown } | null;
  const list = reply?.permanents;
  if (!Array.isArray(list)) return [];
  // Chords that are not permanent clips (paste as plain text) bind alike.
  const extra = Array.isArray(reply?.extra_hotkeys) ? reply.extra_hotkeys : [];
  const out: PermanentChord[] = [];
  for (const item of [...list, ...extra]) {
    const p = item as { id?: unknown; hotkey?: unknown };
    if (typeof p.id !== 'string' || typeof p.hotkey !== 'string' || !p.hotkey.trim()) continue;
    const accel = chordToAccel(p.hotkey);
    if (accel) out.push({ id: p.id, accel });
  }
  return out;
}

/** What to grab and release so `bound` (id -> accel) matches `wanted`. */
export function bindPlan(bound: Record<string, string>, wanted: PermanentChord[]): { grab: PermanentChord[]; release: string[] } {
  const want = new Map(wanted.map((p) => [p.id, p.accel]));
  const release = Object.keys(bound).filter((id) => want.get(id) !== bound[id]);
  const grab = wanted.filter((p) => bound[p.id] !== p.accel);
  return { grab, release };
}

/** Flags for a permanent hotkey grab. Mutter repeats a held accelerator unless
 *  told not to, and one press must run one paste. */
export function grabFlags(flags: { NONE: number; IGNORE_AUTOREPEAT?: number }): number {
  return flags.IGNORE_AUTOREPEAT ?? flags.NONE;
}
