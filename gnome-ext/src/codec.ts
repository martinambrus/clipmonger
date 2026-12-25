// Pure IPC wire codec (crates/ipc/src/proto.rs + proto/methods.rs).
// No gi:// imports: unit-testable under node --test.
export { sha256Hex, useNativeSha256 } from './checksum.js';

export const IPC_VERSION = 'ipc/v1';
export const MAX_LINE_BYTES = 1_048_576;
export const CHUNK_RAW_BYTES = 262_144;

export type FrameKind = 'req' | 'res' | 'event' | 'cancel';
export interface IpcErrorShape { code: string; message: string; retryable: boolean; backend?: string }
export interface Envelope {
  v: string; id: string; kind: FrameKind;
  method?: string; params?: unknown; result?: unknown; error?: IpcErrorShape; seq?: number;
}
export class CodecError extends Error {
  constructor(public code: string, message: string) { super(message); this.name = 'CodecError'; }
}
/** Only transport failures leave a capture pending for a later poll. */
export class TransportError extends Error {
  constructor(message: string) { super(message); this.name = 'TransportError'; }
}
export const REQUEST_TIMEOUT_MS = 15000;
export class RequestTimeoutError extends TransportError {
  constructor() { super('request timed out'); this.name = 'RequestTimeoutError'; }
}
/** A daemon reply is a completed decision, even when it refuses the copy. */
export class DaemonDecisionError extends Error {
  constructor(public code: string) { super(code); this.name = 'DaemonDecisionError'; }
}

const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
/** Native base64 (GLib in the Shell): the pure versions below block the
 * Shell's main loop for seconds on a multi-megabyte image. */
let nativeEncode: ((bytes: Uint8Array) => string) | null = null;
let nativeDecode: ((text: string) => Uint8Array) | null = null;
export function useNativeBase64(encode: (bytes: Uint8Array) => string, decode: (text: string) => Uint8Array): void {
  nativeEncode = encode; nativeDecode = decode;
}
export function base64Encode(bytes: Uint8Array): string {
  if (nativeEncode) return nativeEncode(bytes);
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0, c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    const n = (a << 16) | (b << 8) | c;
    out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63]
      + (i + 1 < bytes.length ? B64[(n >> 6) & 63] : '=')
      + (i + 2 < bytes.length ? B64[n & 63] : '=');
  }
  return out;
}
export function base64Decode(text: string): Uint8Array {
  if (nativeDecode) return nativeDecode(text);
  const clean = text.replace(/[^A-Za-z0-9+/=]/g, '');
  const out: number[] = [];
  for (let i = 0; i < clean.length; i += 4) {
    const v = [0, 1, 2, 3].map((j) => { const ch = clean[i + j]; return ch === '=' || ch === undefined ? 64 : B64.indexOf(ch); });
    const n = (v[0] << 18) | (v[1] << 12) | ((v[2] & 63) << 6) | (v[3] & 63);
    out.push((n >> 16) & 255);
    if (v[2] !== 64) out.push((n >> 8) & 255);
    if (v[3] !== 64) out.push(n & 255);
  }
  return new Uint8Array(out);
}

export function createIdGen(prefix = 'e'): () => string {
  let n = 0;
  return () => `${prefix}${++n}`;
}

export function encodeEnvelope(env: Envelope): { line: string; bytes: Uint8Array } {
  if (env.v !== IPC_VERSION) throw new CodecError('version_mismatch', `expected ${IPC_VERSION}, got ${env.v}`);
  const line = JSON.stringify(env);
  const bytes = new TextEncoder().encode(`${line}\n`);
  if (bytes.length - 1 > MAX_LINE_BYTES)
    throw new CodecError('oversize', `frame exceeds ${MAX_LINE_BYTES} bytes`);
  return { line, bytes };
}
export function decodeEnvelope(line: string): Envelope {
  if (new TextEncoder().encode(line).length > MAX_LINE_BYTES)
    throw new CodecError('oversize', `frame exceeds ${MAX_LINE_BYTES} bytes`);
  let env: Envelope;
  try { env = JSON.parse(line) as Envelope; } catch (e) { throw new CodecError('decode_failed', String(e)); }
  if (env.v !== IPC_VERSION) throw new CodecError('version_mismatch', `expected ${IPC_VERSION}, got ${env.v}`);
  if (!['req', 'res', 'event', 'cancel'].includes(env.kind)) throw new CodecError('decode_failed', `bad kind ${String(env.kind)}`);
  if (typeof env.id !== 'string' || !env.id) throw new CodecError('decode_failed', 'missing id');
  return env;
}

const req = (id: string, method: string, params: unknown): Envelope => ({ v: IPC_VERSION, id, kind: 'req', method, params });
/** Sent with `hello`: GNOME keeps running the old code after an update until
 * the next login, and the daemon tells that by this number. It equals
 * `clipmonger-build` in metadata.json; raise both together with the daemon's. */
