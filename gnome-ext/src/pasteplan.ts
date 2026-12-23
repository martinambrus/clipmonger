// Pure paste-assist plan (daemon `paste.assist` on GNOME Wayland). No gi:// imports.

/** A validated `paste.assist` request from the daemon: the clip inline
 * (`data_b64`), or for a clip too large for one frame its `size` and the
 * number of `paste.assist_chunk` pulls (`chunks`). `files_b64` is the
 * clip's file list (`text/uri-list`) when the payload is something else:
 * pasted into a file manager instead of the paths as text. */
export interface AssistRequest { id: number; mime: string; data_b64?: string; size?: number; chunks?: number; inject: boolean; methods?: PasteRule[]; clipboard_only?: boolean; restore_primary?: boolean; files_b64?: string }
/** The `paste.assist_done` answer. */
export interface AssistDone { id: number; ok: boolean; injected: boolean; error?: string; clipboard_only?: boolean; method_unsupported?: boolean; paste_methods?: 1; token?: string; programs?: string[] }
/** The daemon's `clipboard.clear_if`: empty the clipboard, or put this text
 * or picture there, only while it holds what `token` names. */
export interface ClearRequest { id: number; token: string; mime?: string; data_b64?: string }
/** The `clipboard.clear_done` answer; `token` names what is there now. */
export interface ClearDone { id: number; result: 'done' | 'changed' | 'failed'; token?: string }

/** Confirms that this extension applied the daemon's method policy. */
export function withMethodCapability(done: AssistDone): AssistDone {
  return { ...done, paste_methods: 1 };
}

/** Largest chunked paste accepted (the daemon's default capture cap). */
export const MAX_ASSIST_BYTES = 64 * 1024 * 1024;
/** Most chunks one paste may take. */
export const MAX_ASSIST_CHUNKS = 1024;

/** Join pulled chunks; `null` unless they add up to exactly `size`. */
export function joinChunks(parts: readonly Uint8Array[], size: number): Uint8Array | null {
  const total = parts.reduce((sum, part) => sum + part.length, 0);
  if (total !== size) return null;
  const out = new Uint8Array(size);
  let at = 0;
  for (const part of parts) { out.set(part, at); at += part.length; }
  return out;
}

/** Pause between the clipboard write and Ctrl+V once the target is
 * focused. Apps learn of the new clipboard asynchronously: with 60 ms
 * Firefox (Photopea) first pasted the previous image, then replaced it.
 * Short text keeps the quick pause, where the wait would be felt. */
export function injectSettleMs(mime: string, size: number): number {
  return isTextMime(mime) && size < SMALL_TEXT_BYTES ? 60 : 200;
}
/** Text below this size pastes with the short pause. */
export const SMALL_TEXT_BYTES = 64 * 1024;

/** How long a popup's target stays valid while the popup is open. */
export const PRESS_TARGET_MAX_AGE_MS = 10 * 60 * 1000;
/** How long to wait for the focus to leave the popup after a pick. */
export const FOCUS_WAIT_MS = 600;

/** Validate the event params; `null` for anything malformed. */
export function parseAssist(params: unknown): AssistRequest | null {
  if (typeof params !== 'object' || params === null) return null;
  const p = params as Record<string, unknown>;
  if (!Number.isSafeInteger(p.id) || typeof p.mime !== 'string' || !p.mime) return null;
  if (p.methods !== undefined && (!Array.isArray(p.methods) || p.methods.some((r) =>
    typeof r !== 'object' || r === null || typeof r.app !== 'string' || typeof r.chord !== 'string'))) return null;
  const base = {
    ...(Array.isArray(p.methods) ? { methods: p.methods as PasteRule[] } : {}),
    ...(typeof p.restore_primary === 'boolean' ? { restore_primary: p.restore_primary } : {}),
    id: p.id as number, mime: p.mime, inject: p.inject === true && p.clipboard_only !== true,
    ...(p.clipboard_only === true ? { clipboard_only: true } : {}),
    ...(typeof p.files_b64 === 'string' && p.files_b64 ? { files_b64: p.files_b64 } : {}),
  };
  if (typeof p.data_b64 === 'string') return { ...base, data_b64: p.data_b64 };
  const size = p.size as number;
  const chunks = p.chunks as number;
  if (!Number.isSafeInteger(size) || size <= 0 || size > MAX_ASSIST_BYTES
    || !Number.isSafeInteger(chunks) || chunks <= 0 || chunks > MAX_ASSIST_CHUNKS) return null;
  return { ...base, size, chunks };
}

/** Whether `mime` is written as text (`St.Clipboard.set_text`). */
export function isTextMime(mime: string): boolean {
  return mime.split(';')[0].trim() === 'text/plain' || mime === 'UTF8_STRING';
}

export type AssistStep = 'wait' | 'inject' | 'toast' | 'done';

