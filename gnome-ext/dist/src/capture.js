// Shell glue: St.Clipboard 500 ms poll feeding PollDiff. Async reads only.
// Ordinary text reads retry until a fallback is captured or known; owner signals then
// stop late reads. Local and transport failures can pause capture.
import St from 'gi://St';
import Gio from 'gi://Gio?version=2.0';
import Meta from 'gi://Meta';
import GLib from 'gi://GLib?version=2.0';
import { officeDocumentOffer, PASSWORD_HINT_MIME } from './polddiff.js';
import { captureReportRequest, newClipId, DaemonDecisionError, TransportError } from './codec.js';
import { emitCaptureReport } from './report.js';
import { POPUP_TITLE, copySource, formatClass, formatLimit, programName } from './config.js';
import { nativeSha256 } from './native.js';
import { CHARSET_TEXT_MIME, textCharacterWidth, useTextCharsetProbe } from './charsets.js';
// A fixed native probe discovers platform aliases without reading the clipboard.
const charsetProbeByte = new Uint8Array([0x20]);
useTextCharsetProbe(label => {
    const [converted, consumed] = GLib.convert(charsetProbeByte, 'UTF-8', label);
    return consumed === 1 && converted.length > 0;
});
// Module memory survives Shell disabling and enabling the extension.
const reportNonce = GLib.uuid_string_random();
let reportCounter = 0;
// Text negotiation produces a canonical UTF-8 offer; arbitrary parameters
// still require an exact configured name in PollDiff.
const UTF8_TEXT_MIME = /^\s*text\/plain\s*;\s*charset\s*=\s*utf-8\s*$/i;
/** Every identity of `win` the denylist may name: GTK app id, WM_CLASS
 * class and instance, and the executable name of its process. */
export function windowAppIds(win) {
    if (!win)
        return [];
    const ids = [];
    try {
        ids.push(win.get_gtk_application_id?.());
    }
    catch { /* none */ }
    try {
        ids.push(win.get_wm_class?.(), win.get_wm_class_instance?.());
    }
    catch { /* none */ }
    try {
        const pid = win.get_pid?.();
        if (typeof pid === 'number' && pid > 0)
            ids.push(GLib.file_read_link(`/proc/${pid}/exe`).split('/').pop());
    }
    catch { /* process gone or not ours */ }
    return ids.filter((id) => typeof id === 'string' && id !== '');
}
function focusedWindowIds() {
    const win = globalThis.global?.display?.get_focus_window?.() ?? null;
    return { ids: windowAppIds(win), appId: win?.get_gtk_application_id?.() ?? null,
        popup: !win || win.get_title?.() === POPUP_TITLE };
}
// Pending clipboard callbacks must release their watchdogs when Shell disables
// the extension, even if the clipboard owner never answers.
class ClipboardReads {
    pending = new Set();
    cancelled = false;
    watch(stop) {
        this.pending.add(stop);
        return () => { this.pending.delete(stop); };
    }
    cancel() {
        this.cancelled = true;
        for (const stop of [...this.pending])
            stop();
    }
}
const HASH_PIECE = 1024 * 1024;
function after(value, next) {
    return value instanceof Promise ? value.then(next) : next(value);
}
/** SHA-256 of bytes just read. A large payload is hashed one piece per main
 * loop turn, so Shell keeps drawing. null when the reads were cancelled or the
 * digest failed; the copy then counts as unread. */
function hashRead(reads, bytes) {
    if (bytes.length <= HASH_PIECE)
        return nativeSha256(bytes);
    if (reads.cancelled)
        return null;
    return new Promise((resolve) => {
        let idle = null;
        const unwatch = reads.watch(() => {
            if (idle !== null)
                GLib.source_remove(idle);
            done(null);
        });
        function done(hash) { unwatch(); resolve(hash); }
        let checksum;
        let offset = 0;
        const step = () => {
            idle = null;
            try {
                checksum ??= GLib.Checksum.new(GLib.ChecksumType.SHA256);
                checksum.update(bytes.subarray(offset, offset + HASH_PIECE));
                offset += HASH_PIECE;
                if (offset < bytes.length)
                    idle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, step);
                else
                    done(checksum.get_string());
            }
            catch {
                done(null);
            }
            return GLib.SOURCE_REMOVE;
        };
        step();
    });
}
/** The clipboard text. get_text may answer via callback or via a returned
 * promise, depending on Shell version; a callback that never fires must
 * not wedge the poll. null distinguishes failure from an answered empty text. */
function readText(reads, clipboard) {
    if (reads.cancelled)
        return Promise.resolve(null);
    return new Promise((resolve) => {
        let settled = false;
        let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            timer = null;
            done(null);
            return GLib.SOURCE_REMOVE;
        });
        const unwatch = reads.watch(() => done(null));
        function done(text) {
            if (settled)
                return;
            settled = true;
            unwatch();
            if (timer !== null)
                GLib.source_remove(timer);
            resolve(typeof text === 'string' ? text : null);
        }
        try {
            const returned = clipboard.get_text(St.ClipboardType.CLIPBOARD, (_c, text) => done(text));
            if (returned && typeof returned.then === 'function')
                returned.then(done, () => done(null));
        }
        catch {
            done(null);
        }
    });
}
/** Retrying a refused copy would repeatedly consume privacy/limit decisions.
 * Transport failures still escape so the next poll can attempt delivery. */
async function completeReport(send) {
    try {
        await send();
        return true;
    }
    catch (error) {
        if (error instanceof TransportError)
            throw error;
        console.log(`clipmonger: capture refused: ${error instanceof Error ? error.message : String(error)}`);
        // A local error never reached the daemon.
        return error instanceof DaemonDecisionError;
    }
}
/** Bytes of one clipboard format through `St.Clipboard.get_content`
 * (callback or promise form, as the Shell version offers); `null` when the
 * read fails or does not answer within 1.5 s. */
function readContent(reads, clipboard, mime) {
    if (reads.cancelled)
        return Promise.resolve(null);
    return new Promise((resolve) => {
        let settled = false;
        let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => { timer = null; finish(null); return GLib.SOURCE_REMOVE; });
        const unwatch = reads.watch(() => finish(null));
        function finish(bytes) {
            if (settled)
                return;
            settled = true;
            unwatch();
            if (timer !== null)
                GLib.source_remove(timer);
            try {
                resolve(bytes ? new Uint8Array(bytes.get_data?.() ?? bytes.toArray?.() ?? []) : null);
            }
            catch {
                resolve(null);
            }
        }
        try {
            if (typeof clipboard.get_content !== 'function') {
                finish(null);
                return;
            }
            const returned = clipboard.get_content(St.ClipboardType.CLIPBOARD, mime, (_c, bytes) => finish(bytes));
            if (returned && typeof returned.then === 'function') {
                returned.then(finish, () => finish(null));
            }
        }
        catch {
            finish(null);
        }
    });
}
const PROBE_BYTES = 64;
/** A name no program offers. An owner that answers it answers everything. */
const UNOFFERED_MIME = 'application/x-clipmonger-probe';
/** How Mutter's X11 and kept-copy sources say they lack a format. Every other
 * error is a failure. */
function lacksFormat(error) {
    return !!(error?.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)
        || (error?.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.FAILED) && error.message === 'Mimetype not in selection'));
}
/** Ask the clipboard owner for `target` by name. At most 64 bytes are read
 * where the Shell can bound a transfer. */
function probeFormat(reads, clipboard, target) {
    if (reads.cancelled)
        return Promise.resolve(null);
    return new Promise((resolve) => {
        let settled = false;
        const cancellable = new Gio.Cancellable();
        let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            timer = null;
            finish(null);
            cancellable.cancel();
            return GLib.SOURCE_REMOVE;
        });
        const unwatch = reads.watch(() => { finish(null); cancellable.cancel(); });
        function finish(answer) {
            if (settled)
                return;
            settled = true;
            unwatch();
            if (timer !== null)
                GLib.source_remove(timer);
            resolve(answer);
        }
        const content = (bytes) => {
            try {
                finish(bytes ? new Uint8Array(bytes.get_data?.() ?? bytes.toArray?.() ?? []) : null);
            }
            catch {
                finish(null);
            }
        };
        try {
            const selection = globalThis.global?.display?.get_selection?.();
            if (typeof selection?.transfer_async === 'function') {
                const output = Gio.MemoryOutputStream.new_resizable();
                selection.transfer_async(Meta.SelectionType.SELECTION_CLIPBOARD, target, PROBE_BYTES, output, cancellable, (_selection, result) => {
                    try {
                        const ok = selection.transfer_finish(result);
                        output.close(null);
                        if (!ok)
                            finish(null);
                        else if (output.get_data_size() === 0)
                            finish(new Uint8Array());
                        else
                            finish(output.steal_as_bytes().get_data() ?? new Uint8Array());
                    }
                    catch (error) {
                        finish(lacksFormat(error) ? 'missing' : null);
                    }
                });
            }
            else if (typeof clipboard.get_content === 'function') {
                const returned = clipboard.get_content(St.ClipboardType.CLIPBOARD, target, (_c, bytes) => content(bytes));
                if (returned && typeof returned.then === 'function')
                    returned.then(content, () => finish(null));
            }
            else
                finish(null);
        }
        catch {
            finish(null);
        }
    });
}
/** Keep only a size hint when the bytes cannot be used; never hash a prefix. */
function contentOffer(reads, mime, bytes, limit) {
    if (bytes.length === 0)
        return { mime, sizeHint: 0 };
    if (bytes.length > limit)
        return { mime, sizeHint: bytes.length };
    return after(hashRead(reads, bytes), hash => hash === null ? null : { mime, bytes, hash });
}
/** St treats the standard text targets as UTF-8 unless a charset is declared.
 * Other charsets need conversion so their identities match ordinary UTF-8 text. */