export const EXTENSION_BUILD = 4;

export const helloRequest = (id: string, token: string): Envelope =>
  req(id, 'hello', { min: 1, max: 1, token, client: 'gnome-ext', build: EXTENSION_BUILD });
export const pingRequest = (id: string): Envelope => req(id, 'ping', {});
export const configGetRequest = (id: string): Envelope => req(id, 'config.get', {});
export const eventsSubscribeRequest = (id: string): Envelope =>
  // `programs`: presses and pastes name the program in front.
  // `keys`: `paste.assist` takes the macro ops of keys.ts.
  req(id, 'events.subscribe', { topics: ['config.changed', 'paste.assist', 'permanents.changed', 'clipboard.clear_if'], programs: true, keys: 1 });
export const permanentListRequest = (id: string): Envelope => req(id, 'permanent.list', {});
export const permanentExecRequest = (id: string, permanent: string): Envelope =>
  // `picked`: sent for the clip's own hotkey, whose window a macro types into.
  req(id, 'permanent.exec', { id: permanent, picked: true });
/** Answer to the daemon's `paste.assist` (pasteplan.ts AssistDone). */
export const pasteAssistChunkRequest = (id: string, assist: number, seq: number): Envelope =>
  req(id, 'paste.assist_chunk', { id: assist, seq });
export const pasteAssistDoneRequest = (id: string, done: { id: number; ok: boolean; injected: boolean; error?: string; token?: string; programs?: string[] }): Envelope =>
  req(id, 'paste.assist_done', done);
/** Answer to the daemon's `clipboard.clear_if` (pasteplan.ts ClearDone). */
export const clipboardClearDoneRequest = (id: string, done: { id: number; result: string; token?: string }): Envelope =>
  req(id, 'clipboard.clear_done', done);
export const hotkeyFiredRequest = (id: string, hotkeyId: number, focusedPopupPid: number | null = null, programs: string[] = []): Envelope =>
  req(id, 'hotkey.fired', {
    id: hotkeyId,
    ...(focusedPopupPid !== null && Number.isSafeInteger(focusedPopupPid) && focusedPopupPid > 0
      ? { focused_popup_pid: focusedPopupPid } : {}),
    ...(programs.length > 0 ? { programs } : {}),
  });
export const hotkeyConflictRequest = (id: string, chord: string, reason: string): Envelope =>
  req(id, 'hotkey.conflict', { chord, reason });
/** `chord` registered after an earlier conflict: the daemon drops its note. */
export const hotkeyConflictClearedRequest = (id: string, chord: string): Envelope =>
  req(id, 'hotkey.conflict', { chord, reason: '', cleared: true });
export interface CaptureEvent {
  clip: string; origin: string; source_app: string | null; source_apps?: string[]; source_windows?: string[][]; sensitive: boolean;
  /** Why the extension itself left the copy alone. */
  refused?: 'app';
  /** The clipboard holds nothing to take: no format at all, or none usable. */
  nothing?: 'emptied' | 'unsupported';
  offers: Array<{ mime: string; bytes_hint: number | null; blob?: boolean }>;
  truncated?: string[];
  initial?: boolean;
}
/** Inline payload arrays preserve owner order; large payloads go via blobPutRequests first. */
export function captureReportRequest(id: string, event: CaptureEvent, payloads: Record<string, string> | Array<{ mime: string; inline_b64: string }> = {}, reportKey?: string, token?: string): Envelope {
  return req(id, 'capture.report', { event, payloads, ...(reportKey === undefined ? {} : { report_key: reportKey }),
    ...(token === undefined ? {} : { token }) });
}
export function* blobPutRequests(nextId: () => string, clip: string, mime: string, bytes: Uint8Array, hash: string): Generator<Envelope> {
  const count = Math.max(1, Math.ceil(bytes.length / CHUNK_RAW_BYTES));
  // Encode the next piece only after the previous request has completed.
  for (let seq = 0; seq < count; seq++) {
    const eof = seq === count - 1;
    const data_b64 = base64Encode(bytes.subarray(seq * CHUNK_RAW_BYTES, (seq + 1) * CHUNK_RAW_BYTES));
    yield req(nextId(), 'blob.put', { clip, mime, seq, data_b64, eof, ...(eof ? { sha256: hash } : {}) });
  }
}
/** Mint a UUID-shaped clip id (ext-side, per BlobPutParams.clip). Not RFC4122 v7 timing; random form. */
export function newClipId(rng: () => number = Math.random): string {
  const b = new Uint8Array(16);
  for (let i = 0; i < 16; i++) b[i] = Math.floor(rng() * 256);
  b[6] = (b[6] & 0x0f) | 0x70; b[8] = (b[8] & 0x3f) | 0x80;
  const h = [...b].map((x) => x.toString(16).padStart(2, '0')).join('');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}