/**
 * Next step once the clip is on the clipboard. Ctrl+V is pressed only into
 * the popup's target (the window focused right before the popup took the
 * focus), once it is focused again; any doubt (no target, popup still in
 * front past the wait, another window) leaves the clip on the clipboard
 * with a "press Ctrl+V" toast.
 */
export function assistStep(o: {
  inject: boolean; clipboardOnly?: boolean; pressTarget: number | null; pressAgeMs: number;
  focused: number | null; popupFocused: boolean; waitedMs: number;
}): AssistStep {
  if (o.clipboardOnly) return 'done';
  if (!o.inject || o.pressTarget === null || o.pressAgeMs > PRESS_TARGET_MAX_AGE_MS) return 'toast';
  if (o.popupFocused || o.focused === null) return o.waitedMs >= FOCUS_WAIT_MS ? 'toast' : 'wait';
  return o.focused === o.pressTarget ? 'inject' : 'toast';
}

export type PasteMethod = 'ctrl+v' | 'ctrl+shift+v' | 'shift+insert' | 'type' | 'none';
export interface PasteRule { app: string; chord: string }
const METHODS = new Set(['ctrl+v', 'ctrl+shift+v', 'shift+insert', 'type', 'none']);
const normalizeApp = (id: string) => id.trim().toLowerCase().replace(/\.(desktop|exe)$/, '');

// Compatibility with daemons that predate method tables. Keep in sync with
// SHIFT_PASTE_APPS in crates/platform/src/paste_policy.rs.
const LEGACY_TERMINALS = new Set([
    "gnome-terminal",
    "gnome-terminal-server",
    "org.gnome.terminal",
    "kgx",
    "org.gnome.console",
    "ptyxis",
    "org.gnome.ptyxis",
    "konsole",
    "org.kde.konsole",
    "xfce4-terminal",
    "tilix",
    "com.gexperts.tilix",
    "terminator",
    "alacritty",
    "kitty",
    "foot",
    "footclient",
    "wezterm",
    "wezterm-gui",
    "org.wezfurlong.wezterm",
    "guake",
    "tilda",
    "terminology",
    "st",
    "com.system76.cosmicterm",
    "cosmic-term",
]);

/** A supplied table is already ordered; absent tables use the legacy defaults. */
export function requestedPasteMethod(rules: readonly PasteRule[] | undefined, ids: readonly string[]): PasteMethod {
  if (rules === undefined) return ids.some((id) => LEGACY_TERMINALS.has(normalizeApp(id))) ? 'ctrl+shift+v' : 'ctrl+v';
  const rule = rules.find((r) => r.app.trim() === '*' || (r.app.trim() !== '' && ids.some((id) => id.trim() !== '' && normalizeApp(id) === normalizeApp(r.app))));
  return rule && METHODS.has(rule.chord) ? rule.chord as PasteMethod : 'ctrl+v';
}

/** Typing is unavailable in Shell; use the target's clipboard shortcut. */
export function resolvePasteMethod(rules: readonly PasteRule[] | undefined, ids: readonly string[]): PasteMethod {
  const method = requestedPasteMethod(rules, ids);
  return method === 'type' ? requestedPasteMethod(undefined, ids) : method;
}

/** X keyvals used by Clutter, with modifiers before the final key. */
export function pasteKeys(method: PasteMethod): number[] {
  if (method === 'none') return [];
  if (method === 'shift+insert') return [0xffe1, 0xff63];
  return method === 'ctrl+shift+v' ? [0xffe3, 0xffe1, 0x76] : [0xffe3, 0x76];
}

/** File managers by any window identity: a clip's file list pastes into
 * them as files, not as the paths' text. GTK file managers that read
 * GNOME's copied-files list (`COPIED_FILES_MIME`). */
const FILE_MANAGER_APPS = new Set([
  'nautilus', 'org.gnome.nautilus', 'nemo', 'caja', 'thunar', 'pcmanfm',
]);

/** Whether a paste into a window with these identities wants the files. */
export function pasteWantsFiles(ids: readonly string[]): boolean {
  return ids.some((id) => FILE_MANAGER_APPS.has(id.trim().toLowerCase().replace(/\.desktop$/, '')));
}

/** The clipboard format file managers paste from (Nautilus, Nemo, Caja,
 * Thunar): GNOME's copied-files list. */
export const COPIED_FILES_MIME = 'x-special/gnome-copied-files';

/** `text/uri-list` (CRLF-separated, `#` comments) as GNOME's copied-files
 * list: `copy` and one URI per line; `null` when it holds no URI. */
export function copiedFiles(uriList: string): string | null {
  const uris = uriList.split(/\r?\n/).map((line) => line.trim()).filter((line) => line && !line.startsWith('#'));
  return uris.length ? ['copy', ...uris].join('\n') : null;
}
