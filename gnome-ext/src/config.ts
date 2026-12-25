// Pure config helpers: chord conversion, denylist match, size caps, merge. No gi:// imports.
export const DEFAULT_MAX_BYTES = 16 * 1024 * 1024;
export const DEFAULT_POLL_MS = 500;
export const DEFAULT_FORMATS = ['text/plain;charset=utf-8', 'text/plain', 'text/html', 'text/rtf', 'image/png', 'text/uri-list'];
export const DEFAULT_POPUP_HOTKEY = 'ctrl+alt+h';
/** The app-ui popup's fixed window title (crates/app-ui/src/main.rs). */
export const POPUP_TITLE = 'clipmonger';

export interface ExtConfig {
  monitor: { formats: string[]; format_limits: Record<string, number>; max_bytes: number; ignores: string[]; office_picture_split: string[]; poll_ms: number };
  popup: { hotkey: string; placement: 'cursor' | 'center' | 'program' | 'last' };
  privacy: { denylist: string[]; strict: boolean; skip_unlisted_types: boolean };
  ui: { locale: string; fallback: string; notices: boolean };
}
export function defaultConfig(): ExtConfig {
  return {
    monitor: { formats: [...DEFAULT_FORMATS], format_limits: {}, max_bytes: DEFAULT_MAX_BYTES, ignores: [], office_picture_split: [], poll_ms: DEFAULT_POLL_MS },
    popup: { hotkey: DEFAULT_POPUP_HOTKEY, placement: 'cursor' },
    // A daemon that does not send the setting keeps such copies skipped.
    privacy: { denylist: [], strict: false, skip_unlisted_types: true },
    ui: { locale: 'system', fallback: 'en', notices: true },
  };
}
function isObj(v: unknown): v is Record<string, unknown> { return typeof v === 'object' && v !== null && !Array.isArray(v); }
function strArr(v: unknown, fallback: string[]): string[] {
  return Array.isArray(v) && v.every((x) => typeof x === 'string') ? [...v] : [...fallback];
}
function posInt(v: unknown, fallback: number): number {
  return typeof v === 'number' && Number.isSafeInteger(v) && v > 0 ? v : fallback;
}
/** Capture needs the daemon's actual privacy list and excluded programs,
 * rather than merge defaults. */
export function hasPrivacyConfig(reply: unknown): boolean {
  if (!isObj(reply)) return false;
  const cfg = isObj(reply.config) ? reply.config : reply;
  const monitor = cfg.monitor === undefined ? {} : cfg.monitor;
  if (!isObj(monitor)) return false;
  const ignores = monitor.ignores ?? cfg.ignores;
  if (ignores !== undefined && !(Array.isArray(ignores) && ignores.every(entry => typeof entry === 'string'))) return false;
  const privacy = cfg.privacy;
  return isObj(privacy) && Array.isArray(privacy.denylist)
    && privacy.denylist.every(entry => typeof entry === 'string')
    && (privacy.strict === undefined || typeof privacy.strict === 'boolean');
}
/** Merge a (possibly partial / flat) daemon config.get payload over defaults. */
export function mergeConfig(partial: unknown): ExtConfig {
  const out = defaultConfig();
  if (!isObj(partial)) return out;
  const cfg = isObj(partial.config) ? partial.config : partial;
  const mon = isObj(cfg.monitor) ? cfg.monitor : {};
  const pop = isObj(cfg.popup) ? cfg.popup : {};
  const priv = isObj(cfg.privacy) ? cfg.privacy : {};
  out.monitor.formats = strArr(mon.formats ?? cfg.formats, out.monitor.formats);
  if (isObj(mon.format_limits)) {
    for (const [key, value] of Object.entries(mon.format_limits)) {
      if (['text', 'html', 'rtf', 'image', 'files'].includes(key) && typeof value === 'number' && Number.isSafeInteger(value) && value >= 0)
        out.monitor.format_limits[key] = value;
    }
  }
  out.monitor.max_bytes = posInt(mon.max_bytes ?? cfg.max_bytes, out.monitor.max_bytes);
  out.monitor.poll_ms = posInt(mon.poll_ms ?? cfg.poll_ms, out.monitor.poll_ms);
  out.monitor.office_picture_split = strArr(mon.office_picture_split, out.monitor.office_picture_split);
  out.monitor.ignores = strArr(mon.ignores ?? cfg.ignores, out.monitor.ignores);
  if (typeof pop.hotkey === 'string' && pop.hotkey) out.popup.hotkey = pop.hotkey;
  if (typeof cfg.hotkey === 'string' && cfg.hotkey) out.popup.hotkey = cfg.hotkey;
  if (pop.placement === 'cursor' || pop.placement === 'center' || pop.placement === 'program' || pop.placement === 'last') out.popup.placement = pop.placement;
  if (typeof priv.strict === 'boolean') out.privacy.strict = priv.strict;
  out.privacy.skip_unlisted_types = priv.skip_unlisted_types !== false;
  out.privacy.denylist = strArr(priv.denylist ?? cfg.denylist, out.privacy.denylist);
  const ui = isObj(cfg.ui) ? cfg.ui : {};
  if (typeof ui.locale === 'string' && ui.locale) out.ui.locale = ui.locale;
  if (typeof ui.fallback_locale === 'string' && ui.fallback_locale) out.ui.fallback = ui.fallback_locale;
  out.ui.notices = ui.native_notices !== false;
  return out;
}