function textCharset(target) {
    const match = /;\s*charset\s*=\s*(?:"([^"]+)"|([^;]+))/i.exec(target);
    return (match?.[1] ?? match?.[2] ?? 'UTF-8').trim();
}
function negotiableText(mime) {
    return mime.length <= 128 && (UTF8_TEXT_MIME.test(mime) ||
        (CHARSET_TEXT_MIME.test(mime) && textCharacterWidth(textCharset(mime)) !== null));
}
function textTransferTarget(mimes) {
    // Classification and transfer must agree, even when an unsupported charset
    // appears before a supported one in the owner's advertisement.
    return mimes.find(mime => mime.length <= 128 && UTF8_TEXT_MIME.test(mime))
        ?? mimes.find(mime => mime === 'UTF8_STRING')
        ?? mimes.find(negotiableText) ?? null;
}
function normalizedSecret(bytes, charset, truncated, bound) {
    // Empty buffers are invalid GLib input. UTF-8 identities use raw bytes,
    // including invalid or partial characters, just like ordinary capture.
    if (bytes.length === 0 || /^utf-?8$/i.test(charset))
        return bytes;
    const [utf8, consumed] = GLib.convert(bytes, 'UTF-8', charset);
    // An incomplete tail is harmless once the ordinary UTF-8 identity prefix is
    // present; a shorter result must include the complete clipboard text.
    if (utf8.length < bound + 1 && (consumed !== bytes.length || truncated))
        throw new Error('incomplete clipboard identity');
    return utf8;
}
/** The offer with its password identity at each remembered bound. */
function withIdentities(reads, bytes, offer, bounds, identityBound) {
    const identityHashes = {};
    const from = (index) => {
        if (index === bounds.length)
            return { ...offer, identityHash: identityHashes[identityBound], identityHashes };
        const bound = bounds[index];
        const known = bytes.length <= bound ? offer.hash : undefined;
        const identity = known ?? after(hashRead(reads, bytes.subarray(0, bound + 1)), hash => hash === null ? null : hash + (bytes.length >= bound + 1 ? ':oversize' : ''));
        return after(identity, hash => {
            if (hash === null)
                return null;
            identityHashes[bound] = hash;
            return from(index + 1);
        });
    };
    return from(0);
}
/** Mutter caps the native transfer before clipboard bytes enter JavaScript.
 * Older Shell bindings can still use St without guessing from a partial read. */
function readBounded(reads, state, mime, target, limit, maxBytes, identity = false, identityBound = limit, normalizeText = false, identityBounds = [identityBound]) {
    state.permanentFailure = state.unavailable;
    if (reads.cancelled || state.unavailable)
        return null;
    // Ordinary transfers stop as soon as either limit proves the payload unusable.
    limit = Math.min(limit, maxBytes);
    let selection;
    try {
        selection = globalThis.global?.display?.get_selection?.();
    }
    catch {
        return null;
    }
    if (typeof selection?.transfer_async !== 'function' || typeof selection?.transfer_finish !== 'function') {
        state.permanentFailure = true;
        return null;
    }
    const charset = normalizeText ? textCharset(target) : 'UTF-8';
    const width = normalizeText ? textCharacterWidth(charset) : 1;
    if (width === null) {
        state.permanentFailure = true;
        return null;
    }
    // Both ordinary reads and password identities need enough source units to
    // produce the UTF-8 byte limit and evidence that the copy exceeds it.
    // UTF-16 allows a BOM and a complete surrogate pair at the boundary;
    // UTF-32 allows a BOM and one extra character.
    const extraUnits = width === 2 ? 3 : width === 4 ? 2 : 1;
    const readSize = width * ((identity ? Math.max(limit, identityBound) : limit) + extraUnits);
    return new Promise((resolve) => {
        const output = Gio.MemoryOutputStream.new_resizable();
        const cancellable = new Gio.Cancellable();
        let settled = false;
        let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            timer = null;
            finish(null);
            cancellable.cancel();
            return GLib.SOURCE_REMOVE;
        });
        const unwatch = reads.watch(() => { finish(null); cancellable.cancel(); });
        // The transfer is over here, so hashing runs outside its watchdog.
        function finish(offer) {
            if (settled)
                return;
            settled = true;
            unwatch();
            if (timer !== null)
                GLib.source_remove(timer);
            resolve(offer);
        }
        try {
            selection.transfer_async(Meta.SelectionType.SELECTION_CLIPBOARD, target, readSize, output, cancellable, (_selection, result) => {
                let converting = false;
                let filled = false;
                try {
                    const ok = selection.transfer_finish(result);
                    output.close(null);
                    if (settled)
                        return;
                    if (!ok) {
                        finish(null);
                        return;
                    }
                    const size = output.get_data_size();
                    filled = size >= readSize;
                    // Password identities keep only a native digest, including a bounded
                    // prefix for oversize data. A matching prefix stays private.
                    if (identity) {
                        const raw = output.steal_as_bytes().get_data() ?? new Uint8Array();
                        converting = normalizeText;
                        const bytes = normalizeText ? normalizedSecret(raw, charset, size >= readSize, identityBound) : raw;
                        converting = false;
                        const offer = bytes.length > Math.min(limit, maxBytes)
                            ? { mime, sizeHint: bytes.length, sizeUnknown: size >= readSize }
                            : contentOffer(reads, mime, bytes, Math.min(limit, maxBytes));
                        // A complete content digest already identifies this bounded text.
                        finish(after(offer, made => made === null ? null
                            : withIdentities(reads, bytes, made, identityBounds, identityBound)));
                        return;
                    }
                    if (normalizeText) {
                        const raw = output.steal_as_bytes().get_data() ?? new Uint8Array();
                        converting = true;
                        const bytes = normalizedSecret(raw, charset, size >= readSize, limit);
                        converting = false;
                        finish(bytes.length > Math.min(limit, maxBytes)
                            ? { mime, sizeHint: bytes.length, sizeUnknown: size >= readSize }
                            : contentOffer(reads, mime, bytes, Math.min(limit, maxBytes)));
                        return;
                    }
                    // Reaching the bound says nothing about the unseen suffix.
                    if (size >= limit + 1)
                        finish({ mime, sizeHint: limit + 1, sizeUnknown: true });
                    else if (size > Math.min(limit, maxBytes))
                        finish({ mime, sizeHint: size });
                    else
                        finish(contentOffer(reads, mime, output.steal_as_bytes().get_data() ?? new Uint8Array(), Math.min(limit, maxBytes)));
                }
                catch {
                    // Conversion sees the same bytes and bound for this owner, so a
                    // failed normalization cannot recover through another transfer.
                    state.conversionFailed ||= converting;
                    state.overBound ||= converting && filled;
                    state.permanentFailure ||= converting;
                    finish(null);
                }
            });
        }
        catch {
            state.unavailable = true;
            state.permanentFailure = true;
            console.log('clipmonger: bounded clipboard transfer unavailable, using St');
            finish(undefined);
        }
    });
}
async function readOffer(reads, state, clipboard, mime, target, limit, maxBytes, text = false, identity = false, identityBound = limit, normalizeText = false, bareTextFallback = false, identityBounds = [identityBound]) {
    state.conversionFailed = false;
    state.overBound = false;
    const bounded = target === null ? null : readBounded(reads, state, mime, target, limit, maxBytes, identity, identityBound, normalizeText, identityBounds);
    if (bounded) {
        const offer = await bounded;
        if (offer !== undefined && !(offer === null && state.conversionFailed && bareTextFallback))
            return offer;
    }
    if (normalizeText && !bareTextFallback)
        return null;
    if (text) {
        // The owner filled the read bound, so the copy is over the limit and only
        // an unbounded read would remain. While a password may be re-offered, an
        // oversize offer without its identity could release companion formats,
        // so the copy stays unread as after any failed conversion.
        if (state.overBound)
            return identity ? null : { mime: 'text/plain', sizeHint: Math.min(limit, maxBytes) + 1, sizeUnknown: true };
        // A bare target can still recover on a later poll if St fails this time.
        if (bareTextFallback)
            state.conversionFailed = false;
        // This rare fallback lets St convert the owner's charset to UTF-8. St has
        // no read bound, so check the encoded size before retaining the bytes.
        const value = await readText(reads, clipboard);
        if (value === null)
            return null;
        const bytes = new TextEncoder().encode(value);
        const offer = await contentOffer(reads, normalizeText ? 'text/plain' : mime, bytes, Math.min(limit, maxBytes));
        if (offer === null || !identity)
            return offer;
        return withIdentities(reads, bytes, offer, identityBounds, identityBound);
    }
    const bytes = await readContent(reads, clipboard, target);
    return bytes === null ? null : contentOffer(reads, mime, bytes, Math.min(limit, maxBytes));
}
/** Mutter's own list of the offered formats, or null when it cannot say. */
function nativeMimes(selection) {
    try {
        const mimes = selection?.get_mimetypes?.(Meta.SelectionType.SELECTION_CLIPBOARD);
        return Array.isArray(mimes) ? mimes : null;
    }
    catch {
        return null;
    }
}
function selectionMimes(selection) {
    try {
        const mimes = nativeMimes(selection);
        if (mimes === null)
            return null;
        const names = mimes.slice(0, 256);
        // The cap must not hide that the owner marked a password.
        if (!names.includes(PASSWORD_HINT_MIME) && mimes.includes(PASSWORD_HINT_MIME))
            names.push(PASSWORD_HINT_MIME);
        return names.sort().join('\n');
    }
    catch {
        return null;
    }
}
const HOUR_US = 3600 * 1000000;
/** How long a copy's formats are waited for before they are asked by name. */
const LISTING_TIMEOUT_US = 1500 * 1000;
/** The names plain text is offered under. */
const TEXT_TARGETS = ['text/plain;charset=utf-8', 'text/plain', 'UTF8_STRING'];
/** Formats besides plain text that can carry a password. */
const MARKUP_TARGETS = ['text/html', 'text/rtf', 'application/rtf'];
/** A refusal lasts an hour. The monotonic clock stops during a suspend, so the
 * wall clock also ends it once it has run well ahead of that clock. A small time
 * correction does not, and a clock set back leaves the monotonic hour in charge. */
function hourOver(expiresAt, startedAt) {
    const now = GLib.get_monotonic_time();
    if (now >= expiresAt)
        return true;
    const wall = GLib.get_real_time() - startedAt;
    return wall >= HOUR_US && wall - (now - (expiresAt - HOUR_US)) > 5 * 60 * 1000000;
}
function textBearingMime(mime) {
    return /^(text\/plain|utf8_string|string|text|compound_text)$/i.test(mime.split(';')[0].trim());
}
function couldCarryPassword(mime) {
    if (textBearingMime(mime))
        return true;
    const name = mime.split(';')[0].trim().toLowerCase();
    // GTK 3 offers every copied picture under this icon name too.
    if (name === 'text/ico')
        return false;
    const kind = formatClass(name);
    return kind === 'html' || kind === 'rtf' || kind === 'text'
        || (kind === undefined && name.startsWith('text/'));
}
/** The one format of the copy Shell keeps when a clipboard owner quits. Shell's
 * own writes use the same class, but not right after the owner left. */
function keptMime(owner) {
    const Memory = Meta.SelectionSourceMemory;
    try {
        if (typeof Memory !== 'function' || !(owner instanceof Memory))
            return null;
        const mimes = owner.get_mimetypes();
        return mimes?.length === 1 ? mimes[0] : null;
    }
    catch {
        return null;
    }
}
/** A copy comes with input. Selections that move without it, within these
 * bounds, are programs re-asserting what they already offered. */
const COPY_IDLE_MS = 2000;
const COPY_BURST_US = 2000 * 1000;
/** Switching windows is input too, and many programs take the selection when
 * they gain or lose focus. */
const COPY_FOCUS_US = 500 * 1000;
const contentFamily = (mime) => mime === 'text/plain;charset=utf-8' ? 'text/plain' : mime;
function forgetCopySource(memory) {
    // An off-time replacement can lose the password hint. Source attribution
    // can be forgotten, but the unidentified-text refusal must keep its hour.
    memory.ownerGeneration++;
    memory.copySource = null;
    memory.refusedSource = null;
}
/** Text formats that are not named text/*. */
function structuredTextMime(mime) {
    const name = mime.split(';')[0].trim().toLowerCase();
    return /^(application\/(json|xml)|image\/svg\+xml)$/.test(name) || /\+(json|xml)$/.test(name);
}
export function createCapturePrivacyMemory() {
    return { ownerGeneration: 0, copySource: null, handled: null, refusedSource: null, sensitiveTexts: [], uncertainTextExpiresAt: 0, uncertainTextStartedAt: 0, uncertainText: false, uncertainSource: null, uncertainRefusedKey: null, pendingSensitive: null, interruptedSensitive: [], interruptedIdentity: null };
}
let epochCounter = 0;
export class CaptureRelay {
    privacyMemory;
    timer = null;
    reads = new ClipboardReads();
    selection = null;
    /** The generation whose owner left during this main loop turn. */
    lostOwner = null;
    /** A copy whose report was never answered must not count as handled. */
    unansweredGeneration = null;
    diff;
    ipc;
    loggedFirstRead = false;
    boundedState = { unavailable: false };
    textOffer = null;
    // Ordinary text and exact-name identities can both be needed in one poll.
    identityOffers = new Map();
    initialCapture = true;
    /** New at each start: copies made while stopped are not counted. */
    epoch = '';
    /** While our own empty text is being written, and its generation. */
    emptying = false;
    emptied = null;
    /** The owner generation of a paste's write, and what it wrote. */
    ownWrite = null;
    selfWriteCount = 0;
    /** The owner generation already reported as holding nothing to take. */
    nothingReported = null;
    get ownerGeneration() { return this.privacyMemory.ownerGeneration; }
    set ownerGeneration(value) { this.privacyMemory.ownerGeneration = value; }
    get refusedSource() { return this.privacyMemory.refusedSource; }
    set refusedSource(value) { this.privacyMemory.refusedSource = value; }
    pendingReport = null;
    failedReport = null;
    textReadFailures = 0;
    textReadOwner = '';
    exhaustedTextOwner = null;
    binaryReadOwner = '';
    binaryReadFailures = 0;
    identityReadFailures = 0;
    /** The focused window's identities at the previous poll, and of the
     * last focused window that was not the popup. */
    get ownerFocus() {
        const source = this.privacyMemory.copySource;
        return source?.generation === this.ownerGeneration ? source.focus : null;
    }
    previousFocus = { ids: [], appId: null };
    lastOtherFocus = { ids: [], appId: null };
    /** Reuse non-text reads while the owner and limits stay the same. */
    binaryOffers = new Map();
    binaryLimitsKey = '';
    ownerChanged = true;
    observedOwnerChange = false;
    /** The sensitive clipboard already reported (one privacy skip per copy,
     * not per poll): set until the owner changes; the offered formats key it
     * when the owner-changed signal is missing. */
    sensitiveReported = null;
    /** The owner generation whose denylist refusal needs no report any more. */
    refusalReported = null;
    get pendingSensitive() { return this.privacyMemory.pendingSensitive; }
    set pendingSensitive(value) { this.privacyMemory.pendingSensitive = value; }
    /** Native digests survive clipboard-manager re-offers, without retaining
     * secret bytes. Each copy keeps its original prefix bound and lifetime. */
    get sensitiveTextHash() { return this.privacyMemory.sensitiveTexts.at(-1)?.hash ?? null; }
    get sensitiveTextBound() { return Math.max(0, ...this.sensitiveTextBounds); }
    get sensitiveTextBounds() { return [...new Set(this.privacyMemory.sensitiveTexts.map(entry => entry.bound))]; }
    rememberSensitiveText(hash, bound) {
        const entries = this.privacyMemory.sensitiveTexts;
        const previous = entries.findIndex(entry => entry.hash === hash && entry.bound === bound);
        if (previous !== -1)
            entries.splice(previous, 1);
        entries.push({ hash, bound, expiresAt: GLib.get_monotonic_time() + HOUR_US, startedAt: GLib.get_real_time() });
        if (entries.length > 8)
            entries.shift();
    }
    matchesSensitiveText(offer) {
        return this.privacyMemory.sensitiveTexts.some(entry => offer.identityHashes?.[entry.bound] === entry.hash);
    }
    /** A structured text format counts only when configured: drawing programs
     * offer SVG beside their pictures, which must not be refused by default.
     * Strict mode reads plain text alone, but turning it off within the hour
     * must not let a re-offer of such a copy through. */
    mayCarryPassword(mime) {
        return couldCarryPassword(mime) || (structuredTextMime(mime) && this.diff.configuredWants(mime));
    }
    sensitiveRead = null;
    selectionHandler = null;
    focusDisplay = null;
    focusHandler = null;
    focusChangedAt = null;
    lastOwnerChangeAt = null;
    /** The first owner generation of a copy the user made, until a report that
     * may repeat identical content for it is delivered. */
    recopyFrom = null;
    denylistBlocked = false;
    stopped = false;
    discoveringMimes = false;
    /** One log line per stretch of polls without a format list. */
    unlistedLogged = false;
    /** A copy whose formats are not listed: since when, and what it was found
     * to offer when asked by name. */
    unlisted = null;
    /** The owner generation whose formats, last time discovery answered,
     * carried the password hint. */
    hintedOwner = null;
    pollMs;
    constructor(ipc, diff, pollMs = 500, privacyMemory = createCapturePrivacyMemory()) {
        this.privacyMemory = privacyMemory;
        this.ipc = ipc;
        this.diff = diff;
        this.pollMs = pollMs;
    }
    /** The configured interval, applied to a running timer too: each poll
     * is what triggers the reads. GLib takes a 32-bit interval. */
    setPollMs(ms) {
        const pollMs = Math.min(Math.max(ms, 100), 60000);
        if (pollMs === this.pollMs)
            return;
        this.pollMs = pollMs;
        if (this.timer === null)
            return;
        GLib.source_remove(this.timer);
        this.timer = this.addPollTimer();
    }
    addPollTimer() {
        return GLib.timeout_add(GLib.PRIORITY_DEFAULT, this.pollMs, () => { void this.pollOnce(); return GLib.SOURCE_CONTINUE; });
    }
    /** Remember a paste's own clipboard write. Hashed natively, like the
     * capture: a JS hash of a large image would block the Shell and outlive
     * the self-write window. */
    markSelfWrite(offers) {
        this.selfWriteCount++;
        if (this.selectionHandler === null)
            this.resetSensitiveObservation();
        const hashed = offers.map((offer) => (offer.hash || !offer.bytes ? offer : { ...offer, hash: nativeSha256(offer.bytes) }));
        this.refusedSource = null;
        // Shell's write has already changed the owner. A paste into a denylisted
        // program must not be reported as a copy it made.
        this.refusalReported = this.ownerGeneration;
        this.ownWrite = { generation: this.ownerGeneration, families: offers.map(offer => contentFamily(offer.mime)),
            until: Date.now() + this.diff.selfWriteTtlMs,
            identities: hashed.map(offer => ({ mime: offer.mime, hash: offer.hash, sizeHint: offer.bytes?.length ?? offer.sizeHint })),
            keepUntilChanged: this.denylistBlocked };
        this.diff.markSelfWrite(hashed, Date.now());
    }
    /** A known replacement ends one fallback copy's reporting and read allowance,
     * while its private digest remains available to refuse later re-offers. */
    resetSensitiveObservation() {
        this.sensitiveReported = null;
        this.sensitiveRead = null;
        this.privacyMemory.interruptedIdentity = null;
    }
    matchesOwnWrite(offers) {
        const own = this.ownWrite;
        return own?.generation === this.ownerGeneration && offers.length > 0 && offers.every(offer => offer.hash && !offer.sizeUnknown && own.identities.some(old => contentFamily(old.mime) === contentFamily(offer.mime) && old.hash === offer.hash
            && old.sizeHint === (offer.bytes?.length ?? offer.sizeHint)));
    }
    /** Names the content of the clipboard, or that of `generation`, so the
     * daemon can ask to replace exactly it. A kept copy keeps the name of the
     * copy it holds. Undefined when changes cannot be seen. */
    clipboardToken(generation = this.ownerGeneration) {
        if (this.selectionHandler === null)
            return undefined;
        const kept = this.privacyMemory.lineage;
        return `${this.epoch}:${kept?.generation === generation ? kept.origin : generation}`;
    }
    /** Whether the clipboard still holds the content `token` names. */
    holds(token) {
        return token === this.clipboardToken();
    }
    /** Run `write`, which puts empty text on the clipboard. Nothing is read
     * from it, and whatever is copied next counts as new. */
    emptyClipboard(write) {
        this.emptying = true;
        try {
            write();
        }
        finally {
            this.emptying = false;
        }
        this.emptied = this.ownerGeneration;
        this.diff.forget();
    }
    start() {
        if (this.timer !== null)
            return;
        this.epoch = `${GLib.uuid_string_random()}.${++epochCounter}`;
        this.stopped = false;
        this.reads = new ClipboardReads();
        this.denylistBlocked = false;
        this.ownerChanged = true;
        this.observedOwnerChange = false;
        this.textReadFailures = 0;
        this.exhaustedTextOwner = null;
        this.binaryReadFailures = 0;
        this.identityReadFailures = 0;
        this.hintedOwner = null;
        this.unlisted = null;
        this.unlistedLogged = false;
        this.focusChangedAt = null;
        this.lastOwnerChangeAt = null;
        this.recopyFrom = null;
        try {
            const display = globalThis.global?.display;
            this.focusHandler = display?.connect?.('notify::focus-window', () => {
                this.focusChangedAt = GLib.get_monotonic_time();
            }) ?? null;
            this.focusDisplay = display;
        }
        catch {
            this.focusHandler = null;
        }
        let selectionError = null;
        try {
            const selection = globalThis.global?.display?.get_selection?.();
            this.selection = selection ?? null;
            const remembered = this.privacyMemory.copySource ?? this.privacyMemory.refusedSource;
            const mimes = selectionMimes(selection);
            // Changed native formats identify an off-time replacement. No signal may
            // survive disable(), so identical formats require both the remembered
            // source and current focus to allow capture. At most one copy per period
            // the extension was off is not stored.
            if (remembered && (remembered.selection !== selection
                || (remembered.mimes !== null && mimes !== null && remembered.mimes !== mimes)))
                forgetCopySource(this.privacyMemory);
            this.selectionHandler = selection?.connect('owner-changed', (_s, type, owner) => {
                if (type === Meta.SelectionType.SELECTION_CLIPBOARD) {
                    // A kept copy follows the empty clipboard before the main loop runs again.
                    const lost = owner === null ? null : this.lostOwner;
                    if (owner !== null)
                        this.forgetLostOwner();
                    else if (this.lostOwner === null) {
                        const last = this.privacyMemory.copySource;
                        const listed = last?.generation === this.ownerGeneration ? last.mimes : null;
                        const judged = this.privacyMemory.handled?.generation === this.ownerGeneration;
                        // An unlisted copy that was never judged may carry the mark, so it is not stored.
                        const hinted = !!listed?.split('\n').includes(PASSWORD_HINT_MIME)
                            || this.hintedOwner === this.ownerGeneration || (listed === null && !judged);
                        const focus = last?.generation === this.ownerGeneration ? last.focus : null;
                        // What was already there at the start is no change.
                        const unseen = !this.initialCapture && !judged && this.nothingReported !== this.ownerGeneration;
                        this.lostOwner = { generation: this.ownerGeneration, hinted, unseen, focus, idle: GLib.idle_add(GLib.PRIORITY_HIGH, () => {
                                this.lostOwner = null;
                                return GLib.SOURCE_REMOVE;
                            }) };
                    }
                    this.binaryOffers.clear();
                    this.textOffer = null;
                    this.identityOffers.clear();
                    this.observedOwnerChange = true;
                    this.initialCapture = false;
                    this.ownerGeneration++;
                    this.ownerChanged = true;
                    this.sensitiveReported = null;
                    const source = { generation: this.ownerGeneration,
                        focus: null, selection, mimes: selectionMimes(selection) };
                    const mime = lost === null ? null : keptMime(owner);
                    if (lost !== null && mime !== null) {
                        const kept = this.privacyMemory.lineage;
                        this.privacyMemory.lineage = { generation: this.ownerGeneration,
                            origin: kept?.generation === lost.generation ? kept.origin : lost.generation };
                        // The kept copy loses the password mark, so refuse it even if the marked one was never read.
                        if (lost.hinted)
                            source.retainedSeen = null;
                        else
                            source.kept = { of: lost.generation, mime };
                        source.unseen = lost.unseen;
                    }
                    this.privacyMemory.copySource = source;
                    // A program that replaces its own copy first leaves no owner and a kept
                    // copy of the old one; neither says anything about the new copy.
                    if (owner !== null && !this.emptying && (lost === null || mime === null))
                        this.judgeOwnerChange(owner);
                    try {
                        const focus = focusedWindowIds();
                        source.focus = focus.popup ? { ...this.lastOtherFocus, popup: true } : focus;
                    }
                    catch { /* a disposed window leaves poll-time focus as the fallback */ }
                    // Whatever has the focus now did not make the copy a quit program left.
                    if (lost !== null && mime !== null)
                        source.focus = { ids: lost.focus?.ids ?? [], appId: lost.focus?.appId ?? null, afterQuit: true };
                }
            }) ?? null;
        }
        catch (error) {
            this.selectionHandler = null;
            selectionError = error instanceof Error ? error.message : String(error);
        }
        console.log(this.selectionHandler === null
            ? `clipmonger: owner-changed signal unavailable, polling every format${selectionError === null ? '' : `: ${selectionError}`}`
            : 'clipmonger: owner-changed signal connected');
        if (this.selectionHandler === null)
            this.initialCapture = false;
        this.timer = this.addPollTimer();
    }
    stop() {
        this.stopped = true;
        // Cancellation can hide the hint itself. A clipboard manager may re-offer
        // it with different formats while disabled, so source attribution alone
        // cannot protect it. The shared refusal still allows pictures and files.
        // Only a copy already known to be marked arms it: arming on any pending
        // lookup would keep ordinary text out for an hour.
        const source = this.privacyMemory.copySource;
        if (this.discoveringMimes && (this.hintedOwner === this.ownerGeneration
            || (source?.generation === this.ownerGeneration && source.mimes?.split('\n').includes(PASSWORD_HINT_MIME))))
            this.armUncertainText(this.ownerGeneration);
        // A stopped relay gets no notifications, so later nothing proves that the
        // clipboard still holds the copy that armed the refusal.
        this.privacyMemory.uncertainSource = null;
        this.reads.cancel();
        this.forgetLostOwner();
        this.binaryOffers.clear();
        this.textOffer = null;
        this.identityOffers.clear();
        if (this.timer !== null) {
            GLib.source_remove(this.timer);
            this.timer = null;
        }
        if (this.selectionHandler !== null) {
            try {
                this.selection?.disconnect(this.selectionHandler);
            }
            catch { /* shell gone */ }
            this.selectionHandler = null;
            this.selection = null;
        }
        if (this.focusHandler !== null) {
            try {
                this.focusDisplay?.disconnect(this.focusHandler);
            }
            catch { /* shell gone */ }
            this.focusHandler = null;
            this.focusDisplay = null;
        }
    }
    /** Decide whether identical content deserves another report. Only the first
     * change of a burst decides: a program may take the selection twice for one
     * copy, and one that re-asserts in a loop must not be judged afresh on
     * every keystroke. */
    judgeOwnerChange(owner) {
        const now = GLib.get_monotonic_time();
        const sameBurst = this.lastOwnerChangeAt !== null && now - this.lastOwnerChangeAt < COPY_BURST_US;
        this.lastOwnerChangeAt = now;
        if (!sameBurst)
            this.recopyFrom = this.looksUserCopied(owner, now) ? this.ownerGeneration : null;
    }
    /** Anything that cannot be checked counts against a user copy. */
    looksUserCopied(owner, now) {
        try {
            // Mutter's kept copy of a closed program, and Shell's own writes.
            const Memory = Meta.SelectionSourceMemory;
            if (!owner || typeof Memory !== 'function' || owner instanceof Memory)
                return false;
            if (this.focusHandler === null || (this.focusChangedAt !== null && now - this.focusChangedAt < COPY_FOCUS_US))
                return false;
            const idle = globalThis.global.backend.get_core_idle_monitor().get_idletime();
            return typeof idle === 'number' && idle >= 0 && idle <= COPY_IDLE_MS;
        }
        catch {
            return false;
        }
    }
    forgetLostOwner() {
        if (this.lostOwner === null)
            return;
        GLib.source_remove(this.lostOwner.idle);
        this.lostOwner = null;
    }
    /** A clipboard manager took over the copy that was handled `before`: what the
     * daemon knows it by must go on naming it. */
    followSameCopy(before) {
        const now = this.privacyMemory.handled;
        if (!before?.seen || !now?.seen || now === before || now.generation !== this.ownerGeneration)
            return;
        const hashes = Object.entries(now.seen);
        if (hashes.length === 0 || hashes.some(([family, hash]) => before.seen[family] !== hash))
            return;
        const earlier = this.privacyMemory.lineage;
        this.privacyMemory.lineage = { generation: now.generation,
            origin: earlier?.generation === before.generation ? earlier.origin : before.generation };
    }
    /** Match a kept copy to the copy it came from, once that one was handled. */
    recogniseKeptCopy() {
        const source = this.privacyMemory.copySource;
        if (this.selectionHandler === null || source?.generation !== this.ownerGeneration)
            return null;
        const handled = this.privacyMemory.handled;
        if (source.kept && handled?.generation === source.kept.of && handled.mimes.includes(source.kept.mime)) {
            source.retainedSeen = handled.seen;
            delete source.kept;
            delete source.unseen;
            handled.generation = source.generation;
            this.diff.forget();
        }
        return source;
    }
    captureBlockedByDenylist() {
        // Polling cannot attribute a copy to its owner. Reading an identity would
        // still guess after a quick focus change, so require owner notifications.
        // A stopped relay reports nothing. Answer without logging, so a poll that
        // finishes after disable does not claim owner notifications are missing.
        if (this.stopped)
            return true;
        // Blank entries match no program, so they must not turn capture off.
        const blocked = this.selectionHandler === null && this.diff.denylist.some((entry) => programName(entry) !== '');
        // Capture can stay off longer than the echo TTL. Keep only the write's
        // identity until a read after resuming proves the clipboard has changed.
        if (blocked && this.ownWrite)
            this.ownWrite.keepUntilChanged = true;
        if (blocked !== this.denylistBlocked) {
            this.denylistBlocked = blocked;
            if (!blocked) {
                // Focus may have changed throughout the blocked interval. None of the
                // earlier samples can identify the first copy after capture resumes.
                let current = { ids: [], appId: null, popup: true };
                try {
                    current = focusedWindowIds();
                }
                catch { /* focus is unavailable */ }
                this.previousFocus = current;
                this.lastOtherFocus = current.popup ? { ids: [], appId: null } : current;
            }
            console.warn(blocked
                ? 'clipmonger: clipboard-owner notifications unavailable; capture is off while the denylist is not empty'
                : 'clipmonger: clipboard-owner notifications unavailable; capture is back on because the denylist is empty');
        }
        return blocked;
    }
    beginReport(fingerprint, initial, ownerGeneration) {
        if (this.pendingReport?.fingerprint !== fingerprint || this.pendingReport.ownerGeneration !== ownerGeneration)
            this.pendingReport = { fingerprint, initial, ownerGeneration, reportKey: `${reportNonce}:${++reportCounter}` };
        return this.pendingReport;
    }
    /** A payload that repeatedly breaks new connections must not loop forever.
     * Return true after delivery on the same connection, or after giving up. */
    async deliverReport(fingerprint, send, answered) {
        if (this.failedReport?.fingerprint !== fingerprint)
            this.failedReport = { fingerprint, generations: new Set() };
        const failedReport = this.failedReport;
        const generation = this.ipc.relay.connectionGeneration;
        try {
            if (await completeReport(send))
                answered?.();
            this.failedReport = null;
            return generation === this.ipc.relay.connectionGeneration;
        }
        catch (error) {
            failedReport.generations.add(generation);
            if (failedReport.generations.size < 3)
                throw error;
            console.log('clipmonger: capture gave up');
            this.failedReport = null;
            return true;
        }
    }
    /** Keep recent interruptions through locks without growing an outage backlog. */
    queueInterruptedSensitive(pending) {
        const queue = this.privacyMemory.interruptedSensitive;
        const identity = this.privacyMemory.interruptedIdentity;
        const same = pending.identityHash === undefined ? undefined
            : queue.find(entry => entry.identityHash === pending.identityHash)
                ?? (identity?.identityHash === pending.identityHash ? identity : undefined);
        if (same) {
            this.privacyMemory.interruptedIdentity = same;
            return;
        }
        if (queue.length === 4)
            queue.shift();
        queue.push(pending);
        this.privacyMemory.interruptedIdentity = pending;
    }
    async deliverPendingSensitive(ready) {
        // The daemon retains the last refused token, so newer observations must
        // follow those whose reads were interrupted.
        while (this.privacyMemory.interruptedSensitive.length > 0 && ready()) {
            const first = this.privacyMemory.interruptedSensitive[0];
            await this.deliverSensitive(first);
            if (this.privacyMemory.interruptedSensitive[0] === first)
                return;
        }
        if (this.privacyMemory.interruptedSensitive.length === 0 && ready())
            await this.deliverSensitive();
    }
    async deliverSensitive(pending = this.pendingSensitive) {
        if (!pending)
            return;
        const fingerprint = `${pending.interrupted ? 'interrupted-sensitive' : 'sensitive'}:${pending.ownerGeneration}:${pending.key}`;
        const report = this.beginReport(fingerprint, pending.initial, pending.ownerGeneration);
        pending.reportKey ??= report.reportKey;
        const delivered = await this.deliverReport(fingerprint, () => this.ipc.request(captureReportRequest(this.ipc.nextId(), {
            clip: newClipId(), origin: 'Clipboard', source_app: null,
            sensitive: pending.strictMimes.length === 0,
            offers: pending.strictMimes.map(mime => ({ mime, bytes_hint: null })), initial: report.initial,
        }, {}, pending.reportKey, pending.token)));
        if (delivered) {
            const currentIdentity = !pending.interrupted || (pending.identityHash !== undefined
                && pending.identityHash === this.sensitiveRead?.identityHash);
            if (pending.ownerGeneration === this.ownerGeneration && currentIdentity)
                this.sensitiveReported = pending.key;
            if (this.sensitiveRead?.generation === pending.ownerGeneration && this.sensitiveRead.key === pending.key && currentIdentity)
                this.sensitiveRead.reported = true;
            const interruptedIndex = this.privacyMemory.interruptedSensitive.indexOf(pending);
            if (interruptedIndex !== -1)
                this.privacyMemory.interruptedSensitive.splice(interruptedIndex, 1);
            if (this.pendingSensitive === pending)
                this.pendingSensitive = null;
            this.pendingReport = null;
        }
    }
    /** Tell the daemon that a denylisted program's copy was left alone, so that
     * the popup can say so and offer to empty the clipboard. Nothing of the
     * copy is sent. A daemon that does not know `refused` notes it as private. */
    async deliverAppRefusal(generation) {
        const fingerprint = `app:${generation}`;
        const report = this.beginReport(fingerprint, false, generation);
        const delivered = await this.deliverReport(fingerprint, () => this.ipc.request(captureReportRequest(this.ipc.nextId(), {
            clip: newClipId(), origin: 'Clipboard', source_app: null, sensitive: true, refused: 'app', offers: [], initial: false,
        }, {}, report.reportKey, this.clipboardToken(generation))));
        if (delivered) {
            this.refusalReported = generation;
            this.pendingReport = null;
        }
    }
    /** Tell the daemon that the clipboard holds nothing it can take, so that an
     * earlier write of ours no longer counts as its content. `unread`: a format
     * that is there could not be read, as only another program's can. */
    async reportNothing(nothing, generation, initial, mimes, ready, unread = false, checked) {
        if (generation !== this.ownerGeneration || this.nothingReported === generation)
            return;
        // What was there at the start is no change, and GNOME's kept copy stands
        // for the one it was made from.
        const source = this.privacyMemory.copySource;
        const kept = source?.generation === generation && !source.unseen
            && (source.focus?.afterQuit === true || source.kept !== undefined || source.retainedSeen !== undefined);
        // Refused text already has a native digest when it can be identified.
        // Matching format names alone cannot identify it as a write of ours.
        const own = this.ownWrite?.generation === generation ? this.ownWrite : null;
        const matchesOwn = checked === undefined ? mimes.some(mime => own?.families.includes(contentFamily(mime)))
            : this.matchesOwnWrite(checked);
        const ours = own !== null && (this.selectionHandler !== null || (!unread
            && (Date.now() <= own.until || (own.keepUntilChanged && checked !== undefined))
            && matchesOwn));
        if (initial)
            this.nothingReported = generation;
        if (initial || kept || ours || !ready())
            return;
        if (this.selectionHandler === null)
            this.ownWrite = null;
        const fingerprint = `nothing:${generation}`;
        const report = this.beginReport(fingerprint, false, generation);
        const delivered = await this.deliverReport(fingerprint, () => this.ipc.request(captureReportRequest(this.ipc.nextId(), {
            clip: newClipId(), origin: 'Clipboard', source_app: null, sensitive: false, nothing, offers: [], truncated: [], initial: false,
        }, {}, report.reportKey)));
        if (!delivered)
            return;
        this.nothingReported = generation;
        this.pendingReport = null;
        // The same content copied again is a copy the daemon has to hear of.
        this.diff.forget();
    }
    armUncertainText(generation, key = null) {
        // Several unread copies share one refusal. Recovering just one cannot
        // identify the others, so only a single arming owner can lift it early.
        const source = this.privacyMemory.uncertainSource;
        this.privacyMemory.uncertainSource = !this.privacyMemory.uncertainText ? { generation, key }
            : source?.generation === generation && source.key === key ? source : null;
        if (!this.privacyMemory.uncertainText)
            console.warn('clipmonger: unidentified password refusal armed for text and markup copies');
        this.privacyMemory.uncertainText = true;
        this.privacyMemory.uncertainTextExpiresAt = GLib.get_monotonic_time() + HOUR_US;
        this.privacyMemory.uncertainTextStartedAt = GLib.get_real_time();
    }
    liftUncertainText() {
        if (!this.privacyMemory.uncertainText)
            return;
        this.privacyMemory.uncertainText = false;
        this.privacyMemory.uncertainTextExpiresAt = 0;
        this.privacyMemory.uncertainTextStartedAt = 0;
        this.privacyMemory.uncertainSource = null;
        console.warn('clipmonger: unidentified password refusal lifted');
    }
    /** What a copy that GNOME does not list offers, found by asking for the
     * password mark and then for each format by name. null while nothing of it
     * may be read. The answers stand for as long as the owner does. */
    async unlistedMimes(reads, clipboard, generation, polledAt, focusedAppIds) {
        if (this.unlisted?.generation !== generation)
            this.unlisted = { generation, since: polledAt, mimes: null };
        const copy = this.unlisted;
        // Without owner signals nothing shows that it is still the same owner.
        if (this.diff.skipUnlisted || this.selectionHandler === null)
            return null;
        if (copy.mimes)
            return copy.mimes;
        if (this.privacyMemory.handled?.generation === generation
            || GLib.get_monotonic_time() - copy.since < LISTING_TIMEOUT_US
            || this.ipc.relay.state !== 'Ready' || this.ipc.relay.capturePaused || this.ipc.captureReady === false)
            return null;
        const stale = () => reads.cancelled || generation !== this.ownerGeneration;
        const mark = await probeFormat(reads, clipboard, PASSWORD_HINT_MIME);
        if (mark === null || stale())
            return null;
        let marked = mark !== 'missing';
        let answersAll = false;
        if (mark !== 'missing' && new TextDecoder().decode(mark).trim() !== 'secret') {
            const unoffered = await probeFormat(reads, clipboard, UNOFFERED_MIME);
            if (unoffered === null || stale())
                return null;
            // An owner that says what it lacks does have the mark, even an empty one.
            // Otherwise the mark counts when it is answered unlike a made-up name.
            marked = unoffered === 'missing' || (mark.length > 0) !== (unoffered.length > 0);
            answersAll = !marked && mark.length > 0;
        }
        // A denylisted program's copy is refused without looking any further.
        if (!marked && this.diff.preflight([], focusedAppIds) !== null)
            return copy.mimes = ['text/plain'];
        if (marked)
            this.hintedOwner = generation;
        // Nothing but the text of an owner that answers any name can be believed.
        const targets = marked ? [...TEXT_TARGETS, ...MARKUP_TARGETS]
            : [...new Set([...TEXT_TARGETS, ...(answersAll ? [] : this.diff.formats)])].filter(mime => this.diff.wants(mime));
        const found = marked ? [PASSWORD_HINT_MIME] : [];
        for (const target of targets) {
            const offered = await probeFormat(reads, clipboard, target);
            // A marked copy is refused whether or not its text answers.
            if (stale() || (offered === null && !marked))
                return null;
            if (offered === null || (offered !== 'missing' && offered.length > 0))
                found.push(target);
        }
        return copy.mimes = found;
    }
    async pollOnce() {
        this.ipc.relay.resumeCaptureIfDue();
        // Screen locks retain privacy memory, but an old password must not shadow
        // unrelated copies for the remainder of the Shell process.
        this.privacyMemory.sensitiveTexts = this.privacyMemory.sensitiveTexts.filter(entry => !hourOver(entry.expiresAt, entry.startedAt));
        if (this.privacyMemory.uncertainText
            && hourOver(this.privacyMemory.uncertainTextExpiresAt, this.privacyMemory.uncertainTextStartedAt))
            this.liftUncertainText();
        if (this.captureBlockedByDenylist())
            return;
        const reads = this.reads;
        let current = { ids: [], appId: null, popup: true };
        try {
            current = focusedWindowIds();
        }
        catch { /* unknown focus uses the last poll's fallback */ }
        // Only a copy witnessed by this relay can override the current focus. A
        // remembered source may predate an unseen copy while disabled, so it can
        // only add a refusal. Popup-derived or missing samples still need the union.
        const noted = this.ownerFocus;
        const source = this.selectionHandler === null
            ? copySource(current, this.previousFocus, this.lastOtherFocus)
            : noted?.afterQuit ? noted
                : this.observedOwnerChange && this.ownerFocus && !this.ownerFocus.popup ? this.ownerFocus
                    // A sample taken while the popup was focused holds the window before it.
                    : copySource(current.popup ? this.lastOtherFocus : current, this.ownerFocus ? { ...this.ownerFocus, popup: false } : current, this.lastOtherFocus);
        const { ids: focusedAppIds, appId: focusedAppId, windows: sourceWindows } = source;
        // Such a program may be one of the ignored ones.
        const unknownProgram = noted?.afterQuit === true && noted.ids.length === 0
            && this.diff.denylist.some((entry) => programName(entry) !== '');
        this.previousFocus = current;
        if (!current.popup)
            this.lastOtherFocus = current;
        if (this.diff.isReading)
            return;
        this.diff.setReading(true);
        const initial = this.initialCapture;
        const ownerGeneration = this.ownerGeneration;
        const selfWriteCount = this.selfWriteCount;
        const retainedSeen = this.recogniseKeptCopy()?.retainedSeen;
        const ownerChanged = this.ownerChanged;
        const readyAfterRead = () => {
            if (reads.cancelled || selfWriteCount !== this.selfWriteCount || this.captureBlockedByDenylist())
                return false;
            if (this.ipc.relay.state === 'Ready' && !this.ipc.relay.capturePaused && this.ipc.captureReady !== false)
                return true;
            // Keep the pending copy and its cache invalidation until delivery resumes.
            if (ownerGeneration === this.ownerGeneration)
                this.initialCapture = initial;
            this.ownerChanged ||= ownerChanged;
            return false;
        };
        this.initialCapture = false;
        try {
            // The hint was seen before the read was interrupted. Report that private
            // observation even if a lock replaced the relay or the owner is gone.
            if (this.privacyMemory.interruptedSensitive.length > 0 && readyAfterRead()) {
                try {
                    await this.deliverSensitive(this.privacyMemory.interruptedSensitive[0]);
                }
                finally {
                    // Delivery alone has not observed the clipboard found at startup.
                    if (ownerGeneration === this.ownerGeneration)
                        this.initialCapture = initial;
                }
                this.ipc.relay.recordSuccess();
                return;
            }
            // The original was refused, or we emptied the clipboard ourselves: there
            // is nothing to look at or report.
            if (retainedSeen === null || ownerGeneration === this.emptied
                // Already handled, so there is nothing to report as refused.
                || (unknownProgram && retainedSeen !== undefined)) {
                if (this.pendingSensitive && readyAfterRead()) {
                    await this.deliverPendingSensitive(readyAfterRead);
                    this.ipc.relay.recordSuccess();
                }
                // The kept copy of a marked password that no poll looked at.
                if (retainedSeen === null && this.privacyMemory.copySource?.unseen && readyAfterRead()) {
                    await this.reportNothing('unsupported', ownerGeneration, initial, [], readyAfterRead);
                    this.ipc.relay.recordSuccess();
                }
                return;
            }
            const clipboard = St.Clipboard.get_default();
            const polledAt = GLib.get_monotonic_time();
            // get_mimetypes has no watchdog of its own: if the clipboard owner never
            // answers, this await hangs, isReading wedges true, and every later tick
            // exits silently at the guard.
            this.discoveringMimes = true;
            const listed = await new Promise((resolve) => {
                let settled = false;
                let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
                    timer = null;
                    done(null);
                    return GLib.SOURCE_REMOVE;
                });
                const done = (m) => {
                    if (settled)
                        return;
                    settled = true;
                    unwatch();
                    if (timer !== null)
                        GLib.source_remove(timer);
                    resolve(Array.isArray(m) ? m : null);
                };
                const unwatch = reads.watch(() => done(null));
                try {
                    if (typeof clipboard.get_mimetypes !== 'function') {
                        done(null);
                        return;
                    }
                    const returned = clipboard.get_mimetypes(St.ClipboardType.CLIPBOARD);
                    if (returned && typeof returned.then === 'function')
                        returned.then(done, () => done(null));
                    else
                        done(returned);
                }
                catch {
                    done(null);
                }
            });
            this.discoveringMimes = false;
            if (reads.cancelled || selfWriteCount !== this.selfWriteCount || this.captureBlockedByDenylist())
                return;
            let mimes = listed;
            if (mimes === null) {
                try {
                    mimes = nativeMimes(globalThis.global?.display?.get_selection?.());
                }
                catch { /* no selection */ }
            }
            // An unlisted copy can be a marked password. Nothing of it is read unless
            // the user allows it, and then only after the mark was asked for.
            if (mimes === null) {
                this.discoveringMimes = true;
                mimes = await this.unlistedMimes(reads, clipboard, ownerGeneration, polledAt, focusedAppIds);
                this.discoveringMimes = false;
                if (reads.cancelled || selfWriteCount !== this.selfWriteCount || this.captureBlockedByDenylist())
                    return;
                if (mimes === null) {
                    if (!this.unlistedLogged)
                        console.log('clipmonger: clipboard formats unavailable, nothing is read');
                    this.unlistedLogged = true;
                    // Leave the copy as it was found for the next poll.
                    if (ownerGeneration === this.ownerGeneration)
                        this.initialCapture = initial;
                    const waiting = !this.diff.skipUnlisted && this.selectionHandler !== null
                        && GLib.get_monotonic_time() - this.unlisted.since < LISTING_TIMEOUT_US;
                    // A copy that was handled before its list went missing is still known.
                    if (!waiting && this.privacyMemory.handled?.generation !== ownerGeneration)
                        await this.reportNothing('unsupported', ownerGeneration, initial, [], readyAfterRead);
                    return;
                }
            }
            else {
                this.unlisted = null;
                this.unlistedLogged = false;
            }
            const boundedMimes = mimes.slice(0, 256);
            const interruptedIdentity = this.privacyMemory.interruptedIdentity;
            // Even refused ordinary text can replace an interrupted password. Its
            // first later identity must not be assigned to that earlier observation.
            if (interruptedIdentity && (interruptedIdentity.ownerGeneration !== ownerGeneration
                || interruptedIdentity.key !== boundedMimes.join('\n')))
                this.privacyMemory.interruptedIdentity = null;
            const negotiatedMimes = boundedMimes.map(mime => negotiableText(mime) ? 'text/plain' : mime);
            // Strict classification must see the text that negotiation can produce.
            // Keep every original name too, so no password hint is hidden by the cap.
            const preflightMimes = [...mimes, ...negotiatedMimes];
            const limitsKey = JSON.stringify([this.diff.maxBytes, this.diff.formatLimits]);
            if (limitsKey !== this.binaryLimitsKey) {
                this.binaryLimitsKey = limitsKey;
                this.binaryOffers.clear();
                this.textOffer = null;
                this.identityOffers.clear();
            }
            // Privacy signals precede source refusal decisions and ordinary reads.
            const privacy = this.diff.preflight(preflightMimes);
            this.hintedOwner = privacy?.kind === 'Sensitive' && privacy.reason === 'password-hint'
                ? ownerGeneration : null;
            const markHandled = (seen, handledMimes = mimes) => {
                this.privacyMemory.handled = { generation: ownerGeneration, mimes: handledMimes, seen };
                // A handled or refused copy takes its verdict with it, so a program that
                // restores the earlier content straight after adds no report.
                if (this.recopyFrom !== null && this.recopyFrom <= ownerGeneration)
                    this.recopyFrom = null;
            };
            // A copy kept out or unreadable still replaces what we wrote. The daemon
            // learns only that, never what was copied or why.
            const reportKeptOut = async (unread = false, checked = []) => {
                if (!readyAfterRead())
                    return;
                await this.reportNothing('unsupported', ownerGeneration, initial, mimes, readyAfterRead, unread, checked);
                this.ipc.relay.recordSuccess();
            };
            if (privacy?.kind === 'Sensitive') {
                if (this.selectionHandler === null)
                    this.ownWrite = null;
                markHandled(null);
                // A hinted copy separates unhinted re-offers even without owner signals.
                if (this.selectionHandler === null)
                    this.privacyMemory.uncertainRefusedKey = null;
                const key = boundedMimes.join('\n');
                // Strict mode must not count a second skip for the kept copy of a captured one.
                if (retainedSeen && privacy.reason === 'strict')
                    this.sensitiveReported = key;
                if (this.sensitiveRead?.key !== key || this.sensitiveRead.generation !== ownerGeneration)
                    this.sensitiveRead = { key, generation: ownerGeneration, hashed: false, failures: 0, uncertain: false };
                const observation = this.sensitiveRead;
                const previousHash = this.sensitiveTextHash;
                let identifiedInterrupted = false;
                // Delivery and text observation have separate lifetimes: a delivered
                // marker must not discard the remaining failed-read allowance.
                const target = privacy.reason === 'strict' ? null : textTransferTarget(boundedMimes)
                    ?? boundedMimes.find(m => m.length <= 128 && m.split(';')[0].trim() === 'text/plain'
                        && textCharacterWidth(textCharset(m)) !== null) ?? null;
                // Unsupported text still counts as a failed identity observation,
                // without requesting bytes that cannot be converted safely.
                const hasText = target !== null || boundedMimes.some(textBearingMime);
                // Markup alone can carry the password, with no text identity to read.
                if (privacy.reason === 'password-hint' && !hasText && !observation.uncertain
                    && boundedMimes.some(mime => this.mayCarryPassword(mime))) {
                    this.armUncertainText(ownerGeneration, key);
                    observation.uncertain = true;
                }
                if (privacy.reason !== 'strict' && hasText && ((!observation.hashed && observation.failures < 3) || (this.selectionHandler === null && observation.failures < 3))) {
                    // St cannot cap a transfer. If Mutter's bounded API is missing,
                    // keep the last known hash rather than pulling a whole secret.
                    const bound = this.diff.maxBytes;
                    const transfer = target === null ? null : readBounded(reads, this.boundedState, 'text/plain', target, bound, bound, true, bound, true);
                    const secret = transfer ? await transfer : null;
                    // A paste replaces the observation without a generation change when
                    // owner signals are unavailable. The read belongs to the earlier copy.
                    if (selfWriteCount !== this.selfWriteCount)
                        return;
                    // Mutter may serve the replacement selection while this read waits.
                    // Its text belongs to the new owner, never to the hinted copy.
                    // A closed pipe can look like successful empty text. Arm before a
                    // replacement owner can re-offer it, and keep the remaining retries.
                    const emptyIdentity = secret != null && (secret.bytes?.length ?? secret.sizeHint ?? 0) === 0;
                    if ((!secret || emptyIdentity || reads.cancelled || ownerGeneration !== this.ownerGeneration) && !observation.uncertain) {
                        // A cancelled read finishes after stop(), too late to name an owner.
                        this.armUncertainText(ownerGeneration, reads.cancelled ? null : key);
                        observation.uncertain = true;
                    }
                    if (reads.cancelled || ownerGeneration !== this.ownerGeneration) {
                        if (!observation.reported) {
                            // Keep the interrupted observation apart from a newer password
                            // whose identity can still be learned while delivery is paused.
                            const pending = this.pendingSensitive;
                            if (pending?.key === key && pending.ownerGeneration === ownerGeneration) {
                                // An earlier attempt may have arrived without its reply.
                                // Retry that skip with its original report key.
                                pending.interrupted = true;
                                this.queueInterruptedSensitive(pending);
                                this.pendingSensitive = null;
                            }
                            else {
                                this.queueInterruptedSensitive({ key, initial, ownerGeneration, hashed: observation.hashed, strictMimes: [],
                                    interrupted: true, token: this.clipboardToken(ownerGeneration), identityHash: observation.identityHash });
                            }
                            if (readyAfterRead())
                                await this.deliverSensitive(this.privacyMemory.interruptedSensitive[0]);
                        }
                        return;
                    }
                    if (!secret || emptyIdentity) {
                        observation.failures++;
                        if (observation.failures === 3)
                            console.warn('clipmonger: sensitive clipboard identity unavailable after three attempts');
                    }
                    else {
                        observation.hashed = true;
                        observation.failures = 0;
                        observation.uncertain = false;
                        const uncertainSource = this.privacyMemory.uncertainSource;
                        // Without owner signals the generation never changes, so it cannot
                        // tell this password from another with the same formats.
                        if (this.selectionHandler !== null && uncertainSource?.generation === ownerGeneration
                            && uncertainSource.key === key)
                            this.liftUncertainText();
                        const hash = secret.identityHash ?? secret.hash;
                        if (hash) {
                            observation.identityHash = hash;
                            this.rememberSensitiveText(hash, bound);
                            const interrupted = this.privacyMemory.interruptedIdentity;
                            if (interrupted?.ownerGeneration === ownerGeneration && interrupted.key === key) {
                                // The first successful identity belongs to this observation,
                                // whether its skip is still queued or has already arrived.
                                interrupted.identityHash ??= hash;
                                identifiedInterrupted = interrupted.identityHash === hash;
                                if (identifiedInterrupted) {
                                    const queue = this.privacyMemory.interruptedSensitive;
                                    // A newly learned digest can unite interruptions that were
                                    // unidentified when queued. Keep the oldest delivery key.
                                    const first = queue.includes(interrupted)
                                        ? queue.find(entry => entry.identityHash === hash) : interrupted;
                                    this.privacyMemory.interruptedSensitive = queue.filter(entry => entry === first || entry.identityHash !== hash);
                                    this.privacyMemory.interruptedIdentity = first;
                                }
                            }
                            if (identifiedInterrupted) {
                                this.sensitiveReported = key;
                            }
                        }
                    }
                }
                // No signal or format list can tell a second unreadable password from
                // the first, so its hour runs from when one was last seen.
                if (this.selectionHandler === null && observation.uncertain)
                    this.armUncertainText(ownerGeneration, key);
                // Without signals, the native identity distinguishes hinted copies
                // even while disconnected and even when their MIME names match.
                if (this.selectionHandler === null && previousHash !== this.sensitiveTextHash && !identifiedInterrupted)
                    this.sensitiveReported = null;
                if (this.sensitiveReported === key) {
                    if (readyAfterRead())
                        this.ipc.relay.recordSuccess();
                    return;
                }
                if (this.pendingSensitive?.key !== key || this.pendingSensitive.ownerGeneration !== ownerGeneration)
                    this.pendingSensitive = { key, initial: initial && ownerGeneration === this.ownerGeneration, ownerGeneration, hashed: observation.hashed,
                        strictMimes: privacy.reason === 'strict' ? this.diff.strictRefusalMimes(mimes) : [], token: this.clipboardToken(ownerGeneration) };
                this.pendingSensitive.identityHash = observation.identityHash;
                this.pendingSensitive.hashed = observation.hashed;
                this.pendingSensitive.initial &&= ownerGeneration === this.ownerGeneration;
                if (!readyAfterRead())
                    return;
                await this.deliverPendingSensitive(readyAfterRead);
                this.ipc.relay.recordSuccess();
                return;
            }
            if (this.selectionHandler === null && !boundedMimes.some(mime => this.mayCarryPassword(mime)))
                this.resetSensitiveObservation();
            // Without an identity, changed text names or markup cannot distinguish
            // an ordinary copy from a manager's re-offer of the password.
            if (this.privacyMemory.uncertainText && boundedMimes.some(mime => this.mayCarryPassword(mime))) {
                markHandled(null);
                // Polling has no owner generation changes; format changes are the
                // available evidence of a distinct copy without reading its contents.
                const key = this.selectionHandler === null
                    ? `mimes:${boundedMimes.slice().sort().join('\n')}` : `owner:${ownerGeneration}`;
                if (this.privacyMemory.uncertainRefusedKey !== key) {
                    this.privacyMemory.uncertainRefusedKey = key;
                    console.warn('clipmonger: copy kept out because it may be a re-offered password');
                }
                await reportKeptOut();
                return;
            }
            // An intervening picture or file copy also distinguishes the next copy
            // when it returns to the preceding text formats without an owner signal.
            if (this.selectionHandler === null)
                this.privacyMemory.uncertainRefusedKey = null;
            const sourcePrivacy = this.diff.preflight(preflightMimes, focusedAppIds)
                ?? (unknownProgram ? { kind: 'Ignore', reason: 'denylist' } : null);
            if (this.selectionHandler !== null) {
                if (this.refusedSource && this.refusedSource.generation !== ownerGeneration)
                    this.refusedSource = null;
                if (sourcePrivacy?.kind === 'Ignore' && sourcePrivacy.reason === 'denylist')
                    this.refusedSource = { generation: ownerGeneration, selection: this.selection, mimes: selectionMimes(this.selection) };
            }
            const refused = sourcePrivacy !== null || (this.refusedSource !== null && this.selectionHandler !== null);
            if (refused)
                markHandled(null);
            if (!readyAfterRead())
                return;
            if (this.pendingSensitive)
                await this.deliverPendingSensitive(readyAfterRead);
            if (!readyAfterRead())
                return;
            if (refused) {
                // A copy found at startup may be long gone from the user's mind.
                if (initial)
                    this.refusalReported = ownerGeneration;
                else if (this.refusalReported !== ownerGeneration && ownerGeneration === this.ownerGeneration)
                    await this.deliverAppRefusal(ownerGeneration);
                this.ipc.relay.recordSuccess();
                return;
            }
            const binaryReadOwner = `${ownerGeneration}:${boundedMimes.slice().sort().join('\n')}`;
            if (binaryReadOwner !== this.binaryReadOwner) {
                this.binaryReadOwner = binaryReadOwner;
                this.binaryOffers.clear();
                this.identityOffers.clear();
                this.binaryReadFailures = 0;
                this.identityReadFailures = 0;
            }
            // Select UTF-8 MIME variants alike, but request the owner's original name.
            let selected = this.diff.captureMimes(negotiatedMimes);
            if (this.sensitiveTextHash !== null && !selected.some(textBearingMime)) {
                // Without a text identity, rich text could still carry the password.
                // Keep pictures and file lists; custom text formats need the same care.
                selected = selected.filter(mime => !this.mayCarryPassword(mime));
                if (selected.length === 0) {
                    markHandled(null);
                    await this.reportNothing(mimes.length === 0 ? 'emptied' : 'unsupported', ownerGeneration, initial, mimes, readyAfterRead);
                    return;
                }
            }
            // A producer can change its advertised formats without a new owner.
            // Keep at most the formats this poll can actually report. Expired
            // password identities must also release their cached refusals.
            const selectedNames = new Set(selected);
            for (const [mime, entry] of this.binaryOffers)
                if (!selectedNames.has(mime) || (entry.identityFailed && this.sensitiveTextHash === null))
                    this.binaryOffers.delete(mime);
            for (const mime of this.identityOffers.keys())
                if (!selectedNames.has(mime))
                    this.identityOffers.delete(mime);
            const offers = selected.filter(officeDocumentOffer).map((mime) => ({ mime, sizeHint: 0 }));
            const failedBinaryOffers = [];
            const failedIdentityOffers = [];
            let textRead = false;
            let exhaustedText = false;
            let textMissing = false;
            let discardOfficePictures = null;
            // A change during this read sets the flag again for the next poll.
            const changed = this.ownerChanged || this.selectionHandler === null;
            if (changed) {
                // Polling must reread changing content, but a deterministic refusal
                // remains private until its MIME list changes or the password expires.
                for (const [mime, entry] of this.binaryOffers)
                    if (this.ownerChanged || !entry.identityFailed || entry.retryable)
                        this.binaryOffers.delete(mime);
                this.textOffer = null;
                this.identityOffers.clear();
            }
            this.ownerChanged = false;
            // Office pictures are useful only after checking whether the text is visible.
            // Read text first even when the owner lists its images before its text.
            const advertisedOrder = new Map(selected.map((mime, index) => [mime, index]));
            selected.sort((a, b) => Number(b.startsWith('text/plain')) - Number(a.startsWith('text/plain')));
            for (const mime of selected) {
                if (officeDocumentOffer(mime))
                    continue;
                if (!this.diff.wants(mime))
                    continue;
                // Format limits decide whether to drop one format before applying the whole-copy cap.
                const maxBytes = this.diff.maxBytes;
                const limit = formatLimit(mime, this.diff.formatLimits) || maxBytes;
                // Other parameters name distinct native formats, so preserve their bytes and names.
                if (mime === 'text/plain' || mime === 'text/plain;charset=utf-8' || mime === 'UTF8_STRING') {
                    // Every text target carries the same text: read it once.
                    if (textRead)
                        continue;
                    textRead = true;
                    // Keep the fallback stable so a late answer cannot create a second
                    // history entry. Without owner signals, polling must still recover.
                    if (this.selectionHandler !== null && this.exhaustedTextOwner === this.ownerGeneration) {
                        if (this.sensitiveTextHash !== null) {
                            await reportKeptOut(true);
                            return;
                        }
                        textMissing = true;
                        continue;
                    }
                    // get_text may answer via callback or via a returned promise,
                    // depending on Shell version; a callback that never fires must
                    // not wedge isReading.
                    // St takes bare text/plain as UTF-8 but cannot cap the read, so
                    // request those bytes directly when nothing better is offered.
                    // Declared charsets use the same bounded conversion as sensitive text.
                    const target = textTransferTarget(boundedMimes)
                        ?? (boundedMimes.includes('text/plain') ? 'text/plain' : null);
                    const normalizeText = target !== null && CHARSET_TEXT_MIME.test(target) && !UTF8_TEXT_MIME.test(target);
                    const textMime = normalizeText ? 'text/plain;charset=utf-8' : 'text/plain';
                    const identity = this.sensitiveTextHash !== null;
                    const bound = this.sensitiveTextBound;
                    const bounds = this.sensitiveTextBounds;
                    const key = `${ownerGeneration}:${target}:${limit}:${this.diff.maxBytes}:${identity}:${bounds}`;
                    const textOffer = this.textOffer?.key === key ? this.textOffer.offer
                        : await readOffer(reads, this.boundedState, clipboard, textMime, target, limit, this.diff.maxBytes, true, identity, bound, normalizeText, boundedMimes.includes('text/plain'), bounds);
                    if (!readyAfterRead())
                        return;
                    // A new owner needs its own allowance, including when it changes
                    // while an old owner's text read is waiting on the watchdog.
                    if (ownerGeneration !== this.ownerGeneration)
                        return;
                    if (textOffer)
                        this.textOffer = { key, offer: textOffer };
                    const textReadOwner = binaryReadOwner;
                    if (textReadOwner !== this.textReadOwner) {
                        this.textReadOwner = textReadOwner;
                        this.textReadFailures = 0;
                    }
                    if (textOffer === null) {
                        this.textReadFailures++;
                        if (this.textReadFailures < 3) {
                            // Keep a startup observation initial while retrying
                            // its text, so a delayed read cannot duplicate old history.
                            this.initialCapture = initial;
                            this.ipc.relay.recordSuccess();
                            return;
                        }
                        exhaustedText = true;
                        // Failed conversion exhausts this owner; a transient St failure may still recover.
                        if (this.boundedState.conversionFailed)
                            this.exhaustedTextOwner = ownerGeneration;
                    }
                    else
                        this.textReadFailures = 0;
                    if (textOffer === null && this.sensitiveTextHash !== null) {
                        await reportKeptOut(true);
                        return;
                    }
                    if (!this.loggedFirstRead) {
                        this.loggedFirstRead = true;
                        console.log(`clipmonger: clipboard read (${mimes.length} mimes, text=${textOffer?.bytes?.length ?? 'unavailable'} bytes)`);
                    }
                    if (textOffer && (textOffer.sizeHint || textOffer.bytes?.length)) {
                        // Cached identities use each secret's original bound, so unchanged
                        // clipboard polls do no native byte work.
                        if (this.matchesSensitiveText(textOffer)) {
                            markHandled(null);
                            await reportKeptOut(false, [textOffer]);
                            return;
                        }
                        offers.push(textOffer);
                    }
                    else
                        textMissing = true;
                }
                else {
                    if (failedIdentityOffers.length > 0 && mime.split(';')[0].trim() !== 'text/plain')
                        continue;
                    if (mime.startsWith('image/')) {
                        // All plain text, including cached exact targets, is available now.
                        // Decide once so discarded pictures cannot delay the text report.
                        discardOfficePictures ??= this.diff.officePicturePolicy(offers, focusedAppIds).discard;
                        if (discardOfficePictures)
                            continue;
                    }
                    if (this.diff.skipRead(mime, offers)) {
                        offers.push({ mime, sizeUnknown: true });
                        continue;
                    }
                    // Images, file lists and rich text: read the bytes, so the extension
                    // (the only capture path on GNOME Wayland) stores the whole clip.
                    // Without the owner-changed signal every poll reads (fallback).
                    const cached = this.binaryOffers.get(mime);
                    // A larger limit needs fresh bytes instead of the old bounded prefix.
                    if (cached?.limit === limit && cached.maxBytes === maxBytes) {
                        if (cached.identityFailed && this.sensitiveTextHash !== null) {
                            await reportKeptOut(true);
                            return;
                        }
                        if (!cached.identityFailed)
                            offers.push(cached.offer);
                        continue;
                    }
                    // Parameterized text keeps its native bytes, but a former secret
                    // still needs the converted identity used by ordinary text.
                    if (mime.split(';')[0].trim() === 'text/plain' && this.sensitiveTextHash !== null) {
                        const bound = this.sensitiveTextBound;
                        const bounds = this.sensitiveTextBounds;
                        const key = `identity:${ownerGeneration}:${mime}:${limit}:${maxBytes}:${bounds}`;
                        const cachedIdentity = this.identityOffers.get(mime);
                        const transfer = cachedIdentity?.key === key ? null
                            : readBounded(reads, this.boundedState, mime, mime, bound, bound, true, bound, true, bounds);
                        const identity = cachedIdentity?.key === key ? cachedIdentity.offer : transfer ? await transfer : null;
                        if (!readyAfterRead() || ownerGeneration !== this.ownerGeneration)
                            return;
                        if (!identity) {
                            // Without an identity, raw bytes could expose a former secret.
                            // Transient failures need another identity attempt on a later poll.
                            // Unsupported or unconvertible text and an unavailable API stay refused.
                            failedIdentityOffers.push({ offer: { mime }, limit, maxBytes, identityFailed: true,
                                retryable: !this.boundedState.permanentFailure });
                            continue;
                        }
                        this.identityOffers.set(mime, { key, offer: identity });
                        if (this.matchesSensitiveText(identity)) {
                            markHandled(null);
                            await reportKeptOut(false, [identity]);
                            return;
                        }
                    }
                    const read = await readOffer(reads, this.boundedState, clipboard, mime, mime, limit, maxBytes);
                    if (!readyAfterRead())
                        return;
                    if (ownerGeneration !== this.ownerGeneration)
                        return;
                    // Hash once per owner change, natively: the cached offer keeps it,
                    // so later polls never re-hash a large image.
                    const offer = read ?? { mime, sizeHint: 0 };
                    // Cache the fallback too: a broken owner gets only three requests
                    // and cannot turn the same copy into a second clip on a later poll.
                    const entry = { offer, limit, maxBytes };
                    if (read === null)
                        failedBinaryOffers.push(entry);
                    else
                        this.binaryOffers.set(mime, entry);
                    offers.push(offer);
                }
            }
            if (!readyAfterRead())
                return;
            // Spend one retry per poll, after reading every needed format. Successful
            // formats stay cached while the same owner's broken formats are retried.
            // Identity refusals must not spend the raw reads' allowance: a recovered
            // identity or an expired password hash can still meet a transient read error.
            this.binaryReadFailures = failedBinaryOffers.length > 0 ? this.binaryReadFailures + 1 : 0;
            this.identityReadFailures = failedIdentityOffers.length > 0 ? this.identityReadFailures + 1 : 0;
            if (this.binaryReadFailures >= 3)
                for (const entry of failedBinaryOffers)
                    this.binaryOffers.set(entry.offer.mime, entry);
            if (this.identityReadFailures >= 3)
                for (const entry of failedIdentityOffers)
                    if (!entry.retryable)
                        this.binaryOffers.set(entry.offer.mime, entry);
            if ((failedBinaryOffers.length > 0 && this.binaryReadFailures < 3) ||
                (failedIdentityOffers.length > 0 && this.identityReadFailures < 3)) {
                this.initialCapture = initial;
                this.ipc.relay.recordSuccess();
                return;
            }
            if (failedIdentityOffers.length > 0) {
                await reportKeptOut(true);
                return;
            }
            // Text must be read first for policy, while the report keeps the owner's order.
            const rank = (mime) => advertisedOrder.get(mime)
                ?? (mime === 'text/plain;charset=utf-8' ? advertisedOrder.get('text/plain') : undefined) ?? selected.length;
            offers.sort((a, b) => rank(a.mime) - rank(b.mime));
            if (retainedSeen && !offers.some((offer) => {
                const hash = retainedSeen[contentFamily(offer.mime)];
                return offer.hash !== undefined && hash !== undefined && offer.hash !== hash;
            })) {
                this.ipc.relay.recordSuccess();
                return;
            }
            // Only a copy read in full, from the owner it was read from, can be handled.
            const complete = ownerGeneration === this.ownerGeneration && !textMissing
                && !offers.some((offer) => offer.sizeHint === 0 && !officeDocumentOffer(offer.mime));
            // Password identities and uncertain re-offers returned before this point.
            // A fully read ordinary copy replaces the preceding privacy observation,
            // even when it matches the last history entry and needs no report.
            if (this.selectionHandler === null && complete && offers.length > 0)
                this.resetSensitiveObservation();
            const markFinished = (handledMimes) => {
                if (complete)
                    markHandled(Object.fromEntries(offers.flatMap((offer) => offer.hash ? [[contentFamily(offer.mime), offer.hash]] : [])), handledMimes);
            };
            if (this.selectionHandler === null && this.ownWrite?.keepUntilChanged) {
                if (offers.length === this.ownWrite.identities.length && this.matchesOwnWrite(offers)) {
                    markFinished();
                    this.ipc.relay.recordSuccess();
                    return;
                }
                this.ownWrite = null;
            }
            const recopy = this.recopyFrom !== null && ownerGeneration >= this.recopyFrom;
            const decision = this.diff.decide({ offers, focusedAppId: focusedAppIds, nowMs: Date.now(),
                ownerGeneration: this.selectionHandler === null ? undefined : ownerGeneration, recopy });
            // Only an empty fallback needs more text reads; a known copy is already covered.
            if (exhaustedText && (decision.kind === 'Report' || (decision.kind === 'Ignore' && decision.reason !== 'empty')))
                this.exhaustedTextOwner = ownerGeneration;
            const empty = decision.kind === 'Ignore' && decision.reason === 'empty';
            // Without owner signals one generation can be emptied more than once.
            if (!empty && this.selectionHandler === null)
                this.nothingReported = null;
            if (empty) {
                // Formats that were never listed are unknown, even if none answered.
                await this.reportNothing(mimes.length === 0 && this.unlisted === null ? 'emptied' : 'unsupported', ownerGeneration, initial, mimes, readyAfterRead, textMissing);
            }
            else if (decision.kind === 'Report') {
                // Another copy: without owner signals nothing else ends our write.
                if (this.selectionHandler === null)
                    this.ownWrite = null;
                const report = this.beginReport(decision.fingerprint, initial && ownerGeneration === this.ownerGeneration, ownerGeneration);
                let answered = false;
                let reply;
                const delivered = await this.deliverReport(decision.fingerprint, async () => { reply = await emitCaptureReport(this.ipc.nextId, (frame) => this.ipc.request(frame), decision.offers, decision.truncated, focusedAppId, decision.truncatedOffers, focusedAppIds, decision.officePictures, report.initial, report.reportKey, this.clipboardToken(ownerGeneration), sourceWindows); }, () => { answered = true; });
                if (answered) {
                    const tooLarge = decision.truncated.length > 0 && !decision.officePictures;
                    const accepted = reply?.accepted !== false;
                    if (!tooLarge)
                        markFinished();
                    else if (accepted) {
                        // Only the size is in history, so the smaller formats must still be
                        // captured from the kept copy. All names of one text share its size.
                        const family = (mime) => textBearingMime(mime) ? 'text/plain' : mime;
                        const names = new Set(decision.truncated.map(family));
                        markFinished(mimes.filter(mime => names.has(family(mime))));
                    }
                    else if (!report.initial || this.privacyMemory.handled?.generation !== ownerGeneration) {
                        // The user may have chosen to skip this copy, so keep all of it out.
                        // After a lock, a refusal only repeats a copy already answered, and
                        // that first answer stays valid.
                        markFinished();
                    }
                }
                else if (delivered)
                    this.unansweredGeneration = ownerGeneration;
                if (delivered) {
                    this.diff.commitReport(decision);
                    // A copy made while this report was in flight keeps its own verdict.
                    if (recopy && this.recopyFrom !== null && this.recopyFrom <= ownerGeneration)
                        this.recopyFrom = null;
                    this.pendingReport = null;
                }
            }
            else if (decision.kind === 'Ignore' && this.unansweredGeneration !== ownerGeneration
                && this.privacyMemory.handled?.generation !== ownerGeneration) {
                const before = this.privacyMemory.handled;
                markFinished();
                // Our own write has a name of its own.
                if (decision.reason === 'no-change')
                    this.followSameCopy(before);
            }
            this.ipc.relay.recordSuccess();
        }
        catch (e) {
            console.log(`clipmonger: capture poll failed: ${e instanceof Error ? e.message : String(e)}`);
            this.ipc.relay.recordFailure(e);
        }
        finally {
            this.diff.setReading(false);
        }
    }
}