export const programName = (s: string) => s.trim().toLowerCase().replace(/(\.desktop)+$/, '');
/** Whether the focused app is denylisted. A window has several identities
 * (GTK app id `org.gnome.TextEditor`, WM_CLASS / executable
 * `gnome-text-editor`): any of them matching an entry counts. */
export function isDenylisted(appId: AppIds, denylist: string[]): boolean {
  const ids = (Array.isArray(appId) ? appId : [appId])
    .filter((id): id is string => typeof id === 'string' && id !== '')
    .map((id) => programName(id));
  return ids.some((target) => target !== '' && denylist.some((entry) => programName(entry) === target));
}
/** A focused window's identities at one poll. */
export interface FocusIds { ids: string[]; appId: string | null; popup?: boolean;
  /** Noted while a program that has since quit still ran; no identity means unknown. */
  afterQuit?: boolean }

/**
 * The app a detected clipboard change came from. A poll may notice a copy
 * after the focus moved on. While the Clipmonger popup is focused the copy
 * cannot be the popup's (its own writes are marked and skipped), so it is
 * judged by the last other window focused, however long ago; otherwise by
 * the windows focused at this poll and the previous one. When those are two
 * different windows, `windows` keeps them apart so that the daemon's rules
 * can judge each one.
 */
export function copySource(current: FocusIds, previous: FocusIds, lastOther: FocusIds): CopySource {
  if (current.popup) return { ids: [...lastOther.ids], appId: lastOther.appId };
  const ids = [...new Set([...current.ids, ...previous.ids])];
  const two = !previous.popup && current.ids.length > 0 && previous.ids.length > 0
    && (ids.length > current.ids.length || ids.length > previous.ids.length);
  return { ids, appId: current.appId ?? previous.appId,
    ...(two ? { windows: [[...current.ids], [...previous.ids]] } : {}) };
}
export interface CopySource { ids: string[]; appId: string | null; windows?: string[][] }
/** One app identity or all of a window's identities. */
export type AppIds = string | null | undefined | ReadonlyArray<string | null | undefined>;
export function withinCap(size: number, maxBytes: number): boolean { return size >= 0 && size <= maxBytes; }

const MODS: Record<string, string> = {
  ctrl: '<Control>', control: '<Control>', alt: '<Alt>', mod1: '<Alt>',
  shift: '<Shift>', super: '<Super>', meta: '<Super>', mod4: '<Super>', cmd: '<Super>', command: '<Super>',
};
const ORDER = ['<Control>', '<Alt>', '<Shift>', '<Super>'];
const NAMED: Record<string, string> = {
  space: 'space', return: 'Return', enter: 'Return', escape: 'Escape', esc: 'Escape',
  tab: 'Tab', backspace: 'BackSpace', delete: 'Delete', home: 'Home', end: 'End',
  pageup: 'Page_Up', pagedown: 'Page_Down', left: 'Left', right: 'Right', up: 'Up', down: 'Down',
};
/** Convert daemon chord `ctrl+alt+v` to Shell accel `<Control><Alt>v`. Returns null if unparseable. */
export function chordToAccel(chord: string): string | null {
  if (typeof chord !== 'string' || !chord.trim()) return null;
  const parts = chord.split('+').map((p) => p.trim());
  if (parts.some((p) => !p)) return null;
  const keyRaw = parts[parts.length - 1];
  const mods = new Set<string>();
  for (const m of parts.slice(0, -1)) {
    const accel = MODS[m.toLowerCase()];
    if (!accel || mods.has(accel)) return null;
    mods.add(accel);
  }
  let key: string;
  const lower = keyRaw.toLowerCase();
  if (NAMED[lower]) key = NAMED[lower];
  else if (/^f([1-9]|1[0-2])$/i.test(keyRaw)) key = keyRaw.toUpperCase();
  else if (keyRaw.length === 1) key = lower;
  else return null;
  return ORDER.filter((m) => mods.has(m)).join('') + key;
}
export function accelToChord(accel: string): string | null {
  if (typeof accel !== 'string' || !accel) return null;
  const rev: Record<string, string> = { '<Control>': 'ctrl', '<Alt>': 'alt', '<Shift>': 'shift', '<Super>': 'super' };
  let rest = accel; const mods: string[] = [];
  for (const [tag, name] of Object.entries(rev)) if (rest.startsWith(tag)) { mods.push(name); rest = rest.slice(tag.length); }
  // Handle modifiers in any order.
  let changed = true;
  while (changed) { changed = false; for (const [tag, name] of Object.entries(rev)) if (rest.startsWith(tag) && !mods.includes(name)) { mods.push(name); rest = rest.slice(tag.length); changed = true; } }
  if (!rest || rest.includes('<')) return null;
  return [...mods, rest.length === 1 ? rest.toLowerCase() : rest].join('+');
}

/** Canonical format classes shared with the daemon's monitor.format_limits. */
export function formatClass(mime: string): string | undefined {
  const classes: Record<string, string> = {
    'text/plain': 'text', 'UTF8_STRING': 'text', 'STRING': 'text', 'TEXT': 'text', 'text/html': 'html',
    'text/rtf': 'rtf', 'application/rtf': 'rtf', 'image/png': 'image', 'text/uri-list': 'files',
  };
  return classes[mime.split(';')[0].trim()];
}
export function formatLimit(mime: string, limits: Record<string, number>): number {
  const kind = formatClass(mime);
  const limit = kind === undefined ? 0 : limits[kind];
  return limit > 0 ? limit : 0;
}
export function exceedsFormatLimit(mime: string, size: number, limits: Record<string, number>): boolean {
  const limit = formatLimit(mime, limits);
  return limit > 0 && size > limit;
}
