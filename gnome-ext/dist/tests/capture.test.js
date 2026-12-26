import './native-checksum.js';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { supportedTextCharsets, textCharacterWidth, CHARSET_TEXT_MIME } from '../src/charsets.js';
import { createHash } from 'node:crypto';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { readCalcTargets } from './calc-targets.js';
import { PollDiff, PASSWORD_HINT_MIME } from '../src/polddiff.js';
import { mergeConfig, POPUP_TITLE } from '../src/config.js';
import { createIdGen, encodeEnvelope as encodeEnvelopeBytes, TransportError, RequestTimeoutError } from '../src/codec.js';
const encodeEnvelope = (env) => encodeEnvelopeBytes(env).line;
import { Relay, FakeClock } from '../src/relay.js';
register('./shell-loader.js', import.meta.url);
const fixtureSingleByteLabels = new Set(`
ANSI_X3.4-1968 ANSI_X3.4-1986 ANSI_X3.4 ARMSCII-8 ASCII CP037 CP437 CP819 CP850 CP852
CP855 CP857 CP858 CP860 CP861 CP862 CP863 CP864 CP865 CP866
CP869 CP1250 CP1251 CP1252 CP1253 CP1254 CP1255 CP1256 CP1257 CP1258
CSASCII CSISOLATIN1 CSISOLATIN2 CSISOLATIN3 CSISOLATIN4 CSISOLATIN5 CSISOLATIN6 GEORGIAN-ACADEMY GEORGIAN-PS HP-ROMAN8
IBM037 IBM437 IBM819 IBM850 IBM852 IBM855 IBM857 IBM858 IBM860 IBM861
IBM862 IBM863 IBM864 IBM865 IBM866 IBM869 ISO-8859-1 ISO-8859-2 ISO-8859-3 ISO-8859-4
ISO-8859-5 ISO-8859-6 ISO-8859-7 ISO-8859-8 ISO-8859-9 ISO-8859-10 ISO-8859-11 ISO-8859-13 ISO-8859-14 ISO-8859-15
ISO-8859-16 ISO-IR-6 ISO-IR-100 ISO-IR-101 ISO-IR-109 ISO-IR-110 ISO-IR-126 ISO-IR-127 ISO-IR-138 ISO-IR-144
ISO-IR-148 ISO-IR-157 ISO-IR-166 ISO-IR-179 ISO-IR-199 ISO-IR-203 ISO-IR-226 ISO8859-1 ISO8859-2 ISO8859-3
ISO8859-4 ISO8859-5 ISO8859-6 ISO8859-7 ISO8859-8 ISO8859-9 ISO8859-10 ISO8859-11 ISO8859-13 ISO8859-14
ISO8859-15 ISO8859-16 ISO88591 ISO88592 ISO88593 ISO88594 ISO88595 ISO88596 ISO88597 ISO88598
ISO88599 ISO885910 ISO885911 ISO885913 ISO885914 ISO885915 ISO885916 ISO_646.IRV:1991 ISO_8859-1 ISO_8859-1:1987
ISO_8859-2 ISO_8859-2:1987 ISO_8859-3 ISO_8859-3:1988 ISO_8859-4 ISO_8859-4:1988 ISO_8859-5 ISO_8859-5:1988 ISO_8859-6 ISO_8859-6:1987
ISO_8859-7 ISO_8859-7:1987 ISO_8859-7:2003 ISO_8859-8 ISO_8859-8:1988 ISO_8859-9 ISO_8859-9:1989 ISO_8859-10 ISO_8859-10:1992 ISO_8859-14
ISO_8859-14:1998 ISO_8859-15 ISO_8859-15:1998 ISO_8859-16 ISO_8859-16:2001 KOI8-R KOI8-T KOI8-U KOI8R KOI8U
L1 L2 L3 L4 L5 L6 L7 L8 L10 LATIN1
LATIN2 LATIN3 LATIN4 LATIN5 LATIN6 LATIN7 LATIN8 LATIN9 LATIN10 MAC
MACINTOSH ROMAN8 TCVN5712-1 TCVN5712-1:1993 TIS-620 US-ASCII VISCII WINDOWS-1250 WINDOWS-1251 WINDOWS-1252
WINDOWS-1253 WINDOWS-1254 WINDOWS-1255 WINDOWS-1256 WINDOWS-1257 WINDOWS-1258 CP874
`.trim().split(/\s+/));
function nativeConvert(bytes, from) {
    const label = from.toUpperCase().replace(/ /g, '');
    if (!fixtureSingleByteLabels.has(label))
        throw new Error('unsupported fixture encoding');
    if (label.includes('ASCII') || label.startsWith('ANSI_X3.4')) {
        if (bytes.some(byte => byte > 127))
            throw new Error('invalid ASCII');
    }
    // Non-ASCII fixture vectors use Latin-1. Other fixed labels exercise ASCII.
    return new TextEncoder().encode(Array.from(bytes, byte => String.fromCharCode(byte)).join(''));
}
class OwnedBytes {
    data;
    constructor(bytes) { this.data = bytes.slice(); }
}
const ioErrorDomain = 1;
// Match gjs errors by their Gio class, domain and code, not just their message.
class IOErrorEnum extends Error {
    static FAILED = 0;
    static NOT_FOUND = 1;
    static CANCELLED = 19;
    domain = ioErrorDomain;
    code;
    constructor({ code, message }) {
        super(message);
        this.name = 'Gio.IOErrorEnum';
        this.code = code;
    }
    matches(domain, code) {
        return (domain === this.domain || domain === IOErrorEnum) && code === this.code;
    }
}
let boundedTransfer = null;
let conversions = [];
let charsetProbes = [];
let transferFinish = () => true;
let nullData = false;
let stolen = 0;
let ownerChanged = null;
let nativeOwner = {};
let nativeMimeTypes = null;
let nextSelectionHandler = 1;
const selectionHandlers = new Map();
let mimeRead = () => ['text/plain'];
let lastMimes = [];
let text = 'synthetic first clipboard';
let textRead = done => done(text);
let missingRemovals = [];
let nextTimer = 1;
const timers = new Map();
let hookFails = false;
let contentReads = [];
let textReads = 0;
let readOrder = [];
let focusWindow = null;
let contentBytes = new Uint8Array([1, 2]);
let contentRead = (_mime, done) => done({ get_data: () => contentBytes });
// Native digests; the hook lets a test act between the pieces of one payload.
let checksumUpdates = [];
let onChecksumUpdate = () => { };
const checksum = { new: () => {
        const hash = createHash('sha256');
        return { update: (bytes) => { hash.update(bytes); checksumUpdates.push(bytes.length); onChecksumUpdate(); },
            get_string: () => hash.digest('hex') };
    } };
class MemorySource {
    mimes;
    constructor(mimes) {
        this.mimes = mimes;
    }
    get_mimetypes() { return this.mimes; }
}
globalThis.__captureShell = {
    Gio: {
        IOErrorEnum, io_error_quark: () => ioErrorDomain,
        MemoryOutputStream: { new_resizable: () => {
                let data = new Uint8Array();
                return { write: (bytes) => { data = bytes; }, get_data_size: () => data.length,
                    close: () => { }, steal_as_bytes: () => { stolen++; return { get_data: () => nullData ? null : data }; } };
            } },
        Cancellable: class {
            cancelled = false;
            cancel() { this.cancelled = true; }
        },
    },
    St: { ClipboardType: { CLIPBOARD: 1 }, Clipboard: { get_default: () => ({
                get_mimetypes: () => {
                    const result = mimeRead();
                    if (Array.isArray(result))
                        lastMimes = result;
                    else
                        void result.then(mimes => { lastMimes = mimes; }, () => { });
                    return result;
                },
                get_text: (_type, done) => {
                    textReads++;
                    readOrder.push('text/plain');
                    return textRead(value => done(null, value));
                },
                get_content: (_type, mime, done) => {
                    readOrder.push(mime);
                    contentReads.push(mime);
                    return contentRead(mime, value => done(null, value));
                },
            }) } },
    Meta: { SelectionType: { SELECTION_CLIPBOARD: 1 }, SelectionSourceMemory: MemorySource },
    GLib: { uuid_string_random: () => '11111111-2222-4333-8444-555555555555', get_monotonic_time: () => 0, get_real_time: () => 0, ChecksumType: { SHA256: 0 }, Checksum: checksum, Bytes: { new: (bytes) => new OwnedBytes(bytes) },
        compute_checksum_for_bytes: (_type, bytes) => createHash('sha256').update(bytes instanceof OwnedBytes ? bytes.data : bytes).digest('hex'),
        convert: (bytes, to, from) => {
            assert.equal(to, 'UTF-8');
            if (bytes.length === 1 && bytes[0] === 0x20)
                charsetProbes.push(from);
            else
                conversions.push(from);
            if (bytes.length === 0)
                throw new Error('g_convert requires nonempty input');
            if (from.toUpperCase() === 'UCS-2LE' && bytes.length === 1)
                return [new Uint8Array(), 0];
            if (/^utf-?16(?:le|be)?$/i.test(from)) {
                const generic = /^utf-?16$/i.test(from);
                const bigBom = bytes[0] === 0xfe && bytes[1] === 0xff;
                const encoding = /be$/i.test(from) || (generic && bigBom) ? 'utf-16be' : 'utf-16le';
                const little = encoding === 'utf-16le';
                const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
                let consumed = 0;
                while (consumed + 2 <= bytes.length) {
                    const unit = view.getUint16(consumed, little);
                    if (unit >= 0xdc00 && unit <= 0xdfff)
                        throw new Error('invalid UTF-16 low surrogate');
                    if (unit >= 0xd800 && unit <= 0xdbff) {
                        if (consumed + 4 > bytes.length)
                            break;
                        const low = view.getUint16(consumed + 2, little);
                        if (low < 0xdc00 || low > 0xdfff)
                            throw new Error('invalid UTF-16 pair');
                        consumed += 4;
                    }
                    else
                        consumed += 2;
                }
                const value = new TextDecoder(encoding, { fatal: true, ignoreBOM: !generic }).decode(bytes.subarray(0, consumed));
                return [new TextEncoder().encode(value), consumed];
            }
            if (/^utf-?32(?:le|be)?$/i.test(from)) {
                const generic = /^utf-?32$/i.test(from);
                const bigBom = bytes[0] === 0 && bytes[1] === 0 && bytes[2] === 0xfe && bytes[3] === 0xff;
                const little = !/be$/i.test(from) && !(generic && bigBom);
                const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
                const points = [];
                let consumed = 0;
                while (consumed + 4 <= bytes.length) {
                    const point = view.getUint32(consumed, little);
                    if (point > 0x10ffff || (point >= 0xd800 && point <= 0xdfff))
                        throw new Error('invalid UTF-32');
                    if (!generic || consumed !== 0 || point !== 0xfeff)
                        points.push(point);
                    consumed += 4;
                }
                return [new TextEncoder().encode(String.fromCodePoint(...points)), consumed];
            }
            if (!/^utf-?8$/i.test(from))
                return [nativeConvert(bytes, from), bytes.length];
            for (let missing = 0; missing <= Math.min(3, bytes.length); missing++) {
                try {
                    new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, bytes.length - missing));
                    return [bytes.slice(0, bytes.length - missing), bytes.length - missing];
                }
                catch { /* a bounded transfer may end inside the last character */ }
            }
            throw new Error('invalid UTF-8');
        },
        PRIORITY_DEFAULT: 0, PRIORITY_HIGH: -100, SOURCE_CONTINUE: true, SOURCE_REMOVE: false,
        PRIORITY_DEFAULT_IDLE: 200,
        idle_add: (priority, fn) => {
            const id = nextTimer++;
            timers.set(id, { ms: 0, fn });
            // Hashing idles run on the next turn; owner-loss idles wait for the test.
            if (priority === 200)
                setImmediate(() => { if (timers.delete(id))
                    fn(); });
            return id;
        },
        timeout_add: (_priority, ms, fn) => {
            const id = nextTimer++;
            timers.set(id, { ms, fn });
            return id;
        }, source_remove: (id) => {
            const removed = timers.delete(id);
            if (!removed)
                missingRemovals.push(id);
            return removed;
        }, file_read_link: () => '/usr/lib/libreoffice/program/soffice.bin' },
};
// Password tests model Mutter's bounded transfer separately from St's
// charset-converting ordinary reads. A failing native read still spends
// the existing textRead fake's allowance without an unbounded St call.
function sensitiveTransfer(_type, _target, bound, stream, _cancel, done) {
    textReads++;
    readOrder.push('text/plain');
    let settled = false;
    const finish = (value) => {
        if (settled)
            return;
        settled = true;
        if (value !== null)
            stream.write(new TextEncoder().encode(value).subarray(0, bound));
        done(null, { ok: value !== null });
    };
    try {
        const returned = textRead(finish);
        if (typeof returned?.then === 'function')
            void returned.then(finish, () => finish(null));
    }
    catch {
        finish(null);
    }
}
const nativeSelection = {
    get transfer_async() { return boundedTransfer || lastMimes.includes(PASSWORD_HINT_MIME) ? boundedTransfer ?? sensitiveTransfer : undefined; },
    transfer_finish: (result) => { if (result?.error)
        throw result.error; return result?.ok ?? transferFinish(); },
    get_mimetypes: () => nativeMimeTypes,
    connect: (_signal, changed) => {
        if (hookFails)
            throw new Error('no owner signal');
        const id = nextSelectionHandler++;
        selectionHandlers.set(id, changed);
        ownerChanged = () => {
            nativeOwner = {};
            for (const handler of [...selectionHandlers.values()])
                handler(nativeSelection, 1, nativeOwner);
        };
        return id;
    }, disconnect: (id) => { selectionHandlers.delete(id); },
};
const focusHandlers = new Map();
let nextFocusHandler = 1;
globalThis.global = { display: {
        get_focus_window: () => focusWindow, get_selection: () => nativeSelection,
        connect: (signal, changed) => {
            assert.equal(signal, 'notify::focus-window');
            const id = nextFocusHandler++;
            focusHandlers.set(id, changed);
            return id;
        },
        disconnect: (id) => { focusHandlers.delete(id); },
    } };
const { CaptureRelay, createCapturePrivacyMemory, windowAppIds } = await import('../src/capture.js');
const { IpcClient } = await import('../src/ipc.js');
async function daemonError(code) {
    const ipc = new IpcClient();
    const error = ipc.relay.registerPending('reply').catch(error => error);
    let line = encodeEnvelope({ v: 'ipc/v1', id: 'reply', kind: 'res', error: { code, message: 'refused', retryable: false } });
    ipc.input = {
        read_line_async: (_priority, _cancel, done) => done(ipc.input, null),
        read_line_finish_utf8: () => { const result = line; line = null; return [result]; },
    };
    await ipc.readLoop();
    return await error;
}
async function expireClipboardRead() {
    // Let the MIME read finish and install the clipboard watchdog without real waits.
    await Promise.resolve();
    const watchdog = [...timers].find(([, timer]) => timer.ms === 1500);
    assert.ok(watchdog, 'clipboard watchdog installed');
    timers.delete(watchdog[0]);
    watchdog[1].fn();
}
function fixture(failedHook = false, diff = new PollDiff()) {
    boundedTransfer = null;
    conversions = [];
    transferFinish = () => true;
    nullData = false;
    stolen = 0;
    contentReads = [];
    contentBytes = new Uint8Array([1, 2]);
    contentRead = (_mime, done) => done({ get_data: () => contentBytes });
    textReads = 0;
    readOrder = [];
    focusWindow = null;
    ownerChanged = null;
    selectionHandlers.clear();
    nativeOwner = {};
    nativeMimeTypes = null;
    focusHandlers.clear();
    hookFails = failedHook;
    lastMimes = [];
    mimeRead = () => ['text/plain'];
    text = 'synthetic first clipboard';
    textRead = done => done(text);
    timers.clear();
    missingRemovals = [];
    checksumUpdates = [];
    onChecksumUpdate = () => { };
    const frames = [];
    let rejection = null;
    let reply;
    const clock = new FakeClock();
    const connection = new Relay({ clock });
    connection.start();
    connection.handleConnected();
    connection.handleHelloOk();
    const ipc = { nextId: createIdGen(), relay: connection, captureReady: true,
        request: async (frame) => { frames.push(frame); if (rejection)
            throw rejection; return reply; },
    };
    const relay = new CaptureRelay(ipc, diff);
    relay.start();
    return { frames, relay, connection, clock, fail: (error = new TransportError('offline')) => { rejection = error; }, recover: () => { rejection = null; },
        respond: (result) => { reply = result; },
        reconnect: () => { connection.handleDisconnect(); clock.advance(1000); connection.handleConnected(); connection.handleHelloOk(); },
        poll: () => relay.pollOnce() };
}
/** The frames that are not the word about an ignored app's copy, which carries
 * nothing from it. */
function t34Sent(frames) {
    return frames.filter(frame => frame.params?.event?.refused !== 'app');
}
/** The reports of a copy, leaving out the word that there is nothing to take,
 * which carries nothing either. */
function copies(frames) {
    return frames.filter(frame => {
        const { event, payloads } = (frame.params ?? {});
        if (!event?.nothing)
            return true;
        assert.deepEqual([event.offers, event.truncated, payloads], [[], [], {}]);
        return false;
    });
}
function flags(frames) {
    return frames.filter(f => f.method === 'capture.report').map(f => f.params.event.initial);
}
// Metadata-only reports may use an empty object; ordinary inline reports use ordered entries.
function payloadMap(payloads) {
    return Array.isArray(payloads)
        ? Object.fromEntries(payloads.map((o) => [o.mime, o.inline_b64])) : payloads;
}
test('relay marks only its first startup poll initial', async () => {
    const f = fixture();
    await f.poll();
    text = 'synthetic second clipboard';
    ownerChanged();
    await f.poll();
    assert.deepEqual(flags(f.frames), [true, false]);
    f.relay.stop();
});
test('relay with a failed owner hookup never marks initial', async () => {
    const f = fixture(true);
    await f.poll();
    assert.deepEqual(flags(f.frames), [false]);
    f.relay.stop();
});
test('an owner change before or during the first poll invalidates initial', async () => {
    for (const during of [false, true]) {
        const f = fixture();
        if (during)
            mimeRead = async () => { ownerChanged(); return ['text/plain']; };
        else
            ownerChanged();
        await f.poll();
        if (during) {
            mimeRead = () => ['text/plain'];
            await f.poll();
        }
        assert.deepEqual(flags(f.frames), [false]);
        f.relay.stop();
    }
});
test('a failed emit attempt consumes initial', async () => {
    const f = fixture();
    f.fail();
    await f.poll();
    f.recover();
    text = 'synthetic next copy after failure';
    ownerChanged();
    await f.poll();
    assert.deepEqual(flags(f.frames), [true, false]);
    f.relay.stop();
});
test('an empty first poll consumes initial', async () => {
    const f = fixture();
    text = '';
    await f.poll();
    text = 'synthetic later clipboard';
    ownerChanged();
    await f.poll();
    assert.deepEqual(flags(f.frames), [false]);
    f.relay.stop();
});
test('relay captures exact Calc targets without reading or reporting the long descriptor', async () => {
    const f = fixture();
    mimeRead = () => readCalcTargets(import.meta.url);
    await f.poll();
    assert.equal(textReads, 1);
    assert.deepEqual(contentReads, ['text/rtf', 'text/html']);
    const report = f.frames.find((frame) => frame.method === 'capture.report');
    assert.ok(report);
    const params = report.params;
    assert.equal(payloadMap(params.payloads)['text/plain'], 'c3ludGhldGljIGZpcnN0IGNsaXBib2FyZA==');
    assert.ok(params.event.offers.some((offer) => offer.mime.includes('embed-source')));
    assert.ok(params.event.offers.every((offer) => offer.mime.length <= 128 && offer.mime.includes('/')));
    f.relay.stop();
});
test('relay skips invalid configured targets before reading and bounds all report formats', async () => {
    const invalid = ['image/' + 'a'.repeat(123), 'image/\u00e9', 'image/a\n', 'TARGETS'];
    const formats = ['text/plain', ...Array.from({ length: 39 }, (_, i) => `image/x-${i}`), ...invalid];
    const f = fixture(false, new PollDiff({ formats }));
    mimeRead = () => [...invalid, ...formats, 'application/x-openoffice-embed-source-xml'];
    await f.poll();
    assert.equal(textReads, 1);
    assert.ok(contentReads.every((mime) => !invalid.includes(mime)));
    assert.ok(contentReads.length <= 30);
    const report = f.frames.find((frame) => frame.method === 'capture.report');
    assert.ok(report);
    assert.ok(report.params.event.offers.length <= 32);
    f.relay.stop();
});
test('strict relay sees an invalid configured target among 40 offers before any payload read', async () => {
    const invalid = 'image/' + 'a'.repeat(123);
    const f = fixture(false, new PollDiff({ strict: true, formats: [invalid] }));
    // Empty sensitive text avoids retaining a secret hash in this synthetic Shell.
    text = '';
    mimeRead = () => [...Array.from({ length: 39 }, (_, i) => `application/x-${i}`), invalid];
    await f.poll();
    assert.deepEqual(contentReads, []);
    const report = f.frames.find((frame) => frame.method === 'capture.report');
    assert.ok(report);
    assert.equal(report.params.event.sensitive, true);
    assert.deepEqual(report.params.event.offers, []);
    f.relay.stop();
});
test('relay reads Calc text before pictures and only fetches pictures when the real source ids request splitting', async () => {
    const targets = readCalcTargets(import.meta.url);
    for (const reversed of [false, true]) {
        for (const split of [[], ['libreoffice-calc'], ['soffice']]) {
            const diff = new PollDiff();
            diff.officePictureSplit = split;
            const f = fixture(false, diff);
            focusWindow = { get_gtk_application_id: () => 'org.libreoffice',
                get_wm_class: () => 'libreoffice-calc', get_pid: () => 123 };
            mimeRead = () => reversed ? [...targets].reverse() : targets;
            await f.poll();
            await f.poll();
            const expected = split.includes('libreoffice-calc');
            assert.deepEqual(contentReads.filter((mime) => mime.startsWith('image/')), expected ? ['image/png'] : []);
            assert.equal(readOrder[0], 'text/plain');
            const report = f.frames.find((frame) => frame.method === 'capture.report');
            assert.ok(report);
            const params = report.params;
            assert.equal(params.event.source_app, 'org.libreoffice');
            assert.deepEqual(params.event.source_apps, ['org.libreoffice', 'libreoffice-calc', 'soffice.bin']);
            assert.equal(payloadMap(params.payloads)['image/png'], expected ? 'AQI=' : undefined);
            f.relay.stop();
        }
    }
});
test('relay keeps the picture of a blank-text Office copy with splitting disabled', async () => {
    const f = fixture();
    text = ' \u0000\u200b\ufeff';
    mimeRead = () => ['image/png', 'application/x-openoffice-objectdescriptor-xml', 'text/plain'];
    await f.poll();
    assert.deepEqual(contentReads, ['image/png']);
    assert.equal(readOrder[0], 'text/plain');
    const report = f.frames.find((frame) => frame.method === 'capture.report');
    assert.ok(report);
    assert.equal(payloadMap(report.params.payloads)['image/png'], 'AQI=');
    f.relay.stop();
});
test('relay does not read a discarded Office picture when visible text exceeds its format limit', async () => {
    for (const split of [[], ['libreoffice-calc']]) {
        const diff = new PollDiff({ formatLimits: { text: 1 } });
        diff.officePictureSplit = split;
        const f = fixture(false, diff);
        focusWindow = { get_wm_class: () => 'libreoffice-calc' };
        mimeRead = () => ['image/png', 'text/plain', 'application/x-openoffice-objectdescriptor-xml'];
        await f.poll();
        assert.deepEqual(contentReads, []);
        assert.equal(textReads, 1);
        f.relay.stop();
    }
});
test('relay sees the KDE password hint after 32 raw targets including invalid names without reading content', async () => {
    const f = fixture();
    text = '';
    const mimes = ['image/' + 'a'.repeat(123), 'image/\u00e9', 'image/a\n', 'TARGETS',
        'image/png', ...Array.from({ length: 35 }, (_, i) => `application/x-${i}`), PASSWORD_HINT_MIME];
    assert.ok(mimes.indexOf(PASSWORD_HINT_MIME) > 32);
    mimeRead = () => mimes;
    await f.poll();
    await f.poll();
    assert.deepEqual(contentReads, []);
    const reports = f.frames.filter((frame) => frame.method === 'capture.report');
    assert.equal(reports.length, 1);
    const params = reports[0].params;
    assert.equal(params.event.sensitive, true);
    assert.deepEqual(params.event.offers, []);
    assert.deepEqual(payloadMap(params.payloads), {});
    f.relay.stop();
});
test('relay never reuses a previous copy picture when an unchanged Office owner starts splitting', async () => {
    for (const enableByFocus of [false, true]) {
        const diff = new PollDiff();
        const f = fixture(false, diff);
        mimeRead = () => ['image/png'];
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        ownerChanged();
        text = 'Office copy B';
        contentBytes = new Uint8Array([3, 4]);
        mimeRead = () => ['image/png', 'text/plain', 'application/x-openoffice-objectdescriptor-xml'];
        focusWindow = { get_wm_class: () => 'libreoffice-writer' };
        if (enableByFocus)
            diff.officePictureSplit = ['libreoffice-calc'];
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        if (enableByFocus)
            focusWindow = { get_wm_class: () => 'libreoffice-calc' };
        else
            diff.officePictureSplit = ['libreoffice-writer'];
        await f.poll();
        const reports = f.frames.filter((frame) => frame.method === 'capture.report');
        assert.equal(payloadMap(reports.at(-1).params.payloads)['image/png'], 'AwQ=');
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
        f.relay.stop();
    }
});
test('relay checks Office text visibility once before images and once for the decision per poll', async () => {
    const images = Array.from({ length: 8 }, (_, i) => `image/x-${i}`);
    for (const split of [[], ['libreoffice-calc']]) {
        const diff = new PollDiff({ formats: ['text/plain', ...images] });
        diff.officePictureSplit = split;
        const hasOfficeText = diff.hasOfficeText.bind(diff);
        let visibilityChecks = 0;
        diff.hasOfficeText = (offers) => { visibilityChecks++; return hasOfficeText(offers); };
        const f = fixture(false, diff);
        focusWindow = { get_wm_class: () => 'libreoffice-calc' };
        mimeRead = () => [...images, 'text/plain', 'application/x-openoffice-objectdescriptor-xml'];
        try {
            for (let poll = 0; poll < 2; poll++) {
                visibilityChecks = 0;
                await f.poll();
                assert.ok(visibilityChecks <= 2, `text visibility checked ${visibilityChecks} times in one poll`);
            }
            assert.deepEqual(contentReads, split.length ? images : []);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('relay invalidates cached pictures when strict mode skips a new copy', async () => {
    const diff = new PollDiff();
    const f = fixture(false, diff);
    mimeRead = () => ['text/plain', 'image/png'];
    try {
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        assert.equal(payloadMap(f.frames.at(-1).params.payloads)['image/png'], 'AQI=');
        diff.strict = true;
        ownerChanged();
        text = 'copy B while strict';
        contentBytes = new Uint8Array([3, 4]);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        diff.strict = false;
        await f.poll();
        const report = f.frames.filter((frame) => frame.method === 'capture.report').at(-1);
        assert.equal(payloadMap(report.params.payloads)['text/plain'], Buffer.from(text).toString('base64'));
        assert.equal(payloadMap(report.params.payloads)['image/png'], 'AwQ=');
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
    }
    finally {
        f.relay.stop();
    }
});
test('relay rereads pictures after stop and start without an owner signal', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', 'image/png'];
    try {
        await f.poll();
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        f.relay.stop();
        text = 'copy B while stopped';
        contentBytes = new Uint8Array([3, 4]);
        f.relay.start();
        await f.poll();
        const report = f.frames.filter((frame) => frame.method === 'capture.report').at(-1);
        assert.equal(payloadMap(report.params.payloads)['image/png'], 'AwQ=');
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
    }
    finally {
        f.relay.stop();
    }
});
for (const message of ['not connected', 'timeout', 'disconnected', 'socket closed']) {
    test(`transport rejection (${message}) retries the same clipboard on the next poll`, async () => {
        const f = fixture();
        try {
            f.fail(new TransportError(message));
            await f.poll();
            f.recover();
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 2);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), payloadMap(f.frames[1].params.payloads));
            assert.equal(f.connection.consecutiveFailures, 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const code of ['bad_params', 'format_limit', 'privacy']) {
    test(`daemon decision (${code}) is consumed once and does not pause capture`, async () => {
        const refusal = await daemonError(code);
        const f = fixture();
        try {
            f.fail(refusal);
            for (let copy = 0; copy < 3; copy++) {
                text = `synthetic refused ${copy}`;
                ownerChanged();
                await f.poll();
                assert.equal(f.connection.consecutiveFailures, 0);
                await f.poll();
            }
            assert.equal(f.frames.length, 3);
            assert.equal(f.connection.consecutiveFailures, 0);
            assert.equal(f.connection.capturePaused, false);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('accepted:false is a completed decision and is not retried', async () => {
    const f = fixture();
    try {
        f.respond({ accepted: false });
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('reconnect does not resurrect a deleted clip still on the clipboard', async () => {
    const f = fixture();
    try {
        await f.poll();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.deepEqual(flags(f.frames), [true]);
        ownerChanged();
        text = 'synthetic new copy after reconnect';
        await f.poll();
        assert.deepEqual(flags(f.frames), [true, false]);
    }
    finally {
        f.relay.stop();
    }
});
test('three offline failures pause until reconnect, then capture the missed clipboard once', async () => {
    const f = fixture();
    try {
        f.fail();
        for (let poll = 0; poll < 3; poll++)
            await f.poll();
        assert.equal(f.connection.capturePaused, true);
        await f.poll();
        assert.equal(f.frames.length, 3);
        f.recover();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 4);
        assert.equal(flags(f.frames).at(-1), true);
    }
    finally {
        f.relay.stop();
    }
});
test('reconnect preserves the pending self-write suppression', async () => {
    const f = fixture();
    try {
        await f.poll();
        text = 'synthetic paste after reconnect';
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        f.reconnect();
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('a text timeout skips the partial Office report and retries text plus rich formats once', async () => {
    const f = fixture();
    let late;
    try {
        mimeRead = () => ['image/png', 'text/html', 'text/rtf', 'text/plain', 'application/x-openoffice-objectdescriptor-xml'];
        textRead = done => { late = done; };
        const pending = f.poll();
        await expireClipboardRead();
        await pending;
        assert.equal(f.frames.length, 0);
        assert.deepEqual(contentReads, []);
        late('late answer must not alter the next read');
        textRead = done => done(text);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        const params = f.frames[0].params;
        assert.equal(payloadMap(params.payloads)['text/plain'], Buffer.from(text).toString('base64'));
        assert.equal(payloadMap(params.payloads)['text/html'], 'AQI=');
        assert.equal(payloadMap(params.payloads)['text/rtf'], 'AQI=');
    }
    finally {
        f.relay.stop();
    }
});
for (const failure of ['timeout', 'null', 'reject', 'throw']) {
    test(`three consecutive failed text reads (${failure}) allow the remaining formats`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain', 'text/html', 'image/png'];
            textRead = done => {
                if (failure === 'null')
                    done(null);
                else if (failure === 'reject')
                    return Promise.reject(new Error('read failed'));
                else if (failure === 'throw')
                    throw new Error('read failed');
            };
            for (let attempt = 1; attempt <= 4; attempt++) {
                const pending = f.poll();
                if (failure === 'timeout' && attempt <= 3)
                    await expireClipboardRead();
                await pending;
                assert.equal(f.frames.length, attempt < 3 ? 0 : 1);
                assert.equal(contentReads.length, attempt < 3 ? 0 : 2);
            }
            const params = f.frames[0].params;
            assert.equal(payloadMap(params.payloads)['text/plain'], undefined);
            assert.equal(payloadMap(params.payloads)['text/html'], 'AQI=');
            assert.equal(payloadMap(params.payloads)['image/png'], 'AQI=');
            assert.equal(f.connection.capturePaused, false);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('an answered empty text retains the available rich copy immediately', async () => {
    const f = fixture();
    try {
        text = '';
        mimeRead = () => ['text/plain', 'text/html'];
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(payloadMap(f.frames[0].params.payloads)['text/html'], 'AQI=');
    }
    finally {
        f.relay.stop();
    }
});
test('exhausted text reads stay unavailable until the clipboard owner changes', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', 'text/html', 'image/png'];
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 3);
        const first = f.frames[0].params;
        assert.equal(payloadMap(first.payloads)['text/plain'], undefined);
        assert.equal(payloadMap(first.payloads)['text/html'], 'AQI=');
        textRead = done => done('recovered text');
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 3);
        // A changed target list must not renew this owner's exhausted allowance.
        mimeRead = () => ['text/plain', 'text/html'];
        await f.poll();
        assert.equal(textReads, 3);
        ownerChanged();
        await f.poll();
        assert.equal(textReads, 4);
        const latest = f.frames.at(-1).params;
        assert.equal(payloadMap(latest.payloads)['text/plain'], Buffer.from('recovered text').toString('base64'));
    }
    finally {
        f.relay.stop();
    }
});
test('duplicate rich fallback stops failed text reads until the owner changes', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', 'text/html'];
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 3);
        ownerChanged();
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 6);
        await f.poll();
        await f.poll();
        assert.equal(textReads, 6);
        assert.equal(f.frames.length, 1);
        ownerChanged();
        textRead = done => done('new owner text');
        await f.poll();
        assert.equal(textReads, 7);
        assert.equal(f.frames.length, 2);
        assert.equal(payloadMap(f.frames[1].params.payloads)['text/plain'], Buffer.from('new owner text').toString('base64'));
    }
    finally {
        f.relay.stop();
    }
});
for (const rich of [false, true]) {
    test(`failed text reads ${rich ? 'stop after reporting rich formats' : 'keep retrying when there is nothing to report'}`, async () => {
        const f = fixture();
        try {
            mimeRead = () => rich ? ['text/plain', 'text/html'] : ['text/plain'];
            textRead = done => done(null);
            for (let poll = 0; poll < 5; poll++)
                await f.poll();
            assert.equal(f.frames.length, rich ? 1 : 0);
            assert.equal(textReads, rich ? 3 : 5);
            textRead = done => done('text-only recovery');
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.equal(textReads, rich ? 3 : 6);
            const params = f.frames[0].params;
            assert.equal(payloadMap(params.payloads)['text/plain'], rich ? undefined : Buffer.from('text-only recovery').toString('base64'));
            assert.equal(payloadMap(params.payloads)['text/html'], rich ? 'AQI=' : undefined);
            ownerChanged();
            textRead = done => done('new owner text');
            await f.poll();
            assert.equal(f.frames.length, 2);
            assert.equal(payloadMap(f.frames[1].params.payloads)['text/plain'], Buffer.from('new owner text').toString('base64'));
        }
        finally {
            f.relay.stop();
        }
    });
}
test('an owner change during a delayed MIME reply does not reuse exhausted text reads', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', 'text/html'];
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 3);
        let answer;
        mimeRead = () => new Promise(resolve => { answer = resolve; });
        const pending = f.poll();
        assert.ok(answer);
        ownerChanged();
        const targets = ['text/plain', 'application/x-openoffice-objectdescriptor-xml'];
        mimeRead = () => targets;
        textRead = done => done('new Office owner text');
        answer(targets);
        await pending;
        assert.equal(f.frames.length, 1);
        await f.poll();
        assert.equal(textReads, 5);
        assert.equal(f.frames.length, 2);
        assert.equal(payloadMap(f.frames[1].params.payloads)['text/plain'], Buffer.from('new Office owner text').toString('base64'));
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2);
    }
    finally {
        f.relay.stop();
    }
});
test('without an owner signal exhausted text reads keep polling for recovery', async () => {
    const f = fixture(true);
    try {
        mimeRead = () => ['text/plain', 'text/html'];
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        textRead = done => done('recovered without owner signal');
        await f.poll();
        assert.equal(textReads, 4);
        assert.equal(f.frames.length, 2);
        const params = f.frames[1].params;
        assert.equal(payloadMap(params.payloads)['text/plain'], Buffer.from('recovered without owner signal').toString('base64'));
    }
    finally {
        f.relay.stop();
    }
});
test('failed text read allowance resets for a new owner and after a successful read', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', 'text/html'];
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        textRead = done => done(text);
        await f.poll();
        assert.equal(f.frames.length, 1);
        ownerChanged();
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        await f.poll();
        assert.equal(f.frames.length, 2);
    }
    finally {
        f.relay.stop();
    }
});
for (const answer of ['', 'synthetic promise text']) {
    test(`promise text answer (${answer ? 'nonempty' : 'empty'}) is captured without retrying`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain', 'text/html'];
            textRead = () => Promise.resolve(answer);
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1);
            const params = f.frames[0].params;
            assert.equal(payloadMap(params.payloads)['text/plain'], answer ? Buffer.from(answer).toString('base64') : undefined);
            assert.equal(payloadMap(params.payloads)['text/html'], 'AQI=');
            assert.ok([...timers.values()].every(timer => timer.ms !== 1500));
        }
        finally {
            f.relay.stop();
        }
    });
}
test('a failed old-owner read does not spend the new owner retry allowance', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', 'text/html'];
        textRead = () => undefined;
        const pending = f.poll();
        await Promise.resolve();
        ownerChanged();
        await expireClipboardRead();
        await pending;
        textRead = done => done(null);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('text retry preserves the initial observation until a new owner replaces it', async () => {
    for (const replaceOwner of [false, true]) {
        const f = fixture();
        try {
            textRead = done => done(null);
            await f.poll();
            if (replaceOwner)
                ownerChanged();
            textRead = done => done(text);
            await f.poll();
            await f.poll();
            assert.deepEqual(flags(f.frames), [!replaceOwner]);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('a copy made while capture is paused is sent once after reconnect without initial', async () => {
    const f = fixture();
    try {
        await f.poll();
        text = 'undelivered before pause';
        ownerChanged();
        f.fail();
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.connection.capturePaused, true);
        text = 'new copy while paused';
        ownerChanged();
        await f.poll();
        f.recover();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.deepEqual(flags(f.frames), [true, false, false, false, false]);
        assert.equal(payloadMap(f.frames.at(-1).params.payloads)['text/plain'], Buffer.from(text).toString('base64'));
    }
    finally {
        f.relay.stop();
    }
});
test('pending reports retain their initial flag across reconnect and mid-request changes', async () => {
    for (const startup of [false, true]) {
        for (const duringRequest of [false, true]) {
            const f = fixture();
            try {
                if (!startup) {
                    await f.poll();
                    text = 'new pending copy';
                    ownerChanged();
                }
                if (duringRequest) {
                    const ipc = f.relay.ipc;
                    const request = ipc.request;
                    ipc.request = async (frame) => { const result = await request(frame); f.reconnect(); return result; };
                    await f.poll();
                    ipc.request = request;
                }
                else {
                    f.fail();
                    await f.poll();
                    f.recover();
                    f.reconnect();
                }
                await f.poll();
                await f.poll();
                assert.deepEqual(flags(f.frames), startup ? [true, true] : [true, false, false]);
            }
            finally {
                f.relay.stop();
            }
        }
    }
});
test('reconnect reuses binary offers when the clipboard owner has not changed', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['image/png'];
        await f.poll();
        f.reconnect();
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('delivery gives up once after failures in three connection generations', async () => {
    const f = fixture();
    const messages = [];
    const log = console.log;
    console.log = (...args) => { messages.push(args.join(' ')); };
    try {
        f.fail();
        // Several attempts on one connection spend only one generation.
        await f.poll();
        await f.poll();
        for (let generation = 2; generation <= 3; generation++) {
            f.reconnect();
            await f.poll();
        }
        assert.equal(f.connection.capturePaused, false);
        f.recover();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 4);
        assert.equal(messages.filter(message => message.includes('capture gave up')).length, 1);
        text = 'next copy after giving up';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 5);
    }
    finally {
        console.log = log;
        f.relay.stop();
    }
});
test('a throwing report builder is terminal and does not pause the next copy', async () => {
    const f = fixture();
    const ipc = f.relay.ipc;
    const nextId = ipc.nextId;
    let builds = 0;
    ipc.nextId = () => { builds++; throw new Error('broken report builder'); };
    try {
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(builds, 1);
        assert.equal(f.connection.capturePaused, false);
        assert.equal(f.connection.consecutiveFailures, 0);
        ipc.nextId = nextId;
        text = 'next copy after local failure';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('unclassified send errors are terminal for each fingerprint', async () => {
    const f = fixture();
    try {
        f.fail(new Error('local serialization error'));
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(f.connection.capturePaused, false);
        assert.equal(f.connection.consecutiveFailures, 0);
        f.recover();
        text = 'next copy after local send error';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 2);
    }
    finally {
        f.relay.stop();
    }
});
test('IPC connection and write failures use a dedicated TransportError', async () => {
    for (const kind of ['not connected', 'write throws', 'write returns zero', 'disconnected', 'disabled']) {
        const ipc = new IpcClient();
        let pending;
        if (kind === 'disconnected' || kind === 'disabled') {
            pending = ipc.relay.registerPending('transport');
            if (kind === 'disabled')
                ipc.disable();
            else {
                ipc.relay.state = 'Ready';
                ipc.relay.handleDisconnect();
            }
        }
        else {
            if (kind !== 'not connected') {
                const out = {
                    write_bytes_async: (_bytes, _priority, _cancel, done) => {
                        assert.ok(_bytes instanceof OwnedBytes);
                        if (kind === 'write throws')
                            throw new Error('Gio write failed');
                        queueMicrotask(() => done(out, {}));
                    },
                    write_bytes_finish: () => 0,
                };
                ipc.out = out;
            }
            pending = ipc.request({ v: 'ipc/v1', id: 'transport', kind: 'req', method: 'ping' });
        }
        const error = await pending.catch(error => error);
        assert.ok(error instanceof Error);
        assert.equal(error.name, 'TransportError', kind);
        assert.equal(ipc.relay.pendingCount, 0);
        ipc.disable();
    }
});
for (const answer of [null, '']) {
    test(`sensitive retry preserves its previous text hash after ${answer === null ? 'failed' : 'empty'} read`, async () => {
        const f = fixture();
        try {
            const secret = text;
            mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
            await f.poll();
            const hash = f.relay.sensitiveTextHash;
            assert.equal(hash, createHash('sha256').update(secret).digest('hex'));
            // The next owner fails before it has a hash, so delivery retries read it again.
            ownerChanged();
            textRead = done => done(null);
            f.fail();
            await f.poll();
            assert.equal(textReads, 2);
            assert.equal(f.relay.pendingSensitive.hashed, false);
            textRead = done => done(answer);
            f.recover();
            f.reconnect();
            await f.poll();
            assert.equal(textReads, 3);
            assert.equal(f.relay.sensitiveTextHash, hash);
            ownerChanged();
            mimeRead = () => ['text/plain'];
            textRead = done => done(secret);
            await f.poll();
            await f.poll();
            assert.equal(copies(f.frames).length, 3);
            assert.ok(copies(f.frames).every(frame => frame.params.event.sensitive));
            assert.ok(copies(f.frames).every(frame => frame.params.event.offers.length === 0));
        }
        finally {
            f.relay.stop();
        }
    });
}
test('an owner change while a sensitive marker is in flight does not suppress the next hinted copy', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        const ipc = f.relay.ipc;
        const request = ipc.request;
        let acknowledge;
        let entered;
        const inFlight = new Promise(resolve => { entered = resolve; });
        ipc.request = async (frame) => {
            const response = await request(frame);
            await new Promise(resolve => { acknowledge = resolve; entered(); });
            return response;
        };
        const pending = f.poll();
        await inFlight;
        assert.ok(acknowledge);
        ownerChanged();
        text = 'next hinted owner with the same formats';
        acknowledge();
        await pending;
        assert.equal(f.relay.sensitiveReported, null);
        ipc.request = request;
        await f.poll();
        await f.poll();
        assert.equal(textReads, 2);
        assert.equal(f.frames.length, 2);
        assert.deepEqual(flags(f.frames), [true, false]);
        assert.ok(f.frames.every(frame => frame.params.event.sensitive));
        assert.ok(f.frames.every(frame => frame.params.event.offers.length === 0));
        assert.ok(f.frames.every(frame => Object.keys(payloadMap(frame.params.payloads)).length === 0));
        assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update(text).digest('hex'));
    }
    finally {
        f.relay.stop();
    }
});
test('sensitive delivery completed during reconnect remains pending until retried', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        const ipc = f.relay.ipc;
        const request = ipc.request;
        ipc.request = async (frame) => { const result = await request(frame); f.reconnect(); return result; };
        await f.poll();
        ipc.request = request;
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.ok(f.frames.every(frame => frame.params.event.sensitive));
    }
    finally {
        f.relay.stop();
    }
});
test('an image-only read timeout is retried and captured on the next poll', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['image/png'];
        contentRead = () => undefined;
        const pending = f.poll();
        await expireClipboardRead();
        await pending;
        assert.equal(f.frames.length, 0);
        contentRead = (_mime, done) => done({ get_data: () => contentBytes });
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(payloadMap(f.frames[0].params.payloads)['image/png'], 'AQI=');
        assert.deepEqual(flags(f.frames), [true]);
        assert.equal(contentReads.length, 2);
        assert.equal(f.connection.capturePaused, false);
    }
    finally {
        f.relay.stop();
    }
});
for (const failure of ['timeout', 'null', 'reject', 'throw']) {
    test(`three failed binary reads (${failure}) fall back and cache the stub for the owner`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['image/png'];
            contentRead = (_mime, done) => {
                if (failure === 'null')
                    done(null);
                else if (failure === 'reject')
                    return Promise.reject(new Error('read failed'));
                else if (failure === 'throw')
                    throw new Error('read failed');
            };
            for (let attempt = 1; attempt <= 3; attempt++) {
                const pending = f.poll();
                if (failure === 'timeout')
                    await expireClipboardRead();
                await pending;
                assert.equal(f.frames.length, attempt < 3 ? 0 : 1);
            }
            assert.deepEqual(f.frames[0].params.event.offers, [{ mime: 'image/png', bytes_hint: 0 }]);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            contentRead = (_mime, done) => done({ get_data: () => contentBytes });
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.equal(contentReads.length, 3);
            assert.deepEqual(f.relay.binaryOffers.get('image/png').offer, { mime: 'image/png', sizeHint: 0 });
            assert.equal(f.connection.capturePaused, false);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('an answered zero-byte binary read is reported immediately and cached', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['image/png'];
        contentBytes = new Uint8Array();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.event.offers, [{ mime: 'image/png', bytes_hint: 0 }]);
        assert.equal(contentReads.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('failed binary read allowance resets with the owner and start', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['image/png'];
        contentRead = (_mime, done) => done(null);
        await f.poll();
        await f.poll();
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        f.relay.stop();
        f.relay.start();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('failed old-owner binary read does not spend the new owner allowance', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['image/png'];
        contentRead = () => undefined;
        const pending = f.poll();
        await Promise.resolve();
        ownerChanged();
        await expireClipboardRead();
        await pending;
        contentRead = (_mime, done) => done(null);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('a new owner replaces a pending startup observation even with the same contents', async () => {
    const f = fixture();
    try {
        f.fail();
        await f.poll();
        ownerChanged();
        f.recover();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.deepEqual(flags(f.frames), [true, false]);
    }
    finally {
        f.relay.stop();
    }
});
test('giving up still commits when the third failed request crosses a reconnect', async () => {
    const f = fixture();
    try {
        f.fail();
        await f.poll();
        f.reconnect();
        await f.poll();
        f.reconnect();
        const ipc = f.relay.ipc;
        const request = ipc.request;
        ipc.request = async (frame) => { f.reconnect(); return request(frame); };
        await f.poll();
        ipc.request = request;
        f.recover();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 3);
        assert.equal(f.connection.capturePaused, false);
    }
    finally {
        f.relay.stop();
    }
});
test('two failing binary formats share a three-poll allowance and cache both stubs', async () => {
    const f = fixture(false, new PollDiff({ formats: ['image/png', 'text/html'] }));
    try {
        mimeRead = () => ['image/png', 'text/html'];
        contentRead = (_mime, done) => done(null);
        for (let poll = 1; poll <= 3; poll++) {
            await f.poll();
            assert.deepEqual(contentReads, Array.from({ length: poll }, () => ['image/png', 'text/html']).flat());
            assert.equal(f.frames.length, poll === 3 ? 1 : 0);
        }
        assert.deepEqual(f.frames[0].params.event.offers, [
            { mime: 'image/png', bytes_hint: 0 }, { mime: 'text/html', bytes_hint: 0 },
        ]);
        await f.poll();
        assert.equal(contentReads.length, 6);
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('a good format after a failing format is cached on the first poll and included', async () => {
    const f = fixture(false, new PollDiff({ formats: ['image/png', 'text/html'] }));
    try {
        mimeRead = () => ['image/png', 'text/html'];
        contentRead = (mime, done) => done(mime === 'image/png' ? null : { get_data: () => contentBytes });
        for (let poll = 1; poll <= 3; poll++) {
            await f.poll();
            assert.equal(contentReads.filter(mime => mime === 'text/html').length, 1);
            assert.equal(f.frames.length, poll === 3 ? 1 : 0);
        }
        assert.equal(payloadMap(f.frames[0].params.payloads)['text/html'], 'AQI=');
        assert.deepEqual(flags(f.frames), [true]);
    }
    finally {
        f.relay.stop();
    }
});
test('an exception in decide counts toward capture-paused and releases the read guard', async () => {
    const diff = new PollDiff();
    let decisions = 0;
    diff.decide = () => { decisions++; throw new Error('synthetic decision bug'); };
    const f = fixture(false, diff);
    try {
        for (let poll = 1; poll <= 3; poll++) {
            await f.poll();
            assert.equal(f.connection.consecutiveFailures, poll);
            assert.equal(diff.isReading, false);
        }
        assert.equal(f.connection.capturePaused, true);
        await f.poll();
        assert.equal(decisions, 3);
        assert.equal(textReads, 1);
        assert.equal(f.frames.length, 0);
    }
    finally {
        f.relay.stop();
    }
});
for (const sensitive of [false, true]) {
    test(`reconnect during a slow ${sensitive ? 'sensitive' : 'ordinary'} read commits delivery on the new connection`, async () => {
        const f = fixture();
        try {
            if (sensitive)
                mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
            let answer;
            textRead = done => { answer = done; };
            const pending = f.poll();
            await Promise.resolve();
            assert.ok(answer);
            f.reconnect();
            answer(text);
            await pending;
            textRead = done => done(text);
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.equal(f.connection.consecutiveFailures, 0);
            if (sensitive)
                assert.ok(f.relay.sensitiveReported);
            else
                assert.equal(f.relay.pendingReport, null);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const pendingReport of [false, true]) {
    test(`non-Ready polls only observe privacy with ${pendingReport ? 'a pending report' : 'a startup observation'}`, async () => {
        const f = fixture();
        try {
            let mimeReads = 0;
            mimeRead = () => { mimeReads++; return ['text/plain', 'image/png']; };
            const ipc = f.relay.ipc;
            const nextId = ipc.nextId;
            let builds = 0;
            ipc.nextId = () => { builds++; return nextId(); };
            if (pendingReport) {
                f.fail();
                await f.poll();
            }
            const before = [mimeReads, textReads, contentReads.length, builds, f.frames.length];
            for (const state of ['Disconnected', 'Connecting', 'Hello', 'Degraded']) {
                f.connection.state = state;
                await f.poll();
                assert.equal(mimeReads, ++before[0]);
                assert.deepEqual([textReads, contentReads.length, builds, f.frames.length], before.slice(1));
            }
            f.recover();
            f.connection.handleHelloOk();
            await f.poll();
            await f.poll();
            assert.deepEqual(flags(f.frames), pendingReport ? [true, true] : [true]);
            assert.equal(f.relay.pendingReport, null);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const state of ['Disconnected', 'Connecting', 'Hello', 'Degraded']) {
    for (const startup of [false, true]) {
        test(`privacy remembers a password copied in ${state}, startup=${startup}, after its owner exits`, async () => {
            const f = fixture();
            try {
                if (!startup) {
                    await f.poll();
                    text = 'later password';
                    ownerChanged();
                }
                const before = copies(f.frames).length;
                f.connection.state = state;
                // Privacy must also run when transport failures have paused delivery.
                for (let i = 0; i < 3; i++)
                    f.connection.recordFailure(new TransportError('offline'));
                mimeRead = () => ['text/plain', 'image/png', PASSWORD_HINT_MIME];
                const ipc = f.relay.ipc;
                const nextId = ipc.nextId;
                let builds = 0;
                ipc.nextId = () => { builds++; return nextId(); };
                await f.poll();
                assert.equal(copies(f.frames).length, before);
                assert.equal(builds, 0);
                assert.deepEqual(contentReads, []);
                assert.equal(f.connection.capturePaused, true);
                ownerChanged();
                mimeRead = () => ['text/plain', 'image/png'];
                const reads = textReads;
                await f.poll();
                assert.equal(textReads, reads);
                assert.deepEqual(contentReads, []);
                f.connection.handleHelloOk();
                await f.poll();
                await f.poll();
                const reports = copies(f.frames).slice(before);
                assert.equal(reports.length, 1);
                assert.deepEqual(flags(reports), [startup]);
                const params = reports[0].params;
                assert.equal(params.event.sensitive, true);
                assert.deepEqual(params.event.offers, []);
                assert.deepEqual(payloadMap(params.payloads), {});
                assert.deepEqual(contentReads, []);
                assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update(text).digest('hex'));
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const answer of ['offline secret', '']) {
    test(`offline sensitive reads stop after a successful ${answer ? 'nonempty' : 'empty'} answer`, async () => {
        const f = fixture();
        try {
            f.connection.state = 'Degraded';
            mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
            // A failed read must leave the same owner eligible for another attempt.
            textRead = done => done(null);
            await f.poll();
            await f.poll();
            assert.equal(textReads, 2);
            textRead = done => done(answer);
            await f.poll();
            const expectedHash = answer ? createHash('sha256').update(answer).digest('hex') : null;
            assert.equal(f.relay.sensitiveTextHash, expectedHash);
            for (let poll = 0; poll < 5; poll++)
                await f.poll();
            assert.equal(textReads, 3);
            assert.equal(f.frames.length, 0);
            f.connection.handleHelloOk();
            await f.poll();
            await f.poll();
            assert.equal(textReads, 3);
            assert.deepEqual(flags(f.frames), [true]);
            assert.equal(f.frames[0].params.event.sensitive, true);
            assert.equal(f.relay.sensitiveTextHash, expectedHash);
            ownerChanged();
            textRead = done => done('next offline secret');
            f.connection.state = 'Degraded';
            await f.poll();
            await f.poll();
            assert.equal(textReads, 4);
            assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update('next offline secret').digest('hex'));
        }
        finally {
            f.relay.stop();
        }
    });
}
test('a sensitive marker observed offline is delivered once when the hint remains', async () => {
    const f = fixture();
    try {
        f.connection.state = 'Degraded';
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        f.connection.handleHelloOk();
        await f.poll();
        await f.poll();
        assert.deepEqual(flags(f.frames), [true]);
        assert.equal(f.frames[0].params.event.sensitive, true);
    }
    finally {
        f.relay.stop();
    }
});
test('a pending offline privacy marker retries with its startup flag after the hint disappears', async () => {
    const f = fixture();
    try {
        f.connection.state = 'Degraded';
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        await f.poll();
        ownerChanged();
        mimeRead = () => ['text/plain'];
        f.connection.handleHelloOk();
        f.fail();
        await f.poll();
        f.recover();
        f.reconnect();
        await f.poll();
        await f.poll();
        assert.deepEqual(flags(copies(f.frames)), [true, true]);
        assert.ok(copies(f.frames).every(frame => frame.params.event.sensitive));
        assert.equal(f.relay.pendingReport, null);
    }
    finally {
        f.relay.stop();
    }
});
test('offline privacy observation remembers the source before focus moves to the popup', async () => {
    const diff = new PollDiff({ denylist: ['private-editor'] });
    const f = fixture(false, diff);
    try {
        f.connection.state = 'Degraded';
        focusWindow = { get_gtk_application_id: () => 'private-editor' };
        await f.poll();
        focusWindow = { get_title: () => 'clipmonger' };
        f.connection.handleHelloOk();
        await f.poll();
        assert.equal(textReads, 0);
        assert.equal(f.frames.length, 0);
    }
    finally {
        f.relay.stop();
    }
});
for (const startup of [false, true]) {
    for (const delivery of ['success', 'transport retry', 'mid-request reconnect']) {
        test(`sensitive marker keeps initial=${startup} through ${delivery}`, async () => {
            const f = fixture();
            try {
                if (!startup) {
                    await f.poll();
                    text = 'later sensitive copy';
                    ownerChanged();
                }
                mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
                const ipc = f.relay.ipc;
                const request = ipc.request;
                if (delivery === 'transport retry')
                    f.fail();
                if (delivery === 'mid-request reconnect')
                    ipc.request = async (frame) => { const result = await request(frame); f.reconnect(); return result; };
                await f.poll();
                ipc.request = request;
                if (delivery === 'transport retry') {
                    f.recover();
                    f.reconnect();
                }
                await f.poll();
                await f.poll();
                const markers = f.frames.filter(frame => frame.params.event.sensitive);
                assert.equal(markers.length, delivery === 'success' ? 1 : 2);
                assert.deepEqual(flags(markers), markers.map(() => startup));
                assert.ok(markers.every(frame => frame.params.event.offers.length === 0));
                assert.equal(f.relay.pendingReport, null);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
test('owner change during the startup sensitive read preserves the initial private observation', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        textRead = done => { ownerChanged(); done(text); };
        await f.poll();
        assert.deepEqual(flags(f.frames), [true], 'the startup copy is a metadata-only private observation');
        assert.deepEqual(f.frames[0].params.event.offers, []);
        assert.deepEqual(f.frames[0].params.payloads, {});
        textRead = done => done(text);
        await f.poll();
        assert.deepEqual(flags(f.frames), [true, false]);
    }
    finally {
        f.relay.stop();
    }
});
test('successful delivery clears the give-up slot after failures on two connections', async () => {
    const f = fixture();
    try {
        f.fail();
        await f.poll();
        f.reconnect();
        await f.poll();
        assert.equal(f.relay.failedReport.generations.size, 2);
        f.recover();
        await f.poll();
        assert.equal(f.relay.failedReport, null);
        assert.equal(f.relay.pendingReport, null);
        await f.poll();
        assert.equal(f.frames.length, 3);
    }
    finally {
        f.relay.stop();
    }
});
test('a different fingerprint receives a fresh three-connection give-up slot', async () => {
    const f = fixture();
    try {
        f.fail();
        await f.poll();
        f.reconnect();
        await f.poll();
        text = 'different failing fingerprint';
        ownerChanged();
        await f.poll();
        assert.equal(f.relay.failedReport.generations.size, 1);
        f.reconnect();
        await f.poll();
        assert.equal(f.relay.failedReport.generations.size, 2);
        f.reconnect();
        await f.poll();
        assert.equal(f.relay.failedReport, null);
        f.recover();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 5);
    }
    finally {
        f.relay.stop();
    }
});
test('sensitive give-up commits even when its third failed send crosses a reconnect', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        f.fail();
        await f.poll();
        f.reconnect();
        await f.poll();
        f.reconnect();
        const ipc = f.relay.ipc;
        const request = ipc.request;
        ipc.request = async (frame) => { f.reconnect(); return request(frame); };
        await f.poll();
        ipc.request = request;
        f.recover();
        assert.equal(f.relay.sensitiveReported, ['text/plain', PASSWORD_HINT_MIME].join('\n'));
        assert.equal(f.relay.pendingReport, null);
        assert.equal(f.relay.failedReport, null);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 3);
        assert.ok(f.frames.every(frame => frame.params.event.sensitive));
        assert.deepEqual(flags(f.frames), [true, true, true]);
    }
    finally {
        f.relay.stop();
    }
});
test('normal commit clears the pending report after success or a terminal refusal', async () => {
    for (const refused of [false, true]) {
        const f = fixture();
        try {
            f.fail();
            await f.poll();
            assert.ok(f.relay.pendingReport);
            if (refused)
                f.fail(new Error('terminal refusal'));
            else
                f.recover();
            await f.poll();
            assert.equal(f.relay.pendingReport, null);
            await f.poll();
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    }
});
for (const hookup of ['connected', 'missing', 'throws']) {
    test(`start logs the owner-changed hookup once when ${hookup}`, () => {
        const display = globalThis.global.display;
        const selection = display.get_selection;
        const log = console.log;
        const messages = [];
        let relay;
        try {
            console.log = message => { messages.push(String(message)); };
            if (hookup === 'missing')
                display.get_selection = undefined;
            const f = fixture(hookup === 'throws');
            relay = f.relay;
            relay.start();
            const expected = hookup === 'connected' ? 'clipmonger: owner-changed signal connected'
                : 'clipmonger: owner-changed signal unavailable, polling every format' + (hookup === 'throws' ? ': no owner signal' : '');
            assert.deepEqual(messages, [expected]);
        }
        finally {
            relay?.stop();
            display.get_selection = selection;
            console.log = log;
        }
    });
}
for (const state of ['Disconnected', 'Connecting', 'Hello', 'Degraded']) {
    for (const phase of ['mimes', 'text', 'binary', 'sensitive']) {
        for (const pendingReport of [false, true]) {
            test(`drop to ${state} during ${phase} reads preserves ${pendingReport ? 'pending delivery' : 'startup'}`, async () => {
                const diff = new PollDiff();
                const f = fixture(false, diff);
                try {
                    mimeRead = () => phase === 'sensitive' ? ['text/plain', PASSWORD_HINT_MIME]
                        : phase === 'binary' ? ['text/plain', 'image/png'] : ['text/plain'];
                    if (pendingReport) {
                        // Only a failed sensitive read is repeated during pending delivery.
                        if (phase === 'sensitive')
                            textRead = done => done(null);
                        f.fail();
                        await f.poll();
                        f.recover();
                        // Exercise a fresh binary read while delivery is still pending.
                        if (phase === 'binary')
                            f.relay.binaryOffers.clear();
                        if (phase === 'text')
                            f.relay.textOffer = null;
                    }
                    const pendingBefore = f.relay.pendingReport;
                    const failedBefore = f.relay.failedReport;
                    const initialBefore = f.relay.initialCapture;
                    const failuresBefore = f.connection.consecutiveFailures;
                    const frameCount = f.frames.length;
                    const ipc = f.relay.ipc;
                    const nextId = ipc.nextId;
                    let builds = 0;
                    ipc.nextId = () => { builds++; return nextId(); };
                    const decide = diff.decide.bind(diff);
                    let decisions = 0;
                    diff.decide = input => { decisions++; return decide(input); };
                    mimeRead = () => {
                        if (phase === 'mimes')
                            f.connection.state = state;
                        return phase === 'sensitive' ? ['text/plain', PASSWORD_HINT_MIME]
                            : phase === 'binary' ? ['text/plain', 'image/png'] : ['text/plain'];
                    };
                    textRead = done => {
                        if (phase === 'text' || phase === 'sensitive')
                            f.connection.state = state;
                        done(text);
                    };
                    contentRead = (_mime, done) => { f.connection.state = state; done({ get_data: () => contentBytes }); };
                    await f.poll();
                    assert.equal(decisions, 0);
                    assert.equal(builds, 0);
                    assert.equal(f.frames.length, frameCount);
                    assert.equal(f.relay.pendingReport, pendingBefore);
                    assert.equal(f.relay.failedReport, failedBefore);
                    assert.equal(f.relay.initialCapture, initialBefore);
                    assert.equal(f.connection.consecutiveFailures, failuresBefore);
                    assert.equal(diff.isReading, false);
                    mimeRead = () => phase === 'sensitive' ? ['text/plain', PASSWORD_HINT_MIME]
                        : phase === 'binary' ? ['text/plain', 'image/png'] : ['text/plain'];
                    textRead = done => done(text);
                    contentRead = (_mime, done) => done({ get_data: () => contentBytes });
                    f.connection.handleHelloOk();
                    await f.poll();
                    await f.poll();
                    assert.deepEqual(flags(f.frames), pendingReport ? [true, true] : [true]);
                    assert.equal(f.relay.pendingReport, null);
                }
                finally {
                    f.relay.stop();
                }
            });
        }
    }
}
for (const failure of ['local', 'transport', 'mixed']) {
    test(`${failure} capture pause ${failure === 'local' ? 'recovers after 30 seconds' : 'waits for hello'}`, async () => {
        const diff = new PollDiff();
        const decide = diff.decide.bind(diff);
        const f = fixture(false, diff);
        const log = console.log;
        const messages = [];
        try {
            console.log = message => { messages.push(String(message)); };
            if (failure === 'transport')
                f.fail();
            else
                diff.decide = () => { throw new Error('temporary policy exception'); };
            const timerCount = [timers.size, f.clock.pendingTimers];
            for (let poll = 0; poll < 3; poll++) {
                if (failure === 'mixed' && poll === 1) {
                    diff.decide = decide;
                    f.fail();
                }
                else if (failure === 'mixed' && poll === 2) {
                    f.recover();
                    diff.decide = () => { throw new Error('temporary policy exception'); };
                }
                await f.poll();
            }
            assert.equal(f.connection.capturePaused, true);
            assert.deepEqual([timers.size, f.clock.pendingTimers], timerCount, 'no pause timer added');
            const reads = textReads;
            diff.decide = decide;
            f.recover();
            f.clock.advance(29999);
            await f.poll();
            assert.equal(textReads, reads);
            assert.equal(f.connection.capturePaused, true);
            f.clock.advance(1);
            await f.poll();
            if (failure === 'local') {
                assert.equal(f.connection.capturePaused, false);
                assert.equal(textReads, reads);
                assert.equal(f.frames.length, 1);
                assert.equal(f.connection.consecutiveFailures, 0);
                // A later failure streak gets a fresh deadline.
                text = 'another clipboard';
                ownerChanged();
                diff.decide = () => { throw new Error('another policy exception'); };
                await f.poll();
                await f.poll();
                await f.poll();
                f.connection.handlePong();
                f.clock.advance(29999);
                await f.poll();
                assert.equal(f.connection.capturePaused, true);
            }
            else {
                assert.equal(f.connection.capturePaused, true);
                assert.equal(textReads, reads);
                assert.equal(f.frames.length, failure === 'transport' ? 3 : 1);
            }
            diff.decide = decide;
            f.reconnect();
            await f.poll();
            assert.equal(f.connection.capturePaused, false);
        }
        finally {
            console.log = log;
            f.relay.stop();
        }
    });
}
test('bounded selection reads stop at a limit plus one and never upload the prefix', async () => {
    for (const [mime, limits, max, expected] of [
        ['image/png', { image: 3 }, 100, 4], ['text/html', {}, 3, 4],
        ['UTF8_STRING', { text: 3 }, 100, 4], ['text/plain;charset=utf-8', {}, 3, 4],
    ]) {
        const f = fixture(false, new PollDiff({ maxBytes: max, formatLimits: limits }));
        mimeRead = () => [mime];
        const calls = [];
        boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
            calls.push([target, bound]);
            stream.write(new Uint8Array(bound).fill(65));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            assert.deepEqual(calls, [[mime, expected]]);
            assert.deepEqual(contentReads, []);
            assert.equal(textReads, 0);
            const report = f.frames.find(frame => frame.method === 'capture.report');
            assert.ok(report);
            const params = report.params;
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.ok(params.event.offers.some((offer) => offer.bytes_hint === (Object.keys(limits).length ? 4 : null)));
            assert.ok(!f.frames.some(frame => frame.method === 'blob.put'));
        }
        finally {
            f.relay.stop();
        }
    }
});
test('bounded selection preserves complete data below and at the limit', async () => {
    for (const size of [2, 3]) {
        const f = fixture(false, new PollDiff({ maxBytes: 3 }));
        mimeRead = () => ['image/png'];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            assert.equal(bound, 4);
            stream.write(new Uint8Array(size).fill(65));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            const params = f.frames[0].params;
            assert.equal(payloadMap(params.payloads)['image/png'], Buffer.alloc(size, 65).toString('base64'));
            assert.deepEqual(params.event.truncated, []);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('bounded UTF8_STRING reads use the original offered target', async () => {
    const f = fixture();
    mimeRead = () => ['UTF8_STRING'];
    boundedTransfer = (_type, mime, _bound, stream, _cancel, done) => {
        assert.equal(mime, 'UTF8_STRING');
        stream.write(new TextEncoder().encode('hello'));
        queueMicrotask(() => done(null, {}));
    };
    try {
        await f.poll();
        assert.equal(payloadMap(f.frames[0].params.payloads)['text/plain'], 'aGVsbG8=');
    }
    finally {
        f.relay.stop();
    }
});
test('bounded transfer watchdog cancels the read and ignores its late answer', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    let cancelled;
    let answer = () => { };
    boundedTransfer = (_type, _mime, _bound, stream, cancel, done) => {
        cancelled = cancel;
        stream.write(new Uint8Array([65]));
        answer = () => done(null, {});
    };
    try {
        const poll = f.poll();
        await expireClipboardRead();
        await poll;
        assert.equal(cancelled?.cancelled, true);
        answer();
        assert.equal(f.frames.length, 0);
        assert.equal(f.connection.consecutiveFailures, 0);
    }
    finally {
        f.relay.stop();
    }
});
test('clipboard fingerprints use the installed native hash and blob requests reuse it', async () => {
    const codec = await import('../src/codec.js');
    assert.equal(typeof codec.useNativeSha256, 'function');
    const { fingerprintOffer } = await import('../src/polddiff.js');
    const seen = [];
    codec.useNativeSha256((bytes) => {
        seen.push(bytes);
        return globalThis.__captureShell.GLib.compute_checksum_for_bytes(0, bytes);
    });
    const bytes = new Uint8Array([9, 8, 7]);
    const expected = createHash('sha256').update(bytes).digest('hex');
    assert.equal(fingerprintOffer({ mime: 'image/png', bytes }), `image/png:3:${expected}`);
    const diff = new PollDiff();
    const decision = diff.decide({ offers: [{ mime: 'image/png', bytes }], nowMs: 0 });
    assert.equal(decision.kind, 'Report');
    assert.ok(seen.length >= 3, 'fingerprints and decisions hash through the native provider');
    const hashes = seen.length;
    const frames = [...codec.blobPutRequests(createIdGen(), 'clip-1', 'image/png', bytes, expected)];
    assert.equal(frames[0].params.sha256, expected);
    assert.equal(seen.length, hashes, 'blob requests reuse the supplied native hash');
    assert.ok(seen.every(value => value === bytes));
});
test('large blob socket writes span main-loop turns and preserve concurrent frame order', async () => {
    const ipc = new IpcClient();
    const buffers = [];
    const turns = [];
    let turn = 0;
    let active = false;
    const out = {
        put_string: () => { throw new Error('blocking write forbidden'); },
        write_all_async: (bytes) => { assert.ok(bytes instanceof OwnedBytes, 'plain Uint8Array is unsafe for async writes'); },
        write_bytes_async: (owned, _priority, _cancel, done) => {
            assert.ok(owned instanceof OwnedBytes, 'write path must own GLib.Bytes, never Uint8Array');
            const bytes = owned.data;
            assert.equal(active, false, 'one Gio operation per stream');
            active = true;
            setImmediate(() => {
                turn++;
                turns.push(turn);
                buffers.push(bytes);
                active = false;
                done(out, { size: bytes.length });
            });
        },
        write_bytes_finish: (result) => result.size,
    };
    ipc.out = out;
    const first = { v: 'ipc/v1', id: 'large', kind: 'req', method: 'blob.put', params: { data_b64: 'A'.repeat(350000) } };
    const second = { v: 'ipc/v1', id: 'after', kind: 'req', method: 'ping' };
    const p1 = ipc.request(first);
    ipc.notify({ v: 'ipc/v1', id: 'notice', kind: 'cancel' });
    const p2 = ipc.request(second);
    try {
        for (let i = 0; i < 30; i++)
            await new Promise(resolve => setImmediate(resolve));
        ipc.relay.resolveResponse(first.id, {});
        ipc.relay.resolveResponse(second.id, {});
        await Promise.all([p1, p2]);
        const lines = Buffer.concat(buffers).toString('utf8').trimEnd().split('\n');
        assert.deepEqual(lines.map(line => JSON.parse(line).id), ['large', 'notice', 'after']);
        assert.equal(lines[0], encodeEnvelope(first));
        assert.ok(turns.length > 2, 'large frame must yield between bounded writes');
        assert.ok(buffers.every(bytes => bytes.length <= 65536));
    }
    finally {
        ipc.disable();
    }
});
test('a zero-length async write closes the socket and rejects queued requests', async () => {
    const ipc = new IpcClient();
    ipc.relay.state = 'Ready';
    let writes = 0;
    let closed = 0;
    const out = {
        write_bytes_async: (_bytes, _priority, _cancel, done) => {
            assert.ok(_bytes instanceof OwnedBytes);
            writes++;
            queueMicrotask(() => done(out, {}));
        },
        write_bytes_finish: () => 0,
    };
    ipc.out = out;
    ipc.conn = { close: () => { closed++; } };
    const frame = (id) => ({ v: 'ipc/v1', kind: 'req', id, method: 'ping' });
    const results = await Promise.all([
        ipc.request(frame('first')).catch(error => error), ipc.request(frame('queued')).catch(error => error),
    ]);
    assert.ok(results.every(error => error instanceof TransportError));
    assert.equal(writes, 1);
    assert.equal(closed, 1);
    assert.equal(ipc.relay.pendingCount, 0);
    ipc.disable();
});
test('a late read failure from a closed socket leaves its replacement connected', async () => {
    const ipc = new IpcClient();
    ipc.relay.state = 'Ready';
    let answer = () => { };
    ipc.input = {
        read_line_async: (_priority, _cancel, done) => { answer = () => done(null, {}); },
        read_line_finish_utf8: () => { throw new Error('old socket closed'); },
    };
    const read = ipc.readLoop();
    ipc.closeSocket();
    const replacement = {};
    ipc.input = replacement;
    answer();
    await read;
    assert.equal(ipc.relay.state, 'Ready');
    assert.equal(ipc.input, replacement);
    ipc.disable();
});
test('format-limited text skips rich companions while retaining an independent picture', async () => {
    for (const bounded of [false, true]) {
        const diff = new PollDiff({ maxBytes: 10, formatLimits: { text: 2 } });
        const f = fixture(false, diff);
        mimeRead = () => ['image/png', 'text/html', 'application/rtf', 'text/rtf', 'text/plain;charset=utf-8'];
        text = 'too long';
        const reads = [];
        if (bounded)
            boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
                reads.push(mime);
                stream.write(mime === 'text/plain;charset=utf-8' ? new TextEncoder().encode(text).subarray(0, bound) : new Uint8Array([1, 2]));
                queueMicrotask(() => done(null, {}));
            };
        try {
            await f.poll();
            assert.deepEqual(bounded ? reads : readOrder, [bounded ? 'text/plain;charset=utf-8' : 'text/plain', 'image/png']);
            const params = f.frames[0].params;
            assert.deepEqual(payloadMap(params.payloads), { 'image/png': 'AQI=' });
            assert.deepEqual(params.event.truncated, []);
            assert.ok(params.event.offers.some((offer) => offer.mime === 'text/html' && offer.bytes_hint === null));
        }
        finally {
            f.relay.stop();
        }
    }
});
test('text over max_bytes skips every later payload and reports their unknown sizes', async () => {
    const diff = new PollDiff({ maxBytes: 2 });
    diff.officePictureSplit = ['libreoffice-calc'];
    const f = fixture(false, diff);
    focusWindow = { get_wm_class: () => 'libreoffice-calc' };
    mimeRead = () => ['image/png', 'text/html', 'text/rtf', 'text/uri-list', 'text/plain', 'application/x-openoffice-objectdescriptor-xml'];
    text = 'too long';
    try {
        await f.poll();
        assert.deepEqual(contentReads, []);
        const params = f.frames[0].params;
        assert.deepEqual(payloadMap(params.payloads), {});
        assert.deepEqual(params.event.truncated, ['text/plain']);
        for (const mime of ['image/png', 'text/html', 'text/rtf', 'text/uri-list'])
            assert.ok(params.event.offers.some((offer) => offer.mime === mime && offer.bytes_hint === null), mime);
    }
    finally {
        f.relay.stop();
    }
});
test('bounded and skipped formats still suppress the paste that wrote them', async () => {
    const diff = new PollDiff({ maxBytes: 10, formatLimits: { text: 2 } });
    const f = fixture(false, diff);
    mimeRead = () => ['text/plain;charset=utf-8', 'text/html', 'image/png'];
    text = 'too long';
    f.relay.markSelfWrite([
        { mime: 'text/plain', bytes: new TextEncoder().encode(text) },
        { mime: 'text/html', bytes: new Uint8Array([3, 4, 5]) },
        { mime: 'image/png', bytes: new Uint8Array([1, 2]) },
    ]);
    boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
        stream.write(mime === 'text/plain;charset=utf-8' ? new TextEncoder().encode(text).subarray(0, bound) : new Uint8Array([1, 2]));
        queueMicrotask(() => done(null, {}));
    };
    try {
        await f.poll();
        assert.equal(f.frames.length, 0);
    }
    finally {
        f.relay.stop();
    }
});
test('MIME watchdog ignores late promise success and rejection without removing a dead source', async () => {
    for (const fail of [false, true]) {
        const f = fixture();
        let answer = () => { };
        mimeRead = () => new Promise((resolve, reject) => {
            answer = () => fail ? reject(new Error('late MIME failure')) : resolve(['image/png']);
        });
        try {
            const poll = f.poll();
            await expireClipboardRead();
            await poll;
            const count = f.frames.length;
            answer();
            await Promise.resolve();
            await Promise.resolve();
            assert.deepEqual(missingRemovals, []);
            assert.equal(f.frames.length, count);
            assert.equal(f.connection.consecutiveFailures, 0);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('text watchdog already ignores duplicate and late callback or promise answers', async () => {
    for (const promise of [false, true]) {
        const f = fixture();
        let answer = () => { };
        textRead = done => {
            if (promise)
                return new Promise(resolve => { answer = () => resolve('late text'); });
            answer = () => { done('late text'); done('duplicate text'); };
        };
        try {
            const poll = f.poll();
            await expireClipboardRead();
            await poll;
            answer();
            await Promise.resolve();
            await Promise.resolve();
            assert.deepEqual(missingRemovals, []);
            assert.equal(f.frames.length, 0);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('a higher text format limit stops at max_bytes without reading later payloads', async () => {
    for (const size of [4, 12]) {
        const diff = new PollDiff({ maxBytes: 3, formatLimits: { text: 10 } });
        const f = fixture(false, diff);
        mimeRead = () => ['image/png', 'text/html', 'text/plain;charset=utf-8'];
        const reads = [];
        boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
            reads.push([mime, bound]);
            stream.write(mime === 'text/plain;charset=utf-8' ? new Uint8Array(Math.min(size, bound)).fill(65) : new Uint8Array([1, 2]));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            assert.deepEqual(reads[0], ['text/plain;charset=utf-8', 4]);
            const params = f.frames[0].params;
            assert.deepEqual(reads.map(([mime]) => mime), ['text/plain;charset=utf-8']);
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.deepEqual(params.event.truncated, ['text/plain']);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('empty rich formats stay metadata-only with either clipboard API', async () => {
    for (const bounded of [false, true]) {
        const f = fixture();
        mimeRead = () => ['image/png'];
        contentBytes = new Uint8Array();
        if (bounded)
            boundedTransfer = (_type, _mime, _bound, _stream, _cancel, done) => {
                queueMicrotask(() => done(null, {}));
            };
        try {
            await f.poll();
            const params = f.frames[0].params;
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.deepEqual(params.event.offers, [{ mime: 'image/png', bytes_hint: 0 }]);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('short writes preserve every byte and share cancellation with the socket read', async () => {
    const ipc = new IpcClient();
    const buffers = [];
    let writeCancel;
    let readCancel;
    const out = {
        write_bytes_async: (owned, _priority, cancel, done) => {
            assert.ok(owned instanceof OwnedBytes);
            writeCancel = cancel;
            const size = Math.min(2, owned.data.length);
            buffers.push(owned.data.slice(0, size));
            queueMicrotask(() => done(out, size));
        },
        write_bytes_finish: (size) => size,
    };
    ipc.out = out;
    ipc.input = { read_line_async: (_priority, cancel) => { readCancel = cancel; } };
    void ipc.readLoop();
    await ipc.writeLine(new TextEncoder().encode('hello\n'));
    assert.equal(Buffer.concat(buffers).toString(), 'hello\n');
    assert.equal(writeCancel, readCancel);
    ipc.disable();
    assert.equal(writeCancel.cancelled, true);
});
test('reconnect while a write is pending cancels the old socket and isolates its queue', async () => {
    const ipc = new IpcClient();
    const client = ipc;
    let finishOld = () => { };
    let oldCancel;
    const old = {
        write_bytes_async: (owned, _priority, cancel, done) => {
            assert.ok(owned instanceof OwnedBytes);
            oldCancel = cancel;
            finishOld = () => done(old, owned.data.length);
        }, write_bytes_finish: (size) => size,
    };
    client.out = old;
    const pending = client.writeLine(new TextEncoder().encode('A'.repeat(70000) + '\n')).catch((error) => error);
    const queued = client.writeLine(new TextEncoder().encode('stale\n')).catch((error) => error);
    await Promise.resolve();
    client.closeSocket();
    assert.equal(oldCancel.cancelled, true);
    const received = [];
    const replacement = {
        write_bytes_async: (owned, _priority, _cancel, done) => {
            assert.ok(owned instanceof OwnedBytes);
            received.push(owned.data);
            queueMicrotask(() => done(replacement, owned.data.length));
        }, write_bytes_finish: (size) => size,
    };
    client.out = replacement;
    client.cancellable = new globalThis.__captureShell.Gio.Cancellable();
    await client.writeLine(new TextEncoder().encode('new\n'));
    finishOld();
    assert.ok(await pending instanceof TransportError);
    assert.ok(await queued instanceof TransportError);
    assert.equal(client.out, replacement);
    assert.equal(Buffer.concat(received).toString(), 'new\n');
    ipc.disable();
});
for (const method of ['request', 'notify']) {
    test(`cancelled pending socket read and ${method} write after close disconnect only once`, async () => {
        const ipc = new IpcClient();
        const client = ipc;
        const gio = globalThis.__captureShell.Gio;
        const cancellation = new gio.IOErrorEnum({ code: gio.IOErrorEnum.CANCELLED, message: 'Operation was cancelled' });
        let finishRead = () => assert.fail('read was not started');
        let finishWrite = () => assert.fail('write was not started');
        let readCancel;
        let writeCancel;
        let readFailures = 0;
        let writeFailures = 0;
        let disconnects = 0;
        const unhandled = [];
        const onUnhandled = (error) => unhandled.push(error);
        process.on('unhandledRejection', onUnhandled);
        const input = {
            read_line_async: (_priority, cancel, done) => {
                readCancel = cancel;
                finishRead = () => done(input, null);
            },
            read_line_finish_utf8: () => { readFailures++; throw cancellation; },
        };
        const output = {
            write_bytes_async: (owned, _priority, cancel, done) => {
                assert.ok(owned instanceof OwnedBytes);
                writeCancel = cancel;
                finishWrite = () => done(output, null);
            },
            write_bytes_finish: () => { writeFailures++; throw cancellation; },
        };
        client.input = input;
        client.out = output;
        ipc.relay.state = 'Ready';
        const handleDisconnect = ipc.relay.handleDisconnect.bind(ipc.relay);
        ipc.relay.handleDisconnect = () => { disconnects++; handleDisconnect(); };
        try {
            const read = client.readLoop();
            const frame = { v: 'ipc/v1', id: 'cancel-me', kind: 'req', method: 'ping', params: {} };
            const response = method === 'request' ? ipc.request(frame).catch(error => error) : ipc.notify(frame);
            await Promise.resolve();
            assert.equal(writeCancel, readCancel);
            assert.equal(readCancel.cancelled, false);
            client.closeSocket();
            ipc.relay.handleDisconnect();
            assert.equal(readCancel.cancelled, true);
            // Gio delivers cancellation callbacks on a later main-loop turn.
            await new Promise(resolve => setImmediate(() => { finishRead(); finishWrite(); resolve(); }));
            await read;
            if (method === 'request')
                assert.ok(await response instanceof TransportError);
            await new Promise(resolve => setImmediate(resolve));
            assert.equal(readFailures, 1);
            assert.equal(writeFailures, 1);
            assert.equal(disconnects, 1);
            assert.equal(ipc.relay.pendingCount, 0);
            assert.deepEqual(unhandled, []);
        }
        finally {
            ipc.disable();
            process.off('unhandledRejection', onUnhandled);
        }
    });
}
test('connect installs a fresh Cancellable and shares it with the new socket read and write', async () => {
    const gio = globalThis.__captureShell.Gio;
    const names = ['File', 'SocketClient', 'UnixSocketAddress', 'DataOutputStream', 'DataInputStream'];
    const saved = new Map(names.map(name => [name, gio[name]]));
    const reads = [];
    const writes = [];
    let closed = 0;
    const connections = [];
    Object.assign(gio, {
        File: { new_for_path: (path) => ({ load_contents: () => [true,
                    new TextEncoder().encode(path.endsWith('/token') ? 'test-token' : '{"socket":"/test/socket"}')] }) },
        UnixSocketAddress: { new: (path) => { assert.equal(path, '/test/socket'); return path; } },
        SocketClient: class {
            connect_async(_address, _cancel, done) { queueMicrotask(() => done(this, null)); }
            connect_finish() {
                const output = {
                    write_bytes_async: (owned, _priority, cancel, done) => {
                        assert.ok(owned instanceof OwnedBytes);
                        writes.push(cancel);
                        queueMicrotask(() => done(output, owned.data.length));
                    }, write_bytes_finish: (size) => size,
                };
                const input = {
                    read_line_async: (_priority, cancel, done) => {
                        reads.push({ cancel, finish: () => done(input, null) });
                    }, read_line_finish_utf8: () => {
                        throw new gio.IOErrorEnum({ code: gio.IOErrorEnum.CANCELLED, message: 'Operation was cancelled' });
                    },
                };
                const connection = { get_output_stream: () => output, get_input_stream: () => input, close: () => { closed++; } };
                connections.push(connection);
                return connection;
            }
        },
        DataOutputStream: { new: (stream) => stream },
        DataInputStream: { new: (stream) => stream },
    });
    const ipc = new IpcClient('/test/profile');
    const client = ipc;
    let connected = 0;
    ipc.relay.handleConnected = () => { connected++; };
    try {
        const initial = client.cancellable;
        await client.connect();
        const first = client.cancellable;
        assert.notEqual(first, initial);
        assert.equal(first.cancelled, false);
        assert.equal(reads[0].cancel, first);
        await client.writeLine(new TextEncoder().encode('first\n'));
        client.closeSocket();
        assert.equal(first.cancelled, true);
        await client.connect();
        const second = client.cancellable;
        assert.notEqual(second, first);
        assert.equal(second.cancelled, false);
        assert.equal(reads[1].cancel, second);
        await client.writeLine(new TextEncoder().encode('second\n'));
        assert.deepEqual(writes, [first, second]);
        reads[0].finish();
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(client.conn, connections[1]);
        assert.equal(second.cancelled, false);
        assert.equal(connected, 2);
        assert.equal(closed, 1);
        ipc.disable();
        assert.equal(second.cancelled, true);
        reads[1].finish();
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(closed, 2);
    }
    finally {
        ipc.disable();
        for (const [name, value] of saved) {
            if (value === undefined)
                delete gio[name];
            else
                gio[name] = value;
        }
    }
});
test('oversize owner changes report separately with unknown bounded sizes', async () => {
    for (const noSignal of [false, true]) {
        const f = fixture(noSignal, new PollDiff({ maxBytes: 3 }));
        mimeRead = () => ['image/png'];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            stream.write(new Uint8Array(bound));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            await f.poll();
            if (!noSignal)
                ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, noSignal ? 1 : 2);
            assert.deepEqual(f.frames[0].params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('all format-limited images report once per owner, including after the initial observation', async () => {
    const f = fixture(false, new PollDiff({ maxBytes: 100, formatLimits: { image: 3 } }));
    mimeRead = () => ['image/png'];
    let bytes = new Uint8Array(8).fill(65);
    let reads = 0;
    boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
        assert.equal(bound, 4);
        reads++;
        stream.write(bytes.subarray(0, bound));
        queueMicrotask(() => done(null, {}));
    };
    try {
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1);
        bytes = new Uint8Array(12).fill(66);
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.equal(reads, 2);
        assert.deepEqual(flags(f.frames), [true, false]);
        for (const frame of f.frames) {
            assert.equal(frame.method, 'capture.report');
            const params = frame.params;
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.deepEqual(params.event.truncated, []);
            assert.deepEqual(params.event.offers, [{ mime: 'image/png', bytes_hint: 4 }]);
        }
    }
    finally {
        f.relay.stop();
    }
});
test('bounded empty null data is a successful cached empty text offer', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain;charset=utf-8'];
    nullData = true;
    let reads = 0;
    boundedTransfer = (_type, _mime, _bound, _stream, _cancel, done) => {
        reads++;
        queueMicrotask(() => done(null, {}));
    };
    try {
        await f.poll();
        await f.poll();
        assert.equal(reads, 1);
        assert.equal(f.relay.textReadFailures, 0);
        assert.equal(f.frames.length, 0);
    }
    finally {
        f.relay.stop();
    }
});
test('bounded text prefers UTF-8 targets independent of offer order', async () => {
    for (const [mimes, expected] of [
        [['text/plain', 'UTF8_STRING', 'text/plain;charset=utf-8'], 'text/plain;charset=utf-8'],
        [['text/plain;charset=iso-8859-1', 'text/plain', 'UTF8_STRING'], 'UTF8_STRING'],
        [['text/plain; charset = UTF-8'], 'text/plain; charset = UTF-8'],
        [['TEXT/PLAIN;CHARSET=UTF-8'], 'TEXT/PLAIN;CHARSET=UTF-8'],
        [[' text/plain ; CHARSET = utf-8 '], ' text/plain ; CHARSET = utf-8 '],
    ]) {
        const f = fixture();
        mimeRead = () => mimes;
        const reads = [];
        boundedTransfer = (_type, target, _bound, stream, _cancel, done) => {
            reads.push(target);
            stream.write(target.includes('iso-8859-1') ? new Uint8Array([0x63, 0x61, 0x66, 0xe9]) : new TextEncoder().encode('café'));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            assert.deepEqual(reads, [expected]);
            assert.equal(textReads, 0);
            assert.equal(payloadMap(f.frames[0].params.payloads)['text/plain'], Buffer.from('café').toString('base64'));
        }
        finally {
            f.relay.stop();
        }
    }
});
test('declared Latin-1 uses bounded conversion while bare text is taken as UTF-8', async () => {
    for (const mimes of [
        ['text/plain;charset=iso-8859-1'],
        ['text/plain;charset=iso-8859-1', 'text/plain'],
        ['text/plain'],
    ]) {
        const f = fixture();
        mimeRead = () => mimes;
        text = 'café';
        const reads = [];
        const latin1 = new Uint8Array([0x63, 0x61, 0x66, 0xe9]);
        contentRead = (_mime, done) => done({ get_data: () => latin1 });
        boundedTransfer = (_type, target, _bound, stream, _cancel, done) => {
            reads.push(target);
            stream.write(target === 'text/plain' ? new TextEncoder().encode(text) : latin1);
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            const params = f.frames[0].params;
            const mime = mimes[0].includes('charset') ? 'text/plain;charset=utf-8' : 'text/plain';
            assert.equal(payloadMap(params.payloads)[mime], Buffer.from('café').toString('base64'));
            assert.deepEqual(params.event.offers, [{ mime, bytes_hint: 5 }]);
            assert.equal(textReads, 0);
            assert.deepEqual(reads, [mimes[0]]);
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('bounded charset conversion applies limits to the UTF-8 byte length', async () => {
    for (const formatLimit of [false, true]) {
        const f = fixture(false, new PollDiff(formatLimit
            ? { maxBytes: 100, formatLimits: { text: 4 } } : { maxBytes: 4 }));
        mimeRead = () => ['text/plain;charset=iso-8859-1'];
        text = 'café';
        const reads = [];
        boundedTransfer = (_type, target, _bound, stream, _cancel, done) => {
            reads.push(target);
            stream.write(new Uint8Array([0x63, 0x61, 0x66, 0xe9]));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            const params = f.frames[0].params;
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.equal(textReads, 0);
            assert.deepEqual(reads, ['text/plain;charset=iso-8859-1']);
            assert.deepEqual(params.event.truncated, formatLimit ? [] : ['text/plain;charset=utf-8']);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('MIME timeout with a bare Mutter text target reads it through the bounded transfer', async () => {
    const f = fixture();
    mimeRead = () => new Promise(() => { });
    nativeMimeTypes = ['text/plain'];
    const reads = [];
    boundedTransfer = (_type, target, _bound, stream, _cancel, done) => {
        reads.push(target);
        stream.write(new TextEncoder().encode(text));
        done(null, { ok: true });
    };
    try {
        const poll = f.poll();
        await expireClipboardRead();
        await poll;
        assert.deepEqual(reads, ['text/plain']);
        assert.equal(textReads, 0);
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('synchronous bounded transfer failure falls back to St for the session once', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain;charset=utf-8'];
    let attempts = 0;
    const log = console.log;
    const messages = [];
    console.log = message => messages.push(String(message));
    boundedTransfer = () => { attempts++; throw new Error('unsupported binding'); };
    try {
        await f.poll();
        ownerChanged();
        text = 'second';
        await f.poll();
        assert.equal(attempts, 1);
        assert.equal(textReads, 2);
        assert.equal(f.frames.length, 2);
        assert.equal(messages.filter(message => message.includes('bounded clipboard transfer unavailable')).length, 1);
    }
    finally {
        console.log = log;
        f.relay.stop();
    }
});
for (const mode of ['throws', 'false']) {
    test(`transfer_finish ${mode} retries without reporting partial bytes`, async () => {
        const f = fixture();
        mimeRead = () => ['image/png'];
        transferFinish = () => { if (mode === 'throws')
            throw new Error('transfer failed'); return false; };
        boundedTransfer = (_type, _mime, _bound, stream, _cancel, done) => {
            stream.write(new Uint8Array([65]));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 0);
            await f.poll();
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            assert.equal(f.connection.consecutiveFailures, 0);
            assert.equal(stolen, 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const mime of ['text/plain;charset=utf-8', 'image/png']) {
    test(`owner change during bounded ${mime} read discards old bytes`, async () => {
        const f = fixture();
        mimeRead = () => [mime];
        let answer = () => { };
        boundedTransfer = (_type, _mime, _bound, stream, _cancel, done) => {
            stream.write(new Uint8Array([65]));
            answer = () => done(null, {});
        };
        try {
            const poll = f.poll();
            await Promise.resolve();
            ownerChanged();
            answer();
            await poll;
            assert.equal(f.frames.length, 0);
            boundedTransfer = (_type, _mime, _bound, stream, _cancel, done) => {
                stream.write(new Uint8Array([66]));
                queueMicrotask(() => done(null, {}));
            };
            await f.poll();
            assert.equal(payloadMap(f.frames[0].params.payloads)[mime.startsWith('text/plain') ? 'text/plain' : mime], 'Qg==');
        }
        finally {
            f.relay.stop();
        }
    });
}
test('text is read once per owner, and each poll without an owner signal', async () => {
    for (const noSignal of [false, true]) {
        const f = fixture(noSignal);
        try {
            await f.poll();
            await f.poll();
            assert.equal(textReads, noSignal ? 2 : 1);
            if (!noSignal)
                ownerChanged();
            text = 'new owner';
            await f.poll();
            assert.equal(textReads, noSignal ? 3 : 2);
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    }
});
test('bounded data above max_bytes is sized without copying when its format limit is higher', async () => {
    const f = fixture(false, new PollDiff({ maxBytes: 3, formatLimits: { image: 10 } }));
    mimeRead = () => ['image/png'];
    boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
        assert.equal(bound, 4);
        stream.write(new Uint8Array(bound));
        queueMicrotask(() => done(null, {}));
    };
    try {
        await f.poll();
        assert.equal(stolen, 0);
        assert.deepEqual(f.frames[0].params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
    }
    finally {
        f.relay.stop();
    }
});
test('unknown-size image reports once through limit changes, again for a new owner, then uploads once', async () => {
    const diff = new PollDiff({ maxBytes: 10 });
    const f = fixture(false, diff);
    mimeRead = () => ['image/png'];
    const bytes = new Uint8Array(50).fill(42);
    const bounds = [];
    boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
        bounds.push(bound);
        stream.write(bytes.subarray(0, bound));
        queueMicrotask(() => done(null, {}));
    };
    try {
        for (const limit of [10, 20, 10]) {
            diff.maxBytes = limit;
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1, `same owner still oversize at limit ${limit}`);
        }
        assert.deepEqual(bounds, [11, 21, 11]);
        assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
        assert.deepEqual(f.frames[0].params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.deepEqual(payloadMap(f.frames[1].params.payloads), {});
        assert.deepEqual(f.frames[1].params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
        diff.maxBytes = 100;
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 3);
        assert.deepEqual(bounds, [11, 21, 11, 11, 101]);
        const report = f.frames[2].params;
        assert.deepEqual(payloadMap(report.payloads), { 'image/png': Buffer.from(bytes).toString('base64') });
        assert.deepEqual(report.event.offers, [{ mime: 'image/png', bytes_hint: bytes.length }]);
    }
    finally {
        f.relay.stop();
    }
});
for (const setting of ['maxBytes', 'formatLimits']) {
    test(`binary cache re-reads the same owner when ${setting} changes`, async () => {
        const diff = new PollDiff({ maxBytes: 10, formatLimits: setting === 'maxBytes' ? {} : { image: 10 } });
        const f = fixture(false, diff);
        mimeRead = () => ['image/png'];
        const bytes = new Uint8Array(50).fill(42);
        const bounds = [];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            bounds.push(bound);
            stream.write(bytes.subarray(0, bound));
            queueMicrotask(() => done(null, {}));
        };
        try {
            await f.poll();
            await f.poll();
            assert.equal(bounds.length, 1);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            if (setting === 'maxBytes')
                diff.maxBytes = 100;
            else {
                diff.maxBytes = 100;
                await f.poll();
                diff.formatLimits = { image: 100 };
            }
            await f.poll();
            await f.poll();
            assert.deepEqual(bounds, setting === 'maxBytes' ? [11, 101] : [11, 11, 101]);
            const report = f.frames.at(-1).params;
            assert.equal(payloadMap(report.payloads)['image/png'], Buffer.from(bytes).toString('base64'));
            assert.deepEqual(report.event.offers, [{ mime: 'image/png', bytes_hint: bytes.length }]);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('socket output reuses the single envelope encoding', async () => {
    const ipc = new IpcClient();
    const Encoder = globalThis.TextEncoder;
    let encodes = 0;
    const out = {
        write_bytes_async: (owned, _priority, _cancel, done) => {
            assert.ok(owned instanceof OwnedBytes);
            queueMicrotask(() => done(out, owned.data.length));
        }, write_bytes_finish: (size) => size,
    };
    ipc.out = out;
    try {
        globalThis.TextEncoder = class extends Encoder {
            encode(input) { encodes++; return super.encode(input); }
        };
        ipc.notify({ v: 'ipc/v1', id: 'encoded', kind: 'cancel' });
        await ipc.writes;
        assert.equal(encodes, 1);
    }
    finally {
        globalThis.TextEncoder = Encoder;
        ipc.disable();
    }
});
for (const noSignal of [false, true]) {
    test(`t19 refusal survives focus changes, owner signal=${!noSignal}`, async () => {
        const f = fixture(noSignal, new PollDiff({ denylist: ['private-editor'] }));
        if (noSignal)
            boundedTransfer = sensitiveTransfer;
        focusWindow = { get_wm_class_instance: () => 'private-editor' };
        try {
            await f.poll();
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            for (let i = 0; i < 8; i++)
                await f.poll();
            assert.equal(f.frames.length, 0, 'the refused clipboard stays private after focus leaves');
            if (!noSignal)
                ownerChanged();
            else
                f.relay.diff.denylist = [];
            text = 'new allowed copy';
            await f.poll();
            assert.equal(f.frames.length, 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t19 self-write clears source refusal', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'private-editor' };
    try {
        await f.poll();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        await f.poll();
        await f.poll();
        text = 'paste from history';
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        await f.poll();
        text = 'later allowed clipboard';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(Buffer.from(payloadMap(f.frames[0].params.payloads)['text/plain'], 'base64').toString(), text);
    }
    finally {
        f.relay.stop();
    }
});
test('t19 window ids include the WM_CLASS instance used by the real denylist path', async () => {
    const { windowAppIds } = await import('../src/capture.js');
    assert.deepEqual(windowAppIds({ get_gtk_application_id: () => 'gtk-id',
        get_wm_class: () => 'class', get_wm_class_instance: () => 'private-instance' }), ['gtk-id', 'class', 'private-instance']);
});
test('t19 unanswered requests time out as transport failures and release capture', async () => {
    const f = fixture();
    const ipc = new IpcClient();
    const output = { write_bytes_async: (bytes, _p, _c, done) => queueMicrotask(() => done(output, bytes.data.length)),
        write_bytes_finish: (size) => size };
    ipc.out = output;
    ipc.relay.state = 'Ready';
    ipc.captureReady = true;
    f.relay.ipc = ipc;
    try {
        const poll = f.poll();
        for (let i = 0; i < 20; i++)
            await Promise.resolve();
        assert.equal(ipc.relay.pendingCount, 1);
        const deadline = [...timers].find(([, timer]) => timer.ms === 15000);
        assert.ok(deadline, 'each request must install an inactivity timeout');
        timers.delete(deadline[0]);
        deadline[1].fn();
        await poll;
        assert.equal(ipc.relay.pendingCount, 0);
        assert.equal(f.relay.diff.isReading, false);
        assert.equal(ipc.relay.consecutiveFailures, 1);
        assert.equal(ipc.relay.resolveResponse('e1', {}), false);
    }
    finally {
        ipc.disable();
        f.relay.stop();
    }
});
test('t19 request timeout follows write progress, not the total blob upload duration', async () => {
    const ipc = new IpcClient();
    let finish = () => assert.fail('write was not started');
    const output = { write_bytes_async: (bytes, _p, _c, done) => { finish = () => done(output, bytes.data.length); },
        write_bytes_finish: (size) => size };
    ipc.out = output;
    const pending = ipc.request({ v: 'ipc/v1', id: 'large', kind: 'req', method: 'blob.put', params: { data: 'x'.repeat(300000) } });
    try {
        await Promise.resolve();
        let previous = [...timers].find(([, timer]) => timer.ms === 15000)?.[0];
        assert.ok(previous);
        for (let i = 0; i < 5; i++) {
            assert.ok(finish);
            finish();
            for (let turn = 0; turn < 8; turn++)
                await Promise.resolve();
            const current = [...timers].find(([, timer]) => timer.ms === 15000)?.[0];
            assert.ok(current);
            assert.notEqual(current, previous, 'progress renews timeout');
            previous = current;
        }
        assert.equal(ipc.relay.resolveResponse('large', {}), true);
        await pending;
        assert.equal([...timers].filter(([, timer]) => timer.ms === 15000).length, 0);
    }
    finally {
        ipc.disable();
        await pending.catch(() => { });
    }
});
test('fix2 a timed out processed copy retries with its original initial flag', async () => {
    const f = fixture();
    try {
        await f.poll();
        text = 'new copy whose reply is lost';
        ownerChanged();
        f.fail(new RequestTimeoutError());
        await f.poll();
        f.recover();
        await f.poll();
        assert.deepEqual(flags(f.frames), [true, false, false]);
        assert.equal(payloadMap(f.frames[1].params.payloads)['text/plain'], payloadMap(f.frames[2].params.payloads)['text/plain']);
        await f.poll();
        assert.equal(f.frames.length, 3);
    }
    finally {
        f.relay.stop();
    }
});
test('t19 sensitive read retries after its marker was already delivered', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    let attempts = 0;
    textRead = done => done(++attempts === 1 ? null : 'retried secret');
    try {
        await f.poll();
        await f.poll();
        assert.equal(attempts, 2);
        assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update('retried secret').digest('hex'));
        ownerChanged();
        mimeRead = () => ['text/plain'];
        textRead = done => done('retried secret');
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.equal(f.frames[0].params.event.sensitive, true);
    }
    finally {
        f.relay.stop();
    }
});
test('t19 sensitive read failures have a three-poll allowance and retain the good hash', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        const hash = f.relay.sensitiveTextHash;
        ownerChanged();
        textRead = done => done(null);
        for (let i = 0; i < 8; i++)
            await f.poll();
        assert.equal(textReads, 4);
        assert.equal(f.relay.sensitiveTextHash, hash);
    }
    finally {
        f.relay.stop();
    }
});
test('t19 oversized secrets are bounded, hashed natively and recognised on re-offer', async () => {
    const f = fixture(false, new PollDiff({ maxBytes: 4 }));
    mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
    const secret = new TextEncoder().encode('oversized secret');
    const bounds = [];
    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
        bounds.push(bound);
        stream.write(secret.subarray(0, bound));
        queueMicrotask(() => done(null, {}));
    };
    textRead = () => assert.fail('sensitive path must use the bounded native transfer');
    try {
        await f.poll();
        assert.deepEqual(bounds, [5]);
        assert.ok(f.relay.sensitiveTextHash?.endsWith(':oversize'));
        ownerChanged();
        mimeRead = () => ['text/plain;charset=utf-8'];
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
    }
    finally {
        f.relay.stop();
    }
});
test('t19 a second offline hinted copy without owner signals replaces its hash', async () => {
    const f = fixture(true);
    f.connection.state = 'Degraded';
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    try {
        text = 'first offline secret';
        await f.poll();
        text = 'second offline secret';
        await f.poll();
        assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update(text).digest('hex'));
        mimeRead = () => ['text/plain'];
        f.connection.handleHelloOk();
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.equal(f.frames[0].params.event.sensitive, true);
    }
    finally {
        f.relay.stop();
    }
});
test('t19 Ready local pause still observes secrets before their owner exits', async () => {
    const f = fixture();
    for (let i = 0; i < 3; i++)
        f.connection.recordFailure(new Error('local read failure'));
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    text = 'secret copied while locally paused';
    try {
        await f.poll();
        assert.equal(textReads, 1);
        assert.equal(copies(f.frames).length, 0);
        assert.equal(f.connection.capturePaused, true);
        ownerChanged();
        mimeRead = () => ['text/plain', 'image/png'];
        await f.poll();
        assert.equal(textReads, 1);
        assert.deepEqual(contentReads, []);
        f.clock.advance(30000);
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.equal(f.frames[0].params.event.sensitive, true);
    }
    finally {
        f.relay.stop();
    }
});
for (const noSignal of [false, true]) {
    test(`t19 paused source refusals survive resume without ordinary reads, signal=${!noSignal}`, async () => {
        const f = fixture(noSignal, new PollDiff({ denylist: ['private-editor'] }));
        if (noSignal)
            boundedTransfer = sensitiveTransfer;
        for (let i = 0; i < 3; i++)
            f.connection.recordFailure(new Error('local read failure'));
        focusWindow = { get_wm_class: () => 'private-editor' };
        try {
            await f.poll();
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            for (let i = 0; i < 4; i++)
                await f.poll();
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.equal(f.connection.capturePaused, true);
            f.clock.advance(30000);
            for (let i = 0; i < 4; i++)
                await f.poll();
            assert.equal(f.frames.length, 0);
            if (!noSignal)
                ownerChanged();
            else
                f.relay.diff.denylist = [];
            text = 'next allowed copy';
            await f.poll();
            assert.equal(f.frames.length, 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t19 capture pause logs once at warning level with its reason and once on resume', () => {
    const ipc = new IpcClient();
    const warn = console.warn;
    const log = console.log;
    const warnings = [];
    const messages = [];
    console.warn = message => warnings.push(String(message));
    console.log = message => messages.push(String(message));
    try {
        for (let i = 0; i < 4; i++)
            ipc.relay.recordFailure(new Error('private clipboard contents must not be logged'));
        assert.deepEqual(warnings, ['clipmonger: capture paused (local)']);
        ipc.relay.recordSuccess();
        ipc.relay.recordSuccess();
        assert.deepEqual(messages, ['clipmonger: capture resumed']);
        for (let i = 0; i < 4; i++)
            ipc.relay.recordFailure(new TransportError('offline'));
        assert.deepEqual(warnings, ['clipmonger: capture paused (local)', 'clipmonger: capture paused (transport)']);
    }
    finally {
        ipc.disable();
        console.warn = warn;
        console.log = log;
    }
});
for (const fallback of [false, true]) {
    test(`t19 reconnect holds capture until config is applied, unanswered=${fallback}`, async () => {
        const diff = new PollDiff();
        const f = fixture(false, diff);
        const ipc = new IpcClient();
        let answer = () => { };
        ipc.request = async (frame) => {
            if (frame.method === 'config.get')
                return await new Promise(resolve => { answer = resolve; });
            if (frame.method === 'capture.report')
                f.frames.push(frame);
            return {};
        };
        ipc.onConfig = () => { diff.denylist = ['private-editor']; };
        f.relay.ipc = ipc;
        focusWindow = { get_wm_class: () => 'private-editor' };
        try {
            ipc.relay.handleHelloOk();
            await f.poll();
            assert.equal(f.frames.length, 0, 'old config must not permit the first reconnect capture');
            assert.equal(textReads, 0);
            if (fallback) {
                const deadline = [...timers].find(([, timer]) => timer.ms === 3000);
                assert.ok(deadline, 'config wait has a diagnostic deadline');
                timers.delete(deadline[0]);
                deadline[1].fn();
                await f.poll();
                assert.equal(f.frames.length, 0);
                assert.equal(ipc.captureReady, false);
                answer({ privacy: { denylist: [] } });
                await Promise.resolve();
                await Promise.resolve();
                assert.equal(ipc.captureReady, true);
            }
            else {
                answer({ privacy: { denylist: [] } });
                await Promise.resolve();
                await Promise.resolve();
                await f.poll();
                await f.poll();
                assert.equal(f.frames.length, 0, 'new denylist applies before capture resumes');
                focusWindow = { get_wm_class: () => 'allowed-editor' };
                await f.poll();
                ownerChanged();
                text = 'new allowed copy after config';
                await f.poll();
                assert.equal(f.frames.length, 1);
            }
        }
        finally {
            ipc.disable();
            f.relay.stop();
        }
    });
}
test('t19 stale config replies cannot apply to a replacement connection', async () => {
    const ipc = new IpcClient();
    const answers = [];
    const applied = [];
    ipc.request = async (frame) => frame.method === 'config.get' ? await new Promise(resolve => answers.push(resolve)) : {};
    ipc.onConfig = result => applied.push(result);
    try {
        ipc.relay.handleHelloOk();
        ipc.closeSocket();
        ipc.relay.handleHelloOk();
        answers[0]({ privacy: { denylist: ['stale'] } });
        await Promise.resolve();
        await Promise.resolve();
        assert.deepEqual(applied, []);
        answers[1]({ privacy: { denylist: ['current'] } });
        await Promise.resolve();
        await Promise.resolve();
        assert.deepEqual(applied, [{ privacy: { denylist: ['current'] } }]);
    }
    finally {
        ipc.disable();
    }
});
for (const outcome of ['success', 'failure']) {
    test(`t19 disable discards late connect ${outcome}`, async () => {
        const gio = globalThis.__captureShell.Gio;
        const names = ['File', 'SocketClient', 'UnixSocketAddress', 'DataOutputStream', 'DataInputStream'];
        const saved = new Map(names.map(name => [name, gio[name]]));
        let answer = () => assert.fail('connect not started');
        let closed = 0;
        let disconnects = 0;
        Object.assign(gio, {
            File: { new_for_path: (path) => ({ load_contents: () => [true,
                        new TextEncoder().encode(path.endsWith('/token') ? 'test-token' : '{"socket":"/test/socket"}')] }) },
            UnixSocketAddress: { new: (path) => path },
            SocketClient: class {
                connect_async(_address, _cancel, done) { answer = () => done(this, null); }
                connect_finish() {
                    if (outcome === 'failure')
                        throw new Error('late failed connect');
                    return { close: () => { closed++; }, get_output_stream: () => ({}), get_input_stream: () => ({}) };
                }
            },
            DataOutputStream: { new: (stream) => stream },
            DataInputStream: { new: (stream) => stream },
        });
        const ipc = new IpcClient('/test/profile');
        ipc.relay.handleDisconnect = () => { disconnects++; };
        try {
            const connect = ipc.connect();
            ipc.disable();
            answer();
            await connect;
            assert.equal(ipc.conn, null, 'disabled extension must never install a late connection');
            assert.equal(closed, outcome === 'success' ? 1 : 0);
            assert.equal(disconnects, 0, 'old connect failure must not disturb another lifecycle');
            assert.equal(ipc.relay.state, 'Disconnected');
            assert.equal(ipc.relay.pendingCount, 0);
        }
        finally {
            ipc.disable();
            for (const [name, value] of saved) {
                if (value === undefined)
                    delete gio[name];
                else
                    gio[name] = value;
            }
        }
    });
}
test('t19 disable between hello response and continuation cannot re-enable the relay', async () => {
    const ipc = new IpcClient();
    let answer = () => { };
    ipc.request = () => new Promise(resolve => { answer = resolve; });
    try {
        const hello = ipc.sendHello();
        answer({});
        ipc.disable();
        await hello;
        assert.equal(ipc.relay.state, 'Disconnected');
    }
    finally {
        ipc.disable();
    }
});
test('t19 sensitive observation never falls back to unbounded St reads', async () => {
    const f = fixture();
    const display = globalThis.global.display;
    const selection = display.get_selection;
    display.get_selection = () => ({ connect: () => 1, disconnect: () => { } });
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    try {
        for (let i = 0; i < 5; i++)
            await f.poll();
        assert.equal(textReads, 0, 'unbounded get_text must never read a hinted secret');
        ownerChanged();
        mimeRead = () => ['text/plain'];
        for (let i = 0; i < 3; i++)
            await f.poll();
        assert.equal(copies(f.frames).length, 1, 'capture stays closed when the hinted identity is unavailable');
        assert.equal(f.frames[0].params.event.sensitive, true);
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8', 'text/html'];
        text = 'ordinary copy after known self-write';
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 1, 'a self-write cannot identify the unread password or release its text refusal');
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
    }
    finally {
        display.get_selection = selection;
        f.relay.stop();
    }
});
test('t19 raising max_bytes cannot expose an oversized secret on re-offer', async () => {
    const diff = new PollDiff({ maxBytes: 4 });
    const f = fixture(false, diff);
    const secret = new TextEncoder().encode('oversized secret');
    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
        stream.write(secret.subarray(0, bound));
        queueMicrotask(() => done(null, {}));
    };
    mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        ownerChanged();
        mimeRead = () => ['text/plain;charset=utf-8'];
        diff.maxBytes = 100;
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1, 'compare using the original secret prefix bound');
        assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
    }
    finally {
        f.relay.stop();
    }
});
test('t19 config change during a sensitive transfer retains the original prefix bound', async () => {
    const diff = new PollDiff({ maxBytes: 4 });
    const f = fixture(false, diff);
    const secret = new TextEncoder().encode('oversized secret');
    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
        stream.write(secret.subarray(0, bound));
        diff.maxBytes = 100;
        queueMicrotask(() => done(null, {}));
    };
    mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        ownerChanged();
        mimeRead = () => ['text/plain;charset=utf-8'];
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
    }
    finally {
        f.relay.stop();
    }
});
for (const failures of [1, 5]) {
    test(`fix1 item1 unrelated text stays refused after ${failures} failed hinted reads`, async () => {
        const f = fixture();
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        try {
            for (let i = 0; i < failures; i++)
                await f.poll();
            mimeRead = () => ['text/plain;charset=utf-8', 'text/html'];
            textRead = done => done(text);
            for (const value of ['ordinary A', 'ordinary B', 'ordinary C']) {
                text = value;
                ownerChanged();
                await f.poll();
            }
            assert.equal(copies(f.frames).length, 1, 'unidentified password memory refuses ordinary text throughout the hour');
            assert.equal(textReads, Math.min(failures, 3));
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const mime of ['image/png', 'text/uri-list']) {
    test(`fix1 item1 strict ${mime} copy has no text to identify`, async () => {
        const diff = new PollDiff({ strict: true });
        const f = fixture(false, diff);
        let transfers = 0;
        boundedTransfer = () => { transfers++; throw new Error('unoffered target'); };
        mimeRead = () => [mime];
        try {
            await f.poll();
            assert.equal(transfers, 0);
            boundedTransfer = null;
            mimeRead = () => ['text/plain'];
            text = 'ordinary after strict image';
            ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('fix1 item2 sensitive polls keep focus history current', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'private-editor' };
    try {
        await f.poll();
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        ownerChanged();
        await f.poll();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        for (let i = 0; i < 6; i++)
            await f.poll();
        mimeRead = () => ['text/plain'];
        text = 'allowed after hinted copy';
        ownerChanged();
        for (let i = 0; i < 4; i++)
            await f.poll();
        assert.equal(f.frames.length, 2);
        assert.equal(f.frames[1].params.event.sensitive, false);
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item3 allowed owner change uses copy-time focus after leaving excluded window', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'private-editor' };
    try {
        await f.poll();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        text = 'allowed copy between polls';
        ownerChanged();
        for (let i = 0; i < 6; i++)
            await f.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item3 excluded switch-in copy switch-out between polls stays private', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'allowed-editor' };
    try {
        await f.poll();
        focusWindow = { get_wm_class: () => 'private-editor' };
        text = 'excluded copy between polls';
        ownerChanged();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        for (let i = 0; i < 6; i++)
            await f.poll();
        assert.equal(t34Sent(f.frames).length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item4 unchanged ordinary text never rehashes its cached privacy identity', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    const glib = globalThis.__captureShell.GLib;
    const compute = glib.compute_checksum_for_bytes;
    let hashes = 0;
    glib.compute_checksum_for_bytes = (...args) => { hashes++; return compute(...args); };
    try {
        await f.poll();
        mimeRead = () => ['text/plain'];
        text = 'ordinary cached copy';
        ownerChanged();
        await f.poll();
        const before = hashes;
        for (let i = 0; i < 10; i++)
            await f.poll();
        assert.equal(hashes, before);
    }
    finally {
        glib.compute_checksum_for_bytes = compute;
        f.relay.stop();
    }
});
test('fix1 item4 changing the privacy identity bound invalidates the text cache', async () => {
    const f = fixture();
    text = 'ordinary cached identity';
    try {
        await f.poll();
        const reads = textReads;
        f.relay.privacyMemory.sensitiveTexts = [{ hash: 'unrelated-secret', bound: 4, expiresAt: 3600 * 1000000 }];
        await f.poll();
        assert.equal(textReads, reads + 1);
        f.relay.privacyMemory.sensitiveTexts[0].bound = 8;
        await f.poll();
        assert.equal(textReads, reads + 2);
    }
    finally {
        f.relay.stop();
    }
});
test('fix4 item1 signal-less denylist does not read or retain clipboard bytes', async () => {
    const f = fixture(true, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'private-editor' };
    boundedTransfer = sensitiveTransfer;
    mimeRead = () => ['text/plain', 'image/png'];
    try {
        for (let i = 0; i < 4; i++)
            await f.poll();
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
        assert.equal(f.frames.length, 0);
        assert.equal(f.relay.textOffer, null);
        assert.equal(f.relay.refusedSource, null);
    }
    finally {
        f.relay.stop();
    }
});
test('fix4 item1 paused signal-less denylist stays off after capture resumes', async () => {
    const f = fixture(true, new PollDiff({ denylist: ['private-editor'] }));
    boundedTransfer = sensitiveTransfer;
    for (let i = 0; i < 3; i++)
        f.connection.recordFailure(new Error('local'));
    focusWindow = { get_wm_class: () => 'private-editor' };
    try {
        await f.poll();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        text = 'allowed while paused';
        await f.poll();
        await f.poll();
        f.clock.advance(30000);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 0);
        assert.equal(textReads, 0);
        f.relay.diff.denylist = [];
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(Buffer.from(payloadMap(f.frames[0].params.payloads)['text/plain'], 'base64').toString(), text);
    }
    finally {
        f.relay.stop();
    }
});
for (const failure of ['timeout', 'disconnect', 'heartbeat']) {
    test(`fix2 written capture report preserves key and initial after real ${failure}`, async () => {
        const f = fixture();
        const ipc = new IpcClient();
        const frames = [];
        let closeCount = 0;
        const install = () => {
            ipc.conn = { close: () => { closeCount++; } };
            const output = { write_bytes_async: (bytes, _p, _c, done) => {
                    const frame = JSON.parse(new TextDecoder().decode(bytes.data));
                    frames.push(frame);
                    done(output, bytes.data.length);
                }, write_bytes_finish: (size) => size };
            ipc.out = output;
            ipc.relay.state = 'Ready';
            ipc.captureReady = true;
        };
        install();
        f.relay.ipc = ipc;
        ownerChanged();
        try {
            const poll = f.poll();
            for (let i = 0; i < 30; i++)
                await Promise.resolve();
            assert.equal(frames.length, 1);
            assert.equal(frames[0].params.event.initial, false);
            if (failure === 'timeout') {
                const timer = [...timers].find(([, t]) => t.ms === 15000);
                assert.ok(timer);
                timers.delete(timer[0]);
                timer[1].fn();
            }
            else if (failure === 'disconnect') {
                ipc.closeSocket();
                ipc.relay.handleDisconnect();
            }
            else {
                ipc.relay.misses = 2;
                ipc.relay.scheduleHeartbeat();
                const id = ipc.relay.heartbeatTimer;
                const heartbeat = timers.get(id);
                timers.delete(id);
                heartbeat.fn();
            }
            await poll;
            assert.equal(closeCount, 1);
            assert.notEqual(ipc.relay.state, 'Ready');
            assert.equal(f.relay.diff.isReading, false);
            install();
            const retry = f.poll();
            for (let i = 0; i < 30; i++)
                await Promise.resolve();
            assert.equal(frames.length, 2);
            assert.equal(frames[1].params.event.initial, false);
            assert.equal(typeof frames[0].params.report_key, 'string');
            assert.equal(frames[1].params.report_key, frames[0].params.report_key);
            ipc.relay.resolveResponse(frames[1].id, {});
            await retry;
            assert.equal(ipc.relay.pendingCount, 0);
        }
        finally {
            ipc.disable();
            f.relay.stop();
        }
    });
}
test('fix1 item6 ping preserves the relay three-miss heartbeat tolerance', async () => {
    const ipc = new IpcClient();
    const output = { write_bytes_async: (b, _p, _c, done) => done(output, b.data.length),
        write_bytes_finish: (n) => n };
    ipc.out = output;
    const pending = ipc.request({ v: 'ipc/v1', id: 'heartbeat', kind: 'req', method: 'ping' }).catch(() => { });
    try {
        for (let i = 0; i < 10; i++)
            await Promise.resolve();
        assert.equal([...timers.values()].filter(t => t.ms === 15000).length, 0);
    }
    finally {
        ipc.disable();
        await pending;
    }
});
test('fix1 item7 M5 self-write clears refusal in the same raised owner generation', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    focusWindow = { get_wm_class: () => 'private-editor' };
    try {
        ownerChanged();
        await f.poll();
        const generation = f.relay.ownerGeneration;
        assert.ok(generation > 0);
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        // Use this same owner generation so the normal owner-change release
        // cannot hide a missing self-write clear.
        f.relay.privacyMemory.copySource.focus = { ids: ['allowed-editor'], appId: null };
        text = 'history self-write';
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        assert.equal(f.relay.refusedSource, null);
        assert.equal(f.relay.ownerGeneration, generation);
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 0);
        text = 'ordinary same-owner follow-up';
        f.relay.ownerChanged = true;
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item7 M10 same-connection stale config serial cannot apply or unlock capture', async () => {
    const ipc = new IpcClient();
    const answers = [];
    const applied = [];
    ipc.request = async (frame) => frame.method === 'config.get' ? await new Promise(resolve => answers.push(resolve)) : {};
    ipc.onConfig = result => applied.push(result);
    try {
        ipc.relay.handleHelloOk();
        ipc.relay.handleEvent('config.changed');
        answers[0]({ privacy: { denylist: ['stale serial'] } });
        for (let i = 0; i < 4; i++)
            await Promise.resolve();
        assert.deepEqual(applied, []);
        assert.equal(ipc.captureReady, false);
        answers[1]({ privacy: { denylist: ['current serial'] } });
        for (let i = 0; i < 4; i++)
            await Promise.resolve();
        assert.deepEqual(applied, [{ privacy: { denylist: ['current serial'] } }]);
        assert.equal(ipc.captureReady, true);
    }
    finally {
        ipc.disable();
    }
});
test('fix1 item8 already-reported hinted copies reset capture failure streaks', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        f.connection.recordFailure(new Error('local'));
        f.connection.recordFailure(new Error('local'));
        await f.poll();
        assert.equal(f.connection.consecutiveFailures, 0);
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item8 text exceeding its format limit still sends metadata with a secret hash', async () => {
    const diff = new PollDiff({ maxBytes: 100 });
    const f = fixture(false, diff);
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    text = 'private';
    try {
        await f.poll();
        diff.formatLimits = { text: 4 };
        mimeRead = () => ['text/plain'];
        text = 'ordinary over format limit';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 2);
        const params = f.frames[1].params;
        assert.deepEqual(payloadMap(params.payloads), {});
        assert.equal(params.event.sensitive, false);
        assert.ok(params.event.offers.some((offer) => offer.mime === 'text/plain' && offer.bytes_hint > 4));
    }
    finally {
        f.relay.stop();
    }
});
for (const sensitive of [false, true]) {
    test(`fix1 item9 privacy memory survives relay replacement, sensitive=${sensitive}`, async () => {
        const diff = new PollDiff({ denylist: ['private-editor'] });
        const f = fixture(false, diff);
        const ipc = f.relay.ipc;
        f.relay.stop();
        const memory = createCapturePrivacyMemory();
        const first = new CaptureRelay(ipc, diff, 500, memory);
        first.start();
        focusWindow = { get_wm_class: () => 'private-editor' };
        text = 'private copy before lock';
        mimeRead = () => sensitive ? ['text/plain', PASSWORD_HINT_MIME] : ['text/plain'];
        ownerChanged();
        await first.pollOnce();
        first.stop();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        mimeRead = () => ['text/plain'];
        const next = new CaptureRelay(ipc, new PollDiff(), 500, memory);
        next.start();
        try {
            for (let i = 0; i < 5; i++)
                await next.pollOnce();
            assert.equal(t34Sent(f.frames).length, sensitive ? 1 : 0, 'unlock must not report the private clipboard initial');
            if (sensitive)
                assert.ok((memory.sensitiveTexts.at(-1)?.hash ?? null));
            else
                assert.equal(memory.refusedSource?.generation, memory.ownerGeneration);
            text = 'new allowed copy after unlock';
            ownerChanged();
            await next.pollOnce();
            assert.equal(t34Sent(f.frames).length, sensitive ? 2 : 1);
            assert.equal(t34Sent(f.frames).at(-1).params.event.initial, false);
        }
        finally {
            next.stop();
        }
    });
}
test('fix1 item10 owner replacement during hinted read cannot poison the secret hash', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    text = 'original secret';
    try {
        await f.poll();
        const previous = f.relay.sensitiveTextHash;
        ownerChanged();
        boundedTransfer = (_type, _target, _bound, stream, _cancel, done) => {
            ownerChanged();
            text = 'allowed replacement';
            mimeRead = () => ['text/plain'];
            stream.write(new TextEncoder().encode(text));
            queueMicrotask(() => done(null, {}));
        };
        await f.poll();
        assert.equal(f.relay.sensitiveTextHash, previous);
        assert.equal(copies(f.frames).length, 2, 'the interrupted password is reported without content');
        assert.equal(f.frames[1].params.event.sensitive, true);
        assert.deepEqual(f.frames[1].params.event.offers, []);
        assert.deepEqual(f.frames[1].params.payloads, {});
        boundedTransfer = null;
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'the interrupted hinted identity stays private');
    }
    finally {
        f.relay.stop();
    }
});
test('fix1 item6 written blob failure cannot mark an unsent capture report initial', async () => {
    const f = fixture();
    const ipc = new IpcClient();
    mimeRead = () => ['image/png'];
    contentBytes = new Uint8Array(300000);
    const frames = [];
    const output = { write_bytes_async: (bytes, _p, _c, done) => done(output, bytes.data.length),
        write_bytes_finish: (n) => n };
    ipc.out = output;
    ipc.relay.state = 'Ready';
    ipc.captureReady = true;
    f.relay.ipc = ipc;
    const request = ipc.request.bind(ipc);
    ipc.request = env => { frames.push(env); return request(env); };
    ownerChanged();
    try {
        const poll = f.poll();
        for (let i = 0; i < 60; i++)
            await Promise.resolve();
        assert.equal(frames[0]?.method, 'blob.put');
        assert.equal(f.relay.pendingReport.initial, false);
        ipc.closeSocket();
        ipc.relay.handleDisconnect();
        await poll;
        assert.equal(f.relay.pendingReport.initial, false, 'no report reached the daemon');
    }
    finally {
        ipc.disable();
        f.relay.stop();
    }
});
for (const kind of ['ordinary', 'oversize', 'metadata-only', 'sensitive', 'blob']) {
    for (const startup of [false, true]) {
        test(`fix2 ${kind} retry keeps its report key and initial=${startup}`, async () => {
            const diff = new PollDiff();
            const f = fixture(false, diff);
            try {
                if (!startup) {
                    await f.poll();
                    text = 'later logical report';
                    ownerChanged();
                }
                if (kind === 'oversize')
                    diff.maxBytes = 2;
                if (kind === 'metadata-only')
                    diff.formatLimits = { text: 2 };
                if (kind === 'sensitive')
                    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
                if (kind === 'blob') {
                    mimeRead = () => ['image/png'];
                    contentBytes = new Uint8Array(300000);
                }
                const ipc = f.relay.ipc;
                const request = ipc.request;
                ipc.request = async (frame) => {
                    await request(frame);
                    if (frame.method === 'capture.report')
                        throw new RequestTimeoutError();
                };
                const before = f.frames.length;
                await f.poll();
                ipc.request = request;
                f.reconnect();
                await f.poll();
                const attempts = f.frames.slice(before);
                const reports = attempts.filter(frame => frame.method === 'capture.report');
                assert.equal(reports.length, 2);
                const [first, retry] = reports.map(frame => frame.params);
                assert.match(first.report_key, /^[0-9a-f-]{36}:\d+$/);
                assert.equal(retry.report_key, first.report_key);
                assert.deepEqual(flags(reports), [startup, startup]);
                if (kind === 'blob') {
                    assert.notEqual(first.event.clip, retry.event.clip);
                    for (const report of [first, retry]) {
                        const chunks = attempts.filter(frame => frame.method === 'blob.put' && frame.params.clip === report.event.clip);
                        assert.ok(chunks.length > 0, 'each attempt must upload its own blobs before reporting');
                        assert.equal(chunks[0].params.seq, 0);
                        assert.equal(chunks.at(-1).params.eof, true);
                    }
                }
                diff.formatLimits = {};
                diff.maxBytes = 32 * 1024 * 1024;
                mimeRead = () => ['text/plain'];
                text = 'different logical copy';
                ownerChanged();
                await f.poll();
                assert.notEqual(f.frames.at(-1).params.report_key, first.report_key);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
test('fix2 report nonce and counter survive disable and enable relay replacement', async () => {
    const f = fixture();
    let replacement = null;
    try {
        await f.poll();
        const first = f.frames[0].params.report_key;
        assert.equal(typeof first, 'string');
        f.relay.stop();
        const ipc = f.relay.ipc;
        replacement = new CaptureRelay(ipc, new PollDiff());
        replacement.start();
        text = 'copy after enabling';
        ownerChanged();
        await replacement.pollOnce();
        const second = f.frames.at(-1).params.report_key;
        assert.match(first, /^[0-9a-f-]{36}:\d+$/);
        assert.equal(first.split(':')[0], second.split(':')[0]);
        assert.ok(Number(second.split(':')[1]) > Number(first.split(':')[1]));
    }
    finally {
        replacement?.stop();
        f.relay.stop();
    }
});
test('fix2 a lost blob upload restarts with a fresh clip and retains the logical report key', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    contentBytes = new Uint8Array(300000);
    try {
        f.fail(new RequestTimeoutError());
        await f.poll();
        const pending = { ...f.relay.pendingReport };
        assert.equal(typeof pending.reportKey, 'string');
        const lostClip = f.frames[0].params.clip;
        f.recover();
        f.reconnect();
        await f.poll();
        const report = f.frames.at(-1);
        assert.equal(report.method, 'capture.report');
        assert.equal(report.params.report_key, pending.reportKey);
        assert.notEqual(report.params.event.clip, lostClip);
        const chunks = f.frames.slice(1, -1);
        assert.ok(chunks.length > 0);
        assert.equal(chunks[0].params.seq, 0);
        assert.ok(chunks.every(frame => frame.method === 'blob.put' && frame.params.clip === report.params.event.clip));
    }
    finally {
        f.relay.stop();
    }
});
test('fix3 item2 revP5c allowed copy before switching into excluded window is reported', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    try {
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        await f.poll();
        text = 'allowed before quick switch';
        ownerChanged();
        focusWindow = { get_wm_class: () => 'private-editor' };
        await f.poll();
        assert.equal(f.frames.length, 2);
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        await f.poll();
        assert.equal(f.frames.length, 2);
    }
    finally {
        f.relay.stop();
    }
});
for (const direction of ['into-private', 'out-of-private']) {
    test(`fix4 item1 no-signal quick switch ${direction} stays off with a denylist`, async () => {
        const f = fixture(true, new PollDiff({ denylist: ['private-editor'] }));
        boundedTransfer = sensitiveTransfer;
        try {
            focusWindow = { get_wm_class: () => direction === 'into-private' ? 'allowed-editor' : 'private-editor' };
            await f.poll();
            text = 'private copy between polls';
            focusWindow = { get_wm_class: () => direction === 'into-private' ? 'private-editor' : 'allowed-editor' };
            await f.poll();
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            for (let i = 0; i < 5; i++)
                await f.poll();
            assert.equal(f.frames.length, 0);
            assert.equal(textReads, 0);
            text = 'different allowed copy';
            await f.poll();
            assert.equal(f.frames.length, 0);
            f.relay.diff.denylist = [];
            await f.poll();
            assert.equal(f.frames.length, 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('fix3 item3 extension wiring shares privacy memory across enable cycles and instances', () => {
    const source = readFileSync(new URL('../src/extension.js', import.meta.url), 'utf8')
        .replace(/^import .*;\n/gm, '').replace('export default class', 'class');
    const memories = [];
    class Stub {
        active = false;
        nextId = createIdGen();
        getSettings() { return { get_string: () => '', get_strv: () => [], connect: () => 1, disconnect: () => { } }; }
        enable() { }
        disable() { }
        start() { }
        stop() { }
        registerPopup() { }
        unregisterAll() { }
    }
    const dependencies = {
        Extension: Stub, notify: () => { }, IpcClient: Stub,
        CaptureRelay: class extends Stub {
            constructor(_ipc, _diff, _ms, memory) { super(); memories.push(memory); }
        },
        createCapturePrivacyMemory: () => ({ refusedSource: null }), PollDiff,
        Hotkeys: Stub, PasteAssist: Stub, PopupPlacer: Stub, PermanentHotkeys: Stub,
        DEFAULT_POPUP_HOTKEY: '', mergeConfig: () => { }, nativeSha256: () => '',
        pasteAssistChunkRequest: () => { }, pasteAssistDoneRequest: () => { }, permanentListRequest: () => { },
        useNativeBase64: () => { }, useNativeSha256: () => { }, useLanguage: () => { }, useSystemLanguages: () => { }, GLib: {}, parsePermanents: () => [],
    };
    const ExtensionClass = new Function(...Object.keys(dependencies), source + '\nreturn ClipmongerExtension;')(...Object.values(dependencies));
    const first = new ExtensionClass();
    first.enable();
    memories[0].refusedSource = { generation: 7 };
    first.disable();
    first.enable();
    first.disable();
    const next = new ExtensionClass();
    next.enable();
    next.disable();
    assert.equal(memories.length, 3);
    assert.ok(memories.every(memory => memory === memories[0]));
    assert.deepEqual(memories[2].refusedSource, { generation: 7 });
});
test('fix3 item5 ordinary identity reuses one content hash below the secret bound', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    const glib = globalThis.__captureShell.GLib;
    const compute = glib.compute_checksum_for_bytes;
    try {
        await f.poll();
        let hashes = 0;
        glib.compute_checksum_for_bytes = (...args) => { hashes++; return compute(...args); };
        boundedTransfer = sensitiveTransfer;
        mimeRead = () => ['text/plain;charset=utf-8'];
        text = 'ordinary';
        ownerChanged();
        await f.poll();
        assert.equal(hashes, 1);
        boundedTransfer = null;
        mimeRead = () => ['text/plain'];
        text = 'ordinary fallback';
        ownerChanged();
        hashes = 0;
        await f.poll();
        assert.equal(hashes, 1);
    }
    finally {
        glib.compute_checksum_for_bytes = compute;
        f.relay.stop();
    }
});
test('fix3 item6 throwing window title preserves owner changes and poll recovery', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    try {
        focusWindow = { get_wm_class: () => 'private-editor' };
        ownerChanged();
        await f.poll();
        const generation = f.relay.ownerGeneration;
        focusWindow = { get_title: () => { throw new Error('disposed window'); } };
        assert.doesNotThrow(() => ownerChanged());
        assert.equal(f.relay.ownerGeneration, generation + 1);
        text = 'copy during focus lookup failure';
        await assert.doesNotReject(f.poll());
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        text = 'copy after focus recovers';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.at(-1).params.event.sensitive, false);
        assert.equal(f.relay.diff.isReading, false);
    }
    finally {
        f.relay.stop();
    }
});
test('fix3 item7 secret identity expires after one monotonic hour across relay replacement', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    let replacement;
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        text = 'secret with lifetime';
        await f.poll();
        const memory = f.relay.privacyMemory;
        const ipc = f.relay.ipc;
        f.relay.stop();
        replacement = new CaptureRelay(ipc, new PollDiff(), 500, memory);
        replacement.start();
        mimeRead = () => ['text/plain'];
        ownerChanged();
        now += 3600 * 1000000 - 1;
        await replacement.pollOnce();
        assert.equal(copies(f.frames).length, 1);
        assert.ok((memory.sensitiveTexts.at(-1)?.hash ?? null));
        now++;
        await replacement.pollOnce();
        assert.equal((memory.sensitiveTexts.at(-1)?.hash ?? null), null);
        assert.equal(Math.max(0, ...memory.sensitiveTexts.map((entry) => entry.bound)), 0);
        assert.equal(copies(f.frames).length, 2);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        replacement?.stop();
        f.relay.stop();
    }
});
for (const unavailable of [false, true]) {
    test(`fix4 item1 no-signal denylist stays off across relay replacement, bounded API unavailable=${unavailable}`, async () => {
        const f = fixture(true, new PollDiff({ denylist: ['private-editor'] }));
        boundedTransfer = unavailable ? () => { throw new Error('no bounded API'); } : sensitiveTransfer;
        let next;
        try {
            focusWindow = { get_wm_class: () => 'private-editor' };
            await f.poll();
            const memory = f.relay.privacyMemory;
            const ipc = f.relay.ipc;
            f.relay.stop();
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            next = new CaptureRelay(ipc, new PollDiff({ denylist: ['private-editor'] }), 500, memory);
            next.start();
            for (let i = 0; i < 5; i++)
                await next.pollOnce();
            assert.equal(f.frames.length, 0);
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            next.diff.denylist = [];
            text = 'replacement after unlock';
            await next.pollOnce();
            assert.equal(f.frames.length, 1);
        }
        finally {
            next?.stop();
            f.relay.stop();
        }
    });
}
for (const shape of ['N1', 'N1b', 'N3', 'N5', 'N6']) {
    test(`fix4 item1 no-signal denylist captures nothing across ${shape}`, async () => {
        const diff = new PollDiff({ denylist: ['private-editor'] });
        const f = fixture(true, diff);
        let mimeReads = 0;
        boundedTransfer = sensitiveTransfer;
        mimeRead = () => { mimeReads++; return ['text/plain', 'image/png']; };
        if (shape === 'N5')
            textRead = () => { throw new Error('owner read failed'); };
        try {
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            await f.poll();
            focusWindow = { get_wm_class: () => 'private-editor' };
            await f.poll();
            text = `secret copied after focus in ${shape}`;
            if (shape === 'N1b')
                mimeRead = () => { mimeReads++; return ['text/plain', PASSWORD_HINT_MIME]; };
            if (shape !== 'N3')
                for (let i = 0; i < 5; i++)
                    await f.poll();
            focusWindow = { get_wm_class: () => 'allowed-editor' };
            if (shape === 'N6')
                mimeRead = () => { mimeReads++; return Promise.reject(new Error('mime timeout')); };
            for (let i = 0; i < 20; i++) {
                text = `later copy ${i}`;
                await f.poll();
            }
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.equal(stolen, 0);
            assert.equal(mimeReads, 0);
            assert.equal(f.frames.length, 0);
            assert.equal(f.relay.diff.isReading, false);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('fix4 item1 config denylist changes switch no-signal capture and warn once per transition', async () => {
    const diff = new PollDiff({ denylist: ['private-editor'] });
    const f = fixture(true, diff);
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    try {
        for (let i = 0; i < 10; i++)
            await f.poll();
        assert.equal(textReads, 0);
        assert.equal(f.frames.length, 0);
        assert.deepEqual(warnings, ['clipmonger: clipboard-owner notifications unavailable; capture is off while the denylist is not empty']);
        diff.denylist = [];
        await f.poll();
        text = 'ordinary no-signal copy after config';
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.equal(Buffer.from(payloadMap(f.frames[1].params.payloads)['text/plain'], 'base64').toString(), text);
        for (let i = 0; i < 5; i++)
            await f.poll();
        assert.equal(warnings.length, 2);
        assert.match(warnings[1], /capture.*(on|resum).*denylist.*empty/);
        diff.denylist = ['another-app'];
        const reads = textReads;
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        text = 'hinted copy while capture is off';
        for (let i = 0; i < 10; i++)
            await f.poll();
        assert.equal(textReads, reads);
        assert.equal(f.frames.length, 2);
        assert.equal(warnings.length, 3);
        assert.equal(warnings[2], warnings[0]);
        diff.denylist = [];
        mimeRead = () => ['text/plain'];
        text = 'copy after second resume';
        await f.poll();
        assert.equal(f.frames.length, 3);
        assert.equal(warnings.length, 4);
        assert.equal(warnings[3], warnings[1]);
    }
    finally {
        console.warn = warn;
        f.relay.stop();
    }
});
test('no-signal denylist of blank entries keeps capture on', async () => {
    const diff = new PollDiff({ denylist: ['', '  ', '.desktop', ' .DeSkToP '] });
    const f = fixture(true, diff);
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    try {
        text = 'copy with a blank denylist';
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.deepEqual(warnings, []);
    }
    finally {
        console.warn = warn;
        f.relay.stop();
    }
});
test('a poll finishing after stop neither reports nor warns about owner notifications', async () => {
    const diff = new PollDiff({ denylist: ['private-editor'] });
    const f = fixture(false, diff);
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    let release = null;
    mimeRead = () => new Promise(resolve => { release = () => resolve(['text/plain']); });
    try {
        text = 'copy racing disable';
        const pending = f.poll();
        f.relay.stop();
        release();
        await pending;
        assert.equal(f.frames.length, 0);
        assert.deepEqual(warnings, []);
    }
    finally {
        console.warn = warn;
        f.relay.stop();
    }
});
test('fix4 item1 no-signal config filled during MIME lookup stops before reading content', async () => {
    const diff = new PollDiff();
    const f = fixture(true, diff);
    mimeRead = async () => { diff.denylist = ['private-editor']; return ['text/plain', PASSWORD_HINT_MIME]; };
    try {
        await f.poll();
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
        assert.equal(f.frames.length, 0);
    }
    finally {
        f.relay.stop();
    }
});
for (const source of ['privacy.denylist', 'gsettings', 'monitor.ignores']) {
    test(`fix4 item1 extension effective denylist includes ${source} before no-signal capture`, async () => {
        const f = fixture(true);
        f.relay.stop();
        const ipc = f.relay.ipc;
        ipc.start = () => { };
        ipc.disable = () => { };
        let prefDenylist = source === 'gsettings' ? ['settings-private'] : [];
        let changed = null;
        let disconnected = false;
        const relays = [];
        class Stub {
            active = false;
            getSettings() {
                return { get_string: () => '', get_strv: () => prefDenylist,
                    connect: (signal, callback) => { assert.equal(signal, 'changed::denylist'); changed = callback; return 42; },
                    disconnect: (id) => { assert.equal(id, 42); disconnected = true; } };
            }
            enable() { }
            disable() { }
            registerPopup() { }
            unregisterAll() { }
        }
        const dependencies = {
            Extension: Stub, notify: () => { }, IpcClient: class {
                constructor() { return ipc; }
            },
            CaptureRelay: class extends CaptureRelay {
                constructor(...args) { super(...args); relays.push(this); }
            }, createCapturePrivacyMemory: () => undefined, PollDiff,
            Hotkeys: Stub, PasteAssist: Stub, PopupPlacer: Stub, PermanentHotkeys: Stub,
            DEFAULT_POPUP_HOTKEY: '', mergeConfig, nativeSha256: () => '', GLib: {},
            pasteAssistChunkRequest: () => { }, pasteAssistDoneRequest: () => { }, permanentListRequest: () => { },
            useNativeBase64: () => { }, useNativeSha256: () => { }, useLanguage: () => { }, useSystemLanguages: () => { }, parsePermanents: () => [],
        };
        const compiled = readFileSync(new URL('../src/extension.js', import.meta.url), 'utf8')
            .replace(/^import .*;\n/gm, '').replace('export default class', 'class');
        const ExtensionClass = new Function(...Object.keys(dependencies), compiled + '\nreturn ClipmongerExtension;')(...Object.values(dependencies));
        const extension = new ExtensionClass();
        extension.enable();
        const relay = relays[0];
        try {
            assert.deepEqual(relay.diff.denylist, prefDenylist, 'gsettings applies before config.get');
            const config = source === 'privacy.denylist' ? { privacy: { denylist: ['daemon-private'] } }
                : source === 'monitor.ignores' ? { monitor: { ignores: ['ignored-private'] } } : {};
            ipc.onConfig({ config });
            assert.deepEqual(relay.diff.denylist, source === 'gsettings' ? prefDenylist
                : [source === 'privacy.denylist' ? 'daemon-private' : 'ignored-private']);
            for (let i = 0; i < 10; i++)
                await relay.pollOnce();
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.equal(f.frames.length, 0);
            ipc.onConfig({ config: {} });
            await relay.pollOnce();
            assert.equal(f.frames.length, source === 'gsettings' ? 0 : 1);
            assert.ok(changed, 'settings changes must be connected');
            prefDenylist = ['edited-setting'];
            changed();
            assert.deepEqual(relay.diff.denylist, ['edited-setting']);
            ipc.onConfig({ config: { privacy: { denylist: ['daemon-private'] }, monitor: { ignores: ['ignore-private'] } } });
            prefDenylist = ['second-edit'];
            changed();
            assert.deepEqual(relay.diff.denylist, ['daemon-private', 'second-edit', 'ignore-private']);
            prefDenylist = [];
            changed();
            assert.deepEqual(relay.diff.denylist, ['daemon-private', 'ignore-private']);
            ipc.onConfig({ config: { ui: { native_notices: false } } });
            assert.equal(extension.paste.notices, false, 'the paste hints follow the setting');
        }
        finally {
            extension.disable();
        }
        assert.equal(disconnected, true);
    });
}
test('fix4 item4 M-N re-copying the same password extends expiry by a full hour', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        text = 'same password copied twice';
        await f.poll();
        const memory = f.relay.privacyMemory;
        const originalExpiry = (memory.sensitiveTexts.at(-1)?.expiresAt ?? 0);
        now += 50 * 60 * 1000000;
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 2);
        assert.equal((memory.sensitiveTexts.at(-1)?.expiresAt ?? 0), now + 3600 * 1000000);
        assert.ok((memory.sensitiveTexts.at(-1)?.expiresAt ?? 0) > originalExpiry);
        mimeRead = () => ['text/plain'];
        ownerChanged();
        now = originalExpiry + 100 * 1000000;
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'a re-offer after the original expiry is still private');
        now = (memory.sensitiveTexts.at(-1)?.expiresAt ?? 0) - 1;
        await f.poll();
        assert.equal(copies(f.frames).length, 2);
        now++;
        await f.poll();
        assert.equal(copies(f.frames).length, 3);
        assert.equal((memory.sensitiveTexts.at(-1)?.hash ?? null), null);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        f.relay.stop();
    }
});
test('fix4 item2 M-K unknown poll focus keeps the last private window as its fallback', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    try {
        await f.poll();
        focusWindow = { get_wm_class: () => 'private-editor' };
        await f.poll();
        focusWindow = { get_title: () => { throw new Error('disposed window'); } };
        text = 'private copy with unknown focus';
        ownerChanged();
        await f.poll();
        for (let i = 0; i < 5; i++)
            await f.poll();
        assert.equal(t34Sent(f.frames).length, 1, 'unknown focus must use the last private window');
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        text = 'later allowed copy';
        ownerChanged();
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 2);
    }
    finally {
        f.relay.stop();
    }
});
test('fix4 item2 M-L failed owner lookup cannot reuse an earlier allowed owner focus', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    try {
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        ownerChanged();
        await f.poll();
        focusWindow = { get_title: () => { throw new Error('disposed window'); } };
        text = 'private copy whose owner lookup throws';
        ownerChanged();
        focusWindow = { get_wm_class: () => 'private-editor' };
        await f.poll();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        for (let i = 0; i < 5; i++)
            await f.poll();
        assert.equal(t34Sent(f.frames).length, 1, 'poll-time private focus must replace the stale allowed owner sample');
        text = 'allowed copy after recovery';
        ownerChanged();
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 2);
    }
    finally {
        f.relay.stop();
    }
});
test('fix4 item1 no-signal empty denylist ignores earlier signal-mode refusal memory', async () => {
    const f = fixture(true);
    f.relay.refusedSource = { generation: f.relay.ownerGeneration };
    try {
        await f.poll();
        text = 'ordinary copy with earlier refusal memory';
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.equal(Buffer.from(payloadMap(f.frames[1].params.payloads)['text/plain'], 'base64').toString(), text);
    }
    finally {
        f.relay.stop();
    }
});
test('fix4 item1 disabled no-signal capture still expires password memory without clipboard reads', async () => {
    const diff = new PollDiff();
    const f = fixture(true, diff);
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        text = 'password before capture is off';
        await f.poll();
        const memory = f.relay.privacyMemory;
        assert.ok((memory.sensitiveTexts.at(-1)?.hash ?? null));
        diff.denylist = ['private-editor'];
        const reads = textReads;
        const frames = f.frames.length;
        now = (memory.sensitiveTexts.at(-1)?.expiresAt ?? 0);
        await f.poll();
        assert.equal((memory.sensitiveTexts.at(-1)?.hash ?? null), null);
        assert.equal(Math.max(0, ...memory.sensitiveTexts.map((entry) => entry.bound)), 0);
        assert.equal(textReads, reads);
        assert.equal(f.frames.length, frames);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        f.relay.stop();
    }
});
for (const [charset, value, bound] of [
    ['iso-8859-1', 'sëcret', 1024], ['utf-8', 'sëcret', 1024],
    ['iso-8859-1', 'ë'.repeat(10000), 31], ['utf-8', 'ë'.repeat(10000), 32],
]) {
    test(`fix5 item1 marked ${charset} normalizes a ${value.length}-character secret at bound ${bound}`, async () => {
        const f = fixture(false, new PollDiff({ maxBytes: bound }));
        const raw = charset === 'iso-8859-1' ? Buffer.from(value, 'latin1') : new TextEncoder().encode(value);
        const bounds = [];
        boundedTransfer = (_type, _target, max, stream, _cancel, done) => {
            bounds.push(max);
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        text = value;
        mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
            assert.equal(f.frames[0].params.event.sensitive, true);
            const utf8 = new TextEncoder().encode(value);
            const expected = createHash('sha256').update(utf8.subarray(0, bound + 1)).digest('hex')
                + (utf8.length >= bound + 1 ? ':oversize' : '');
            assert.equal(f.relay.sensitiveTextHash, expected, 'identity is a UTF-8 byte prefix');
            assert.ok(bounds.every(max => max <= 4 * (bound + 1)), 'native transfers stay bounded');
            boundedTransfer = sensitiveTransfer;
            mimeRead = () => ['text/plain;charset=utf-8'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1, 'UTF-8 re-offer stays private');
            text = 'new public copy';
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 2);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const [charset, raw] of [
    ['us-ascii', new Uint8Array([0xff])],
    ['unknown-charset', new Uint8Array([0x61])],
]) {
    test(`fix5 item1 invalid or unsupported ${charset} is a failed read without a raw hash`, async () => {
        const f = fixture();
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        text = 'previous valid secret';
        try {
            await f.poll();
            const previous = f.relay.sensitiveTextHash;
            boundedTransfer = (_t, _m, _b, stream, _c, done) => {
                stream.write(raw);
                done(null, { ok: true });
            };
            mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
            ownerChanged();
            for (let i = 0; i < 4; i++)
                await f.poll();
            assert.equal(f.relay.sensitiveTextHash, previous);
            assert.equal(f.relay.sensitiveRead.failures, 3);
            assert.equal(f.relay.sensitiveRead.hashed, false);
            assert.equal(textReads, 1, 'no unbounded St fallback for invalid or unknown encodings');
            assert.equal(f.frames.length, 2, 'the marker is still reported once');
        }
        finally {
            f.relay.stop();
        }
    });
}
async function extensionFixture() {
    const f = fixture();
    f.relay.stop();
    const ipc = f.relay.ipc;
    ipc.start = () => { ipc.captureReady = false; };
    ipc.disable = () => { ipc.captureReady = false; };
    ipc.captureReady = false;
    const relays = [];
    class Stub {
        active = false;
        getSettings() { return { get_string: () => '', get_strv: () => ['private-editor'], connect: () => 1, disconnect: () => { } }; }
        enable() { }
        disable() { }
        registerPopup() { }
        unregisterAll() { }
    }
    const { createCapturePrivacyMemory } = await import('../src/capture.js');
    const dependencies = {
        Extension: Stub, notify: () => { }, IpcClient: class {
            constructor() { return ipc; }
        },
        CaptureRelay: class extends CaptureRelay {
            constructor(...args) { super(...args); relays.push(this); }
        }, createCapturePrivacyMemory, PollDiff, Hotkeys: Stub, PasteAssist: Stub,
        PopupPlacer: Stub, PermanentHotkeys: Stub, DEFAULT_POPUP_HOTKEY: '', mergeConfig,
        nativeSha256: () => '', GLib: {}, pasteAssistChunkRequest: () => { }, pasteAssistDoneRequest: () => { },
        permanentListRequest: () => { }, useNativeBase64: () => { }, useNativeSha256: () => { }, useLanguage: () => { }, useSystemLanguages: () => { }, parsePermanents: () => [],
    };
    const compiled = readFileSync(new URL('../src/extension.js', import.meta.url), 'utf8')
        .replace(/^import .*;\n/gm, '').replace('export default class', 'class');
    const ExtensionClass = new Function(...Object.keys(dependencies), compiled + '\nreturn ClipmongerExtension;')(...Object.values(dependencies));
    const extension = new ExtensionClass();
    return { ...f, extension, relays };
}
for (const shape of ['allowed-to-denied', 'reported-allowed-to-denied', 'denied-to-allowed', 'allowed-unchanged']) {
    test(`fix8 actual enable wiring judges both startup sources: ${shape}`, async () => {
        const f = await extensionFixture();
        const { extension, relays } = f;
        extension.enable();
        relays[0].ipc.onConfig({ privacy: { denylist: [] } });
        nativeMimeTypes = ['text/plain'];
        focusWindow = { get_gtk_application_id: () => shape === 'denied-to-allowed' ? 'private-editor' : 'allowed-editor' };
        text = 'copy before disable';
        ownerChanged();
        try {
            if (shape === 'reported-allowed-to-denied')
                await relays[0].pollOnce();
            const reportsBefore = f.frames.length;
            const readsBefore = textReads;
            extension.disable();
            assert.equal(selectionHandlers.size, 0);
            assert.equal(timers.size, 0);
            if (shape.includes('to-denied')) {
                focusWindow = { get_gtk_application_id: () => 'private-editor' };
                text = 'different private copy while disabled';
                ownerChanged();
                assert.deepEqual(nativeMimeTypes, ['text/plain']);
                assert.equal(selectionHandlers.size, 0, 'the disabled extension cannot see the replacement owner');
            }
            else {
                focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
            }
            extension.enable();
            const next = relays[1];
            next.ipc.onConfig({ privacy: { denylist: [] } });
            assert.equal(selectionHandlers.size, 1);
            for (let i = 0; i < 5; i++)
                await next.pollOnce();
            if (shape === 'allowed-unchanged') {
                assert.equal(f.frames.length, 1, 'an unchanged allowed clipboard is reported once by the startup relay');
                assert.equal(textReads, 1);
                const params = f.frames[0].params;
                assert.equal(params.event.initial, true);
                assert.equal(Buffer.from(payloadMap(params.payloads)['text/plain'], 'base64').toString(), text);
            }
            else {
                assert.equal(f.frames.length, reportsBefore, 'either denylisted source refuses the startup clipboard');
                assert.equal(textReads, readsBefore, 'startup refusal must precede every content read');
                assert.deepEqual(contentReads, []);
                assert.ok(next.privacyMemory.refusedSource, 'the startup refusal stays remembered');
                focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
                await next.pollOnce();
                assert.equal(f.frames.length, reportsBefore, 'moving focus cannot release the refused clipboard');
                assert.equal(textReads, readsBefore);
            }
            const reportsAfterStartup = f.frames.length;
            focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
            text = 'new public copy after enable';
            ownerChanged();
            focusWindow = { get_gtk_application_id: () => 'private-editor' };
            await next.pollOnce();
            await next.pollOnce();
            assert.equal(f.frames.length, reportsAfterStartup + 1, 'an observed owner change uses only its own allowed copy-time source');
            const params = f.frames.at(-1).params;
            assert.equal(params.event.initial, false);
            assert.equal(params.event.source_app, 'allowed-editor');
            assert.equal(Buffer.from(payloadMap(params.payloads)['text/plain'], 'base64').toString(), text);
            assert.equal(next.privacyMemory.refusedSource, null);
        }
        finally {
            extension.disable();
            assert.equal(selectionHandlers.size, 0);
            assert.equal(timers.size, 0);
            assert.deepEqual(missingRemovals, []);
        }
    });
}
for (const offChange of ['none', 'signal-same-mimes', 'missed-signal-new-mimes']) {
    test(`fix5 item2 actual enable wiring retains copy-time focus across lock: ${offChange}`, async () => {
        const f = await extensionFixture();
        const { extension, relays } = f;
        extension.enable();
        relays[0].ipc.onConfig({ privacy: { denylist: [] } });
        focusWindow = { get_wm_class: () => 'private-editor' };
        nativeMimeTypes = ['text/plain'];
        text = 'private copy just before lock';
        ownerChanged();
        assert.equal(textReads, 0);
        assert.equal(f.frames.length, 0);
        extension.disable();
        assert.equal(selectionHandlers.size, 0, 'disable disconnects every clipboard signal');
        assert.equal(timers.size, 0, 'disable removes every clipboard timer');
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        if (offChange !== 'none') {
            text = 'public copy while capture is disabled';
            if (offChange === 'signal-same-mimes') {
                ownerChanged();
                assert.equal(selectionHandlers.size, 0, 'off-time copies have no listener');
                assert.equal(textReads, 0);
                assert.deepEqual(contentReads, []);
                assert.equal(f.frames.length, 0);
            }
            else {
                nativeMimeTypes = ['text/plain', 'text/html'];
                mimeRead = () => nativeMimeTypes;
            }
        }
        extension.enable();
        const next = relays[1];
        next.ipc.onConfig({ privacy: { denylist: [] } });
        assert.equal(selectionHandlers.size, 1, 'enable installs only its active handler');
        try {
            for (let i = 0; i < 5; i++)
                await next.pollOnce();
            if (offChange !== 'missed-signal-new-mimes') {
                assert.equal(textReads, 0, 'lock must not erase the copy-time source before its first poll');
                assert.deepEqual(contentReads, []);
                assert.equal(f.frames.length, 0);
            }
            else {
                assert.equal(f.frames.length, 1, 'a replacement while off must not inherit the private focus');
                assert.equal(Buffer.from(payloadMap(f.frames[0].params.payloads)['text/plain'], 'base64').toString(), text);
            }
            text = 'new public copy after unlock';
            ownerChanged();
            await next.pollOnce();
            assert.equal(f.frames.length, offChange !== 'missed-signal-new-mimes' ? 1 : 2);
        }
        finally {
            extension.disable();
        }
    });
}
for (const kind of ['progress', 'stalled']) {
    test(`fix5 item3 queued config waits behind a ${kind} socket upload`, async () => {
        fixture().relay.stop();
        const { systemClock } = await import('../src/ipc.js');
        const original = { ...systemClock };
        const clock = new FakeClock();
        systemClock.now = () => clock.now();
        systemClock.setTimeout = (fn, ms) => clock.setTimeout(fn, ms);
        systemClock.clearTimeout = handle => clock.clearTimeout(handle);
        const ipc = new IpcClient();
        ipc.relay.state = 'Ready';
        ipc.relay.onIntent = () => { };
        let closes = 0;
        ipc.conn = { close: () => { closes++; } };
        const socket = { finish: null };
        let calls = 0;
        const frames = [];
        let line = '';
        const output = {
            write_bytes_async: (bytes, _p, _c, done) => {
                calls++;
                socket.finish = () => {
                    socket.finish = null;
                    line += new TextDecoder().decode(bytes.data);
                    if (line.endsWith('\n')) {
                        const frame = JSON.parse(line);
                        line = '';
                        frames.push(frame);
                        ipc.relay.resolveResponse(frame.id, { complete: frame.id });
                    }
                    done(output, bytes.data.length);
                };
            }, write_bytes_finish: (size) => size,
        };
        ipc.out = output;
        // A notification has no per-request timer, so only the queue's guard can
        // detect a socket that never finishes even its first write.
        if (kind === 'stalled')
            ipc.notify({ v: 'ipc/v1', id: 'notice', kind: 'req', method: 'blob.put' });
        const upload = kind === 'progress'
            ? ipc.request({ v: 'ipc/v1', id: 'slow-upload', kind: 'req', method: 'blob.put', params: { data: 'x'.repeat(300000) } })
            : Promise.resolve({ complete: 'no-upload' });
        const config = ipc.request({ v: 'ipc/v1', id: 'queued-config', kind: 'req', method: 'config.get' });
        const observed = Promise.allSettled([upload, config]);
        try {
            for (let i = 0; i < 10; i++)
                await Promise.resolve();
            assert.equal(calls, 1, 'Gio writes are serialized');
            if (kind === 'progress') {
                for (let chunk = 0; chunk < 6; chunk++) {
                    clock.advance(6000);
                    assert.equal(closes, 0, 'progressing upload must not expire the queued config request');
                    assert.ok(socket.finish);
                    socket.finish();
                    for (let i = 0; i < 12; i++)
                        await Promise.resolve();
                }
                const results = await observed;
                assert.ok(clock.now() > 15000);
                assert.deepEqual(frames.map(frame => frame.id), ['slow-upload', 'queued-config']);
                assert.deepEqual(results.map(result => result.status), ['fulfilled', 'fulfilled']);
                assert.equal(ipc.relay.pendingCount, 0);
                assert.equal(closes, 0);
                assert.equal(clock.pendingTimers, 0, 'completed writes and replies remove both guards');
            }
            else {
                clock.advance(15001);
                assert.equal(closes, 0, 'a queued request does not start its own 15-second deadline');
                clock.advance(44999);
                assert.equal(closes, 1, 'a queue with no progress closes after the longer 60-second guard');
                const results = await observed;
                assert.equal(results[1].status, 'rejected');
                if (results[1].status === 'rejected')
                    assert.ok(results[1].reason instanceof TransportError);
                assert.equal(ipc.relay.pendingCount, 0);
                const remainingTimers = clock.pendingTimers;
                socket.finish();
                for (let i = 0; i < 12; i++)
                    await Promise.resolve();
                assert.equal(calls, 1, 'expired queued requests never write on the old socket');
                assert.equal(clock.pendingTimers, remainingTimers, 'late completion cannot arm a guard for a closed socket');
            }
        }
        finally {
            ipc.disable();
            await observed;
            Object.assign(systemClock, original);
        }
    });
}
for (const charset of ['utf-8', 'iso-8859-1']) {
    for (const noSignal of [false, true]) {
        test(`fix6 D1 empty hinted ${charset} without conversion (no signal: ${noSignal})`, async () => {
            const f = fixture(noSignal);
            text = '';
            mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
            try {
                for (let i = 0; i < 5; i++)
                    await f.poll();
                assert.deepEqual(conversions, [], 'GLib rejects a zero-length input');
                assert.equal(f.relay.sensitiveTextHash, null, 'empty text retains no secret identity');
                assert.equal(f.relay.sensitiveRead.failures, 3);
                assert.equal(f.relay.sensitiveRead.hashed, false);
                assert.equal(f.relay.privacyMemory.uncertainText, true);
                assert.equal(f.frames.length, 1);
                assert.deepEqual(f.frames[0].params.event.offers, []);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const target of ['UTF8_STRING', 'text/plain;charset=utf-8', 'text/plain;charset="UTF-8"', 'text/plain']) {
    test(`fix6 D2 hinted ${target} keeps the ordinary raw UTF-8 identity`, async () => {
        const f = fixture();
        const raw = new Uint8Array([0x61, 0xff, 0xc3]);
        boundedTransfer = (_t, _m, max, stream, _c, done) => {
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        mimeRead = () => [target, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update(raw).digest('hex'));
            assert.deepEqual(conversions, [], 'ordinary UTF-8 hashing performs no charset validation');
            assert.equal(f.relay.sensitiveRead.failures, 0);
            assert.equal(copies(f.frames).length, 1);
            mimeRead = () => ['UTF8_STRING'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1, 'an identical raw re-offer stays private');
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
function encodedText(value, charset) {
    if (/^utf-?32/i.test(charset)) {
        const points = Array.from(value, char => char.codePointAt(0));
        const buffer = Buffer.alloc(points.length * 4);
        points.forEach((point, index) => {
            if (/be$/i.test(charset))
                buffer.writeUInt32BE(point, index * 4);
            else
                buffer.writeUInt32LE(point, index * 4);
        });
        return buffer;
    }
    if (/^utf-?16/i.test(charset)) {
        const buffer = Buffer.from(value, 'utf16le');
        return /be$/i.test(charset) ? buffer.swap16() : buffer;
    }
    return Buffer.from(value, /^utf-?8$/i.test(charset) ? 'utf8' : 'latin1');
}
for (const [charset, width] of [
    ['utf-8', 1], ['iso-8859-1', 1], ['latin1', 1], ['us-ascii', 1], ['windows-1252', 1],
    ['utf-16', 2], ['utf-16le', 2], ['UTF16BE', 2],
    ['utf-32', 4], ['utf-32le', 4], ['UTF32BE', 4], ['unknown-charset', 0],
]) {
    test(`fix6 D3 ${charset} requests only its character-width bound`, async () => {
        const bound = 7;
        const f = fixture(false, new PollDiff({ maxBytes: bound }));
        const raw = encodedText('a'.repeat(100), charset);
        const sizes = [];
        boundedTransfer = (_t, _m, max, stream, _c, done) => {
            sizes.push(max);
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            assert.deepEqual(sizes, width ? [width * (bound + (width === 2 ? 3 : width === 4 ? 2 : 1))] : [], 'unknown charsets must fail before reading');
            if (width) {
                const expected = createHash('sha256').update('a'.repeat(bound + 1)).digest('hex') + ':oversize';
                assert.equal(f.relay.sensitiveTextHash, expected);
                assert.equal(f.relay.sensitiveRead.failures, 0);
            }
            else {
                assert.equal(f.relay.sensitiveTextHash, null);
                assert.equal(f.relay.sensitiveRead.failures, 1);
                assert.deepEqual(conversions, []);
            }
            assert.equal(textReads, 0, 'bounded reads never fall back to St');
            assert.equal(f.frames.length, 1);
            assert.deepEqual(f.frames[0].params.event.offers, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('fix6 D5 stop leaves no signal connections or timers with remembered focus', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    nativeMimeTypes = ['text/plain'];
    focusWindow = { get_wm_class: () => 'private-editor' };
    ownerChanged();
    await f.poll();
    assert.ok(f.relay.privacyMemory.copySource);
    assert.ok(f.relay.privacyMemory.refusedSource);
    f.relay.stop();
    assert.equal(selectionHandlers.size, 0);
    assert.equal(timers.size, 0);
    f.relay.stop();
    assert.deepEqual(missingRemovals, [], 'stop is idempotent');
});
for (const stage of ['mime', 'text', 'content', 'bounded-secret', 'bounded-ordinary']) {
    test(`fix6 D5 stop cancels the pending ${stage} read and every timer`, async () => {
        const f = fixture();
        let late = null;
        let cancellable = null;
        nativeMimeTypes = ['text/plain'];
        ownerChanged();
        if (stage === 'mime')
            mimeRead = () => new Promise(resolve => { late = () => resolve(['text/plain']); });
        else if (stage === 'text')
            textRead = done => { late = () => done(text); };
        else if (stage === 'content') {
            mimeRead = () => ['image/png'];
            contentRead = (_mime, done) => { late = () => done({ get_data: () => contentBytes }); };
        }
        else {
            mimeRead = () => stage === 'bounded-secret' ? ['UTF8_STRING', PASSWORD_HINT_MIME] : ['UTF8_STRING'];
            boundedTransfer = (_t, _m, _max, stream, cancel, done) => {
                cancellable = cancel;
                late = () => { stream.write(new TextEncoder().encode(text)); done(null, { ok: true }); };
            };
        }
        const pending = f.poll();
        for (let i = 0; i < 6; i++)
            await Promise.resolve();
        assert.ok(late, 'read is waiting for its callback');
        assert.ok([...timers.values()].some(timer => timer.ms === 1500));
        try {
            f.relay.stop();
            assert.equal(selectionHandlers.size, 0);
            assert.equal(timers.size, 0, 'read watchdogs must not survive stop');
            if (cancellable)
                assert.equal(cancellable.cancelled, true);
            await pending;
            assert.equal(f.relay.diff.isReading, false);
            assert.equal(f.relay.sensitiveTextHash, null);
            late();
            await Promise.resolve();
            assert.equal(f.frames.length, 0);
            assert.equal(timers.size, 0);
            assert.deepEqual(missingRemovals, [], 'late callbacks do not remove an expired timer twice');
        }
        finally {
            f.relay.stop();
            late();
            await pending;
        }
    });
}
for (const changed of [false, true]) {
    test(`fix6 D5 startup-only refusal checks native formats after lock: changed=${changed}`, async () => {
        const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
        nativeMimeTypes = ['text/plain'];
        focusWindow = { get_wm_class: () => 'private-editor' };
        await f.poll();
        const memory = f.relay.privacyMemory;
        const ipc = f.relay.ipc;
        assert.equal(memory.copySource, null);
        assert.ok(memory.refusedSource);
        f.relay.stop();
        focusWindow = { get_wm_class: () => 'allowed-editor' };
        if (changed)
            nativeMimeTypes = ['text/plain', 'text/html'];
        mimeRead = () => nativeMimeTypes;
        text = 'clipboard on return';
        const next = new CaptureRelay(ipc, new PollDiff({ denylist: ['private-editor'] }), 500, memory);
        next.start();
        try {
            assert.equal(memory.refusedSource === null, changed, 'format change clears refusal before the startup poll');
            await next.pollOnce();
            assert.equal(f.frames.length, changed ? 1 : 0);
            assert.equal(textReads, changed ? 1 : 0);
        }
        finally {
            next.stop();
        }
    });
}
for (const [charset, value, bound] of [
    ['utf-16le', 'sëcret 😀 end', 1024], ['utf-16be', 'sëcret 😀 end', 1024],
    ['utf-16', 'sëcret 😀 end', 1024], ['utf-32', 'sëcret 😀 end', 1024],
    ['utf-32le', 'sëcret 😀 end', 1024], ['utf-32be', 'sëcret 😀 end', 1024],
    ['utf-16le', 'a'.repeat(1000), 31], ['utf-32le', 'a'.repeat(1000), 31],
    ['utf-8', 'a😀'.repeat(100), 1], ['utf-16le', 'ë😀'.repeat(100), 1],
    ['utf-16be', 'ëëë😀'.repeat(100), 3], ['utf-32be', '😀'.repeat(100), 2],
]) {
    test(`fix6 D4 ${charset} identity and re-offer for ${value.length} characters at bound ${bound}`, async () => {
        const f = fixture(false, new PollDiff({ maxBytes: bound }));
        const bom = /^utf-(16|32)$/.test(charset) ? '\ufeff' : '';
        const raw = encodedText(bom + value, charset);
        const sizes = [];
        boundedTransfer = (_t, _m, max, stream, _c, done) => {
            sizes.push(max);
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            const utf8 = new TextEncoder().encode(value);
            const expected = createHash('sha256').update(utf8.subarray(0, bound + 1)).digest('hex')
                + (utf8.length >= bound + 1 ? ':oversize' : '');
            assert.equal(f.relay.sensitiveTextHash, expected, 'identity includes the same partial UTF-8 byte as ordinary capture');
            const width = /16/.test(charset) ? 2 : /32/.test(charset) ? 4 : 1;
            assert.deepEqual(sizes, [width * (bound + (width === 2 ? 3 : width === 4 ? 2 : 1))]);
            assert.equal(f.relay.sensitiveRead.failures, 0);
            assert.deepEqual(f.frames[0].params.event.offers, []);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            boundedTransfer = (_t, _m, max, stream, _c, done) => {
                stream.write(utf8.subarray(0, max));
                done(null, { ok: true });
            };
            mimeRead = () => ['UTF8_STRING'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1, 'a converted secret must match its raw UTF-8 re-offer');
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const [charset, raw] of [
    ['utf-16le', new Uint8Array([0x00, 0xd8])],
    ['utf-32le', new Uint8Array([0x00, 0x00, 0x11, 0x00])],
    ['utf-32be', new Uint8Array([0x00, 0x00, 0x61])],
]) {
    test(`fix6 D4 incomplete or invalid ${charset} retains the previous identity`, async () => {
        const f = fixture();
        mimeRead = () => ['UTF8_STRING', PASSWORD_HINT_MIME];
        text = 'last known secret';
        try {
            await f.poll();
            const previous = f.relay.sensitiveTextHash;
            boundedTransfer = (_t, _m, _max, stream, _c, done) => {
                stream.write(raw);
                done(null, { ok: true });
            };
            mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
            ownerChanged();
            for (let i = 0; i < 4; i++)
                await f.poll();
            assert.equal(f.relay.sensitiveTextHash, previous);
            assert.equal(f.relay.sensitiveRead.failures, 3);
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const shape of ['refused-before-lock', 'allowed-before-lock', 'popup-focus', 'two-locks']) {
    test(`fix6 D4 actual enable wiring preserves ${shape}`, async () => {
        const f = await extensionFixture();
        const { extension, relays } = f;
        extension.enable();
        const first = relays[0];
        first.ipc.onConfig({ privacy: { denylist: [] } });
        nativeMimeTypes = ['text/plain'];
        focusWindow = { get_gtk_application_id: () => shape === 'allowed-before-lock' ? 'allowed-editor' : 'private-editor' };
        text = `copy before lock: ${shape}`;
        try {
            if (shape === 'popup-focus') {
                await first.pollOnce();
                focusWindow = { get_title: () => POPUP_TITLE };
            }
            ownerChanged();
            if (shape === 'refused-before-lock' || shape === 'two-locks') {
                await first.pollOnce();
                assert.ok(first.privacyMemory.refusedSource, 'relay 1 remembers its polled refusal');
            }
            if (shape === 'popup-focus')
                assert.equal(first.privacyMemory.copySource.focus.popup, true);
            const cycles = shape === 'two-locks' ? 2 : 1;
            for (let cycle = 0; cycle < cycles; cycle++) {
                extension.disable();
                assert.equal(selectionHandlers.size, 0);
                assert.equal(timers.size, 0);
                focusWindow = { get_gtk_application_id: () => shape === 'allowed-before-lock' ? 'private-editor' : 'allowed-editor' };
                extension.enable();
                const next = relays[cycle + 1];
                next.ipc.onConfig({ privacy: { denylist: [] } });
                for (let i = 0; i < 5; i++)
                    await next.pollOnce();
                assert.equal(t34Sent(f.frames).length, 0, 'either remembered or current denylisted focus refuses the startup copy');
                assert.equal(f.frames.length, shape === 'refused-before-lock' || shape === 'two-locks' ? 1 : 0, 'a relay started after the lock does not report the copy again');
                assert.equal(textReads, 0);
                assert.deepEqual(contentReads, []);
            }
            focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
            text = 'new public copy after lock cycles';
            ownerChanged();
            await relays.at(-1).pollOnce();
            assert.equal(t34Sent(f.frames).length, 1);
            assert.equal(t34Sent(f.frames).at(-1).params.event.initial, false);
        }
        finally {
            extension.disable();
            assert.equal(selectionHandlers.size, 0);
            assert.equal(timers.size, 0);
        }
    });
}
for (const charset of ['utf-16', 'utf-32']) {
    test(`fix7 D-A ${charset} mock consumes the BOM without adding UTF-8 bytes`, () => {
        const width = charset === 'utf-16' ? 2 : 4;
        const raw = encodedText('\ufeff' + 'a'.repeat(100), charset).subarray(0, width * 32);
        const [utf8, consumed] = globalThis.__captureShell.GLib.convert(raw, 'UTF-8', charset);
        assert.equal(consumed, width * 32);
        assert.deepEqual(utf8, new TextEncoder().encode('a'.repeat(31)), 'matches GLib with a capped BOM-bearing transfer');
    });
}
for (const [charset, value, bound] of [
    ['utf-16', 'a'.repeat(100), 31], ['utf-32', 'a'.repeat(100), 31],
    ['utf-16', 'a'.repeat(31), 31], ['utf-32', 'a'.repeat(31), 31],
    ['utf-16le', 'a'.repeat(31) + '😀 suffix', 31],
    ['utf-16be', 'a'.repeat(31) + '😀 suffix', 31],
    ['utf-16le', 'a'.repeat(32) + '😀 suffix', 31],
    ['utf-16le', 'ë\ud800', 1],
    ['utf-16', 'a'.repeat(31) + '😀 suffix', 31],
]) {
    test(`fix7 D-A ${charset} keeps a matching identity for ${value.length} units at bound ${bound}`, async () => {
        const f = fixture(false, new PollDiff({ maxBytes: bound }));
        const bom = /^utf-(16|32)$/.test(charset) ? '\ufeff' : '';
        const raw = encodedText(bom + value, charset);
        const sizes = [];
        boundedTransfer = (_t, _m, max, stream, _c, done) => {
            sizes.push(max);
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            const utf8 = new TextEncoder().encode(value);
            const expected = createHash('sha256').update(utf8.subarray(0, bound + 1)).digest('hex')
                + (utf8.length >= bound + 1 ? ':oversize' : '');
            assert.equal(f.relay.sensitiveTextHash, expected, 'converted identity uses the ordinary UTF-8 prefix');
            assert.equal(f.relay.sensitiveRead.failures, 0);
            const width = /16/.test(charset) ? 2 : 4;
            assert.deepEqual(sizes, [width * (bound + (width === 2 ? 3 : 2))]);
            assert.deepEqual(f.frames[0].params.event.offers, []);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            boundedTransfer = (_t, _m, max, stream, _c, done) => {
                stream.write(utf8.subarray(0, max));
                done(null, { ok: true });
            };
            mimeRead = () => ['UTF8_STRING'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1, 'the ordinary re-offer stays private');
        }
        finally {
            f.relay.stop();
        }
    });
}
const singleByteAliases = [
    ...[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16].flatMap(part => [...(part === 11 || part === 13 ? [`ISO-8859-${part}`] : [`ISO_8859-${part}`]), `ISO8859-${part}`, `iSo 8859 ${part}`]),
    ...Array.from({ length: 10 }, (_, index) => [`latin${index + 1}`, ...(index === 8 ? [] : [`l${index + 1}`])]).flat(),
    'cp819', 'IBM819',
    ...Array.from({ length: 9 }, (_, index) => [`windows-125${index}`, `WINDOWS-125${index}`, `cp125${index}`]).flat(),
    'KOI8-R', 'koi8-r', 'KOI8 U', 'ascii', 'us-ascii', 'US-ASCII', 'ANSI_X3.4-1968',
];
for (const charset of [...singleByteAliases, 'ISO-8859-12', 'unknown charset', 'shift_jis']) {
    test(`fix7 D-B single-byte alias ${charset}`, async () => {
        let supported = singleByteAliases.includes(charset);
        try {
            nativeConvert(new Uint8Array(), charset);
        }
        catch {
            supported = false;
        }
        const bound = 7;
        const f = fixture(false, new PollDiff({ maxBytes: bound }));
        const raw = new TextEncoder().encode('a'.repeat(100));
        const sizes = [];
        boundedTransfer = (_t, _m, max, stream, _c, done) => {
            sizes.push(max);
            stream.write(raw.subarray(0, max));
            done(null, { ok: true });
        };
        mimeRead = () => [`text/plain;charset="${charset}"`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            assert.deepEqual(sizes, supported ? [bound + 1] : [], 'only known single-byte aliases may read');
            assert.deepEqual(conversions, supported ? [charset] : []);
            assert.equal(f.relay.sensitiveRead.failures, supported ? 0 : 1);
            assert.equal(f.relay.sensitiveTextHash, supported
                ? createHash('sha256').update(raw.subarray(0, bound + 1)).digest('hex') + ':oversize' : null);
            assert.equal(textReads, 0, 'unrecognised labels never fall back to St');
            assert.equal(copies(f.frames).length, 1);
            assert.deepEqual(f.frames[0].params.event.offers, []);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            if (supported) {
                mimeRead = () => ['UTF8_STRING'];
                ownerChanged();
                await f.poll();
                assert.equal(copies(f.frames).length, 1, 'a recognised alias retains the ordinary prefix identity');
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const mime of [
    'text/plain;charset=utf-8;format=flowed',
    'text/plain;format=flowed;charset=utf-8',
    'text/plain;charset=iso-8859-1;format=flowed',
    'text/plain;format=flowed',
    'text/plain ; format=flowed',
]) {
    for (const configured of [false, true]) {
        for (const bounded of [false, true]) {
            test(`round3 parameterized text keeps its exact configured name: ${mime}, configured=${configured}, bounded=${bounded}`, async () => {
                const diff = new PollDiff(configured ? { formats: [mime] } : {});
                const f = fixture(false, diff);
                const raw = new Uint8Array([0x63, 0x61, 0x66, 0xe9]);
                const calls = [];
                mimeRead = () => [mime];
                contentBytes = raw;
                if (bounded)
                    boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
                        calls.push(target);
                        stream.write(raw.subarray(0, bound));
                        done(null, { ok: true });
                    };
                try {
                    await f.poll();
                    assert.equal(textReads, 0, 'exact parameterized formats use their own bytes, like native capture');
                    assert.deepEqual(conversions, []);
                    assert.deepEqual(calls, configured && bounded ? [mime] : []);
                    assert.deepEqual(contentReads, configured && !bounded ? [mime] : []);
                    assert.equal(f.frames.length, configured ? 1 : 0);
                    if (configured) {
                        const params = f.frames[0].params;
                        assert.deepEqual(params.event.offers, [{ mime, bytes_hint: raw.length }]);
                        assert.deepEqual(params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
                    }
                }
                finally {
                    f.relay.stop();
                }
            });
        }
    }
}
for (const droppedText of [false, true]) {
    for (const failedHook of [false, true]) {
        test(`round3 relay lowering and restoring max_bytes never re-reports an image: droppedText=${droppedText}, noSignal=${failedHook}`, async () => {
            const diff = new PollDiff({ maxBytes: 100, formatLimits: droppedText ? { text: 2 } : {} });
            const f = fixture(failedHook, diff);
            mimeRead = () => ['text/plain;charset=utf-8', 'image/png'];
            const image = new Uint8Array(8).fill(1);
            const companion = new TextEncoder().encode(droppedText ? 'companion exceeds its text limit' : 'hi');
            boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
                stream.write((mime === 'image/png' ? image : companion).subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(f.frames.length, 1);
                const payloads = payloadMap(f.frames[0].params.payloads);
                assert.equal(payloads['image/png'], Buffer.from(image).toString('base64'));
                assert.equal(payloads['text/plain'] !== undefined, !droppedText);
                diff.maxBytes = 3;
                for (let poll = 0; poll < 2; poll++)
                    await f.poll();
                assert.equal(f.frames.length, 1, 'lowering the limit must leave the stored copy alone');
                diff.maxBytes = 100;
                for (let poll = 0; poll < 2; poll++)
                    await f.poll();
                assert.equal(f.frames.length, 1, 'restoring the limit must not send a report that could restore deleted history');
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
test('round3 bare charset normalization does not read an unconfigured parameterized target', async () => {
    const f = fixture();
    const target = 'text/plain;charset=iso-8859-1';
    const calls = [];
    mimeRead = () => ['text/plain;charset=utf-8;format=flowed', target];
    const raw = new Uint8Array([0x63, 0x61, 0x66, 0xe9]);
    boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
        calls.push(mime);
        stream.write(raw.subarray(0, bound));
        done(null, { ok: true });
    };
    try {
        await f.poll();
        assert.deepEqual(calls, [target]);
        assert.equal(textReads, 0);
        assert.deepEqual(conversions, ['iso-8859-1']);
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain;charset=utf-8', inline_b64: Buffer.from('café').toString('base64') }]);
    }
    finally {
        f.relay.stop();
    }
});
test('round3 configured parameterized text and ordinary text retain both native names', async () => {
    const mime = 'text/plain;charset=utf-8;format=flowed';
    const f = fixture(false, new PollDiff({ formats: [mime, 'text/plain'] }));
    mimeRead = () => [mime, 'text/plain'];
    text = 'ordinary text';
    const raw = new TextEncoder().encode('parameterized text');
    contentBytes = raw;
    try {
        await f.poll();
        assert.deepEqual(contentReads, [mime]);
        assert.equal(textReads, 1);
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [
            { mime, inline_b64: Buffer.from(raw).toString('base64') },
            { mime: 'text/plain', inline_b64: Buffer.from(text).toString('base64') },
        ]);
    }
    finally {
        f.relay.stop();
    }
});
test('round3 strict privacy accepts an exact plain text name with whitespace before its parameters', async () => {
    const mime = 'text/plain ; format=flowed';
    const f = fixture(false, new PollDiff({ formats: [mime], strict: true }));
    mimeRead = () => [mime];
    try {
        await f.poll();
        assert.deepEqual(contentReads, [mime]);
        assert.equal(f.frames.length, 1);
        const params = f.frames[0].params;
        assert.equal(params.event.sensitive, false);
        assert.deepEqual(params.payloads, [{ mime, inline_b64: Buffer.from(contentBytes).toString('base64') }]);
    }
    finally {
        f.relay.stop();
    }
});
for (const charset of ['utf-8', 'iso-8859-1']) {
    test(`round3 exact parameterized ${charset} text retains sensitive re-offer suppression`, async () => {
        const mime = `text/plain;charset=${charset};format=flowed`;
        const diff = new PollDiff();
        diff.formats.push(mime);
        const f = fixture(false, diff);
        let raw = encodedText('café', charset);
        let reads = 0;
        mimeRead = () => [mime, PASSWORD_HINT_MIME];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            reads++;
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
            assert.equal(copies(f.frames)[0].params.event.sensitive, true);
            mimeRead = () => [mime];
            ownerChanged();
            await f.poll();
            await f.poll();
            assert.equal(copies(f.frames).length, 1, 'removing the password hint must not expose the same text under its exact name');
            assert.equal(reads, 2, 'the converted identity stays cached for the unchanged owner');
            raw = encodedText('autre café', charset);
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 2);
            assert.deepEqual(copies(f.frames)[1].params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const charset of ['iso-8859-1', 'windows-1252', 'utf-16le', 'utf-32be', 'unknown-charset']) {
    test(`t22 item3 ordinary ${charset} text is bounded and normalized`, async () => {
        const f = fixture();
        const value = 'café';
        const raw = encodedText(value, charset);
        const calls = [];
        mimeRead = () => [`text/plain;charset=${charset}`];
        textRead = done => done(null);
        boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
            calls.push(target);
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(textReads, 0);
            if (charset === 'unknown-charset') {
                assert.deepEqual(calls, []);
                assert.equal(f.frames.length, 0);
            }
            else {
                assert.deepEqual(calls, [`text/plain;charset=${charset}`]);
                assert.equal(f.frames.length, 1);
                assert.deepEqual(payloadMap(f.frames[0].params.payloads), { 'text/plain;charset=utf-8': Buffer.from(value).toString('base64') });
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t22 item6a relay suppresses an oversized paste including skipped companions', async () => {
    const f = fixture(false, new PollDiff({ maxBytes: 3 }));
    text = 'pasted text';
    mimeRead = () => ['UTF8_STRING', 'text/html', 'image/png'];
    f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) },
        { mime: 'text/html', bytes: new Uint8Array([1, 2]) }, { mime: 'image/png', bytes: new Uint8Array([1, 2]) }]);
    boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
        stream.write(new TextEncoder().encode(text).subarray(0, bound));
        done(null, { ok: true });
    };
    try {
        await f.poll();
        assert.equal(f.frames.length, 0);
        assert.deepEqual(contentReads, []);
    }
    finally {
        f.relay.stop();
    }
});
test('t22 item7 owner changes release cached payloads immediately', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    try {
        await f.poll();
        assert.equal(f.relay.binaryOffers.size, 1);
        ownerChanged();
        assert.equal(f.relay.binaryOffers.size, 0);
    }
    finally {
        f.relay.stop();
    }
});
test('t22 item7 limit changes discard unused cached formats', async () => {
    const diff = new PollDiff();
    const f = fixture(false, diff);
    mimeRead = () => ['image/png', 'text/html'];
    try {
        await f.poll();
        assert.equal(f.relay.binaryOffers.size, 2);
        diff.maxBytes = 1;
        diff.strict = true;
        await f.poll();
        assert.equal(f.relay.binaryOffers.size, 0);
    }
    finally {
        f.relay.stop();
    }
});
test('t22 item7 changing advertisements cannot grow the binary cache beyond the report budget', async () => {
    const diff = new PollDiff();
    const f = fixture(false, diff);
    try {
        for (let poll = 0; poll < 12; poll++) {
            const formats = Array.from({ length: 40 }, (_, n) => `image/x-${poll}-${n}`);
            diff.formats = formats;
            mimeRead = () => formats;
            await f.poll();
            assert.ok(f.relay.binaryOffers.size <= 32);
            assert.deepEqual([...f.relay.binaryOffers.keys()], formats.slice(0, 32));
        }
    }
    finally {
        f.relay.stop();
    }
});
for (const noSignal of [false, true]) {
    test(`t22 item6e changing a stored copy's cap does not duplicate it, no signals=${noSignal}`, async () => {
        const diff = new PollDiff({ maxBytes: 100 });
        const f = fixture(noSignal, diff);
        mimeRead = () => ['UTF8_STRING'];
        text = 'stored text';
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            stream.write(new TextEncoder().encode(text).subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(f.frames.length, 1);
            diff.maxBytes = 3;
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, 1);
            diff.maxBytes = 100;
            await f.poll();
            assert.equal(f.frames.length, 1);
            text = 'another stored text';
            if (!noSignal)
                ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t22 item4 strict refusal reaches the daemon strict metadata branch', async () => {
    const f = fixture(false, new PollDiff({ strict: true }));
    mimeRead = () => ['image/png', 'text/plain;name=' + 'x'.repeat(128)];
    try {
        await f.poll();
        const params = f.frames[0].params;
        assert.equal(params.event.sensitive, false, 'sensitive=true is recorded as private, before the daemon strict check');
        assert.deepEqual(params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
        assert.deepEqual(payloadMap(params.payloads), {});
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
    }
    finally {
        f.relay.stop();
    }
});
test('t22 item1 text-first reads preserve advertised report order within the budget', async () => {
    const f = fixture();
    mimeRead = () => ['image/png', 'text/html', 'text/plain'];
    try {
        await f.poll();
        assert.deepEqual(readOrder, ['text/plain', 'image/png', 'text/html']);
        assert.deepEqual(f.frames[0].params.event.offers.map((offer) => offer.mime), ['image/png', 'text/html', 'text/plain']);
    }
    finally {
        f.relay.stop();
    }
});
for (const [mime, family] of [['image/png', 'image'], ['text/plain;charset=utf-8', 'text']]) {
    test(`fix1 limited ${family} report satisfies the daemon format-limit rule`, async () => {
        const diff = new PollDiff({ formatLimits: { [family]: 3 } });
        const f = fixture(false, diff);
        mimeRead = () => [mime];
        boundedTransfer = (_t, _m, bound, stream, _c, done) => {
            stream.write(new Uint8Array(bound).fill(65));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            const params = f.frames[0].params;
            // report_format_limited and report_text_limited require a numeric hint above the format limit.
            assert.ok(params.event.offers.some((o) => o.mime === (family === 'text' ? 'text/plain' : mime)
                && Number.isSafeInteger(o.bytes_hint) && o.bytes_hint > 3));
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.deepEqual(params.event.truncated, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const mode of ['unsupported', 'unavailable', 'throws']) {
    test(`fix2 bare text/plain retains St fallback when bounded charset is ${mode}`, async () => {
        const f = fixture();
        const charset = mode === 'unsupported' ? 'gb2312' : 'iso-8859-1';
        mimeRead = () => ['text/plain', `text/plain;charset=${charset}`];
        if (mode === 'throws')
            boundedTransfer = () => { throw new Error('binding unavailable'); };
        try {
            await f.poll();
            assert.equal(textReads, 1);
            assert.equal(f.frames.length, 1);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), { 'text/plain': Buffer.from(text).toString('base64') });
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const [mime, charset, width] of [['image/png', '', 1], ['text/plain;charset=iso-8859-1', 'iso-8859-1', 1],
    ['text/plain;charset=utf-16le', 'utf-16le', 2], ['text/plain;charset=utf-32be', 'utf-32be', 4]]) {
    test(`fix6 ordinary ${mime} read allows BOM and surrogate units beyond the smaller cap`, async () => {
        const f = fixture(false, new PollDiff({ maxBytes: 3, formatLimits: { image: 100, text: 100 } }));
        mimeRead = () => [mime];
        const bounds = [];
        const raw = charset ? encodedText('a'.repeat(100), charset) : new Uint8Array(100).fill(65);
        boundedTransfer = (_t, _m, bound, stream, _c, done) => {
            bounds.push(bound);
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.deepEqual(bounds, [width * (3 + (width === 2 ? 3 : width === 4 ? 2 : 1))]);
            assert.deepEqual(f.frames[0].params.event.truncated, [charset ? 'text/plain;charset=utf-8' : mime]);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const noSignal of [false, true]) {
    for (const family of ['text', 'image']) {
        test(`fix7 lowering ${family} limit does not re-report stored copy, no signals=${noSignal}`, async () => {
            const diff = new PollDiff({ maxBytes: 100 });
            const f = fixture(noSignal, diff);
            mimeRead = () => ['UTF8_STRING', 'image/png'];
            text = 'stored text';
            boundedTransfer = (_t, mime, bound, stream, _c, done) => {
                const bytes = mime === 'UTF8_STRING' ? new TextEncoder().encode(text) : contentBytes;
                stream.write(bytes.subarray(0, bound));
                done(null, { ok: true });
            };
            contentBytes = new Uint8Array(8).fill(65);
            try {
                await f.poll();
                assert.equal(f.frames.length, 1);
                for (const limit of [3, 2, 100, 3, 100]) {
                    diff.formatLimits = { [family]: limit };
                    await f.poll();
                    await f.poll();
                    assert.equal(f.frames.length, 1, `limit ${limit} alone cannot report again`);
                }
                text = 'new clipboard text';
                contentBytes = new Uint8Array(9).fill(66);
                if (!noSignal)
                    ownerChanged();
                await f.poll();
                assert.equal(f.frames.length, 2);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const sensitive of [false, true]) {
    test(`fix8 text target scans and read key stop at 256 names, sensitive=${sensitive}`, async () => {
        const f = fixture();
        const calls = [];
        const capped = [sensitive ? 'application/x-first' : 'text/plain',
            ...Array.from({ length: 255 }, (_, i) => `application/x-${i}`)];
        mimeRead = () => [...capped, 'text/plain;charset=utf-8', ...(sensitive ? [PASSWORD_HINT_MIME] : [])];
        boundedTransfer = (_t, mime, _bound, stream, _c, done) => {
            calls.push(mime);
            stream.write(new Uint8Array([65]));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.deepEqual(calls, sensitive ? [] : ['text/plain']);
            assert.equal(f.frames.length, 1);
            assert.equal(f.frames[0].params.event.sensitive, sensitive, 'privacy still checks the full list');
            if (!sensitive) {
                assert.equal(textReads, 0);
                assert.equal(f.relay.textReadOwner, `0:${capped.slice().sort().join('\n')}`);
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('fix9 text-only charset conversion failure exhausts the owner after three attempts', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain;charset=ascii'];
    let raw = new Uint8Array([255]);
    let transfers = 0;
    boundedTransfer = (_t, _m, _bound, stream, _c, done) => {
        transfers++;
        stream.write(raw);
        done(null, { ok: true });
    };
    try {
        for (let poll = 0; poll < 10; poll++)
            await f.poll();
        assert.equal(transfers, 3);
        assert.equal(conversions.length, 3);
        assert.equal(textReads, 0);
        assert.equal(f.frames.length, 0);
        assert.equal(f.relay.exhaustedTextOwner, 0);
        raw = new Uint8Array([65]);
        ownerChanged();
        await f.poll();
        assert.equal(transfers, 4);
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain;charset=utf-8', inline_b64: 'QQ==' }]);
    }
    finally {
        f.relay.stop();
    }
});
test('fix10 relay captures capped advertisements with more than 256 names', async () => {
    const f = fixture();
    mimeRead = () => ['UTF8_STRING', 'image/png', ...Array.from({ length: 254 }, (_, i) => `application/x-${i}`), 'text/html'];
    try {
        await f.poll();
        assert.deepEqual(readOrder, ['text/plain', 'image/png']);
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.event.offers.map((o) => o.mime), ['text/plain', 'image/png']);
        assert.deepEqual(f.frames[0].params.payloads.map((o) => o.mime), ['text/plain', 'image/png']);
    }
    finally {
        f.relay.stop();
    }
});
test('fix10 relay selects more than 32 wanted formats using daemon grouping', async () => {
    const names = ['text/html', ...Array.from({ length: 31 }, (_, i) => `application/x-${i}`), 'image/jpeg', 'image/png', 'text/plain'];
    const f = fixture(false, new PollDiff({ formats: names }));
    mimeRead = () => names;
    const expected = ['text/plain', 'image/jpeg', 'image/png', 'text/html', ...names.slice(1, 29)];
    try {
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.deepEqual(readOrder, expected);
        assert.deepEqual(f.frames[0].params.event.offers.map((o) => o.mime), expected);
        assert.deepEqual(f.frames[0].params.payloads.map((o) => o.mime), expected);
        assert.equal(f.relay.binaryOffers.size, 31);
    }
    finally {
        f.relay.stop();
    }
});
test('fix10 binary cache prune runs when only configured selection changes', async () => {
    const diff = new PollDiff();
    const f = fixture(false, diff);
    mimeRead = () => ['image/png', 'text/html'];
    try {
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'text/html']);
        const key = f.relay.binaryReadOwner;
        diff.formats = ['text/html'];
        await f.poll();
        assert.equal(f.relay.binaryReadOwner, key, 'stable MIME list does not clear the cache');
        assert.deepEqual(contentReads, ['image/png', 'text/html']);
        assert.deepEqual([...f.relay.binaryOffers.keys()], ['text/html']);
        diff.formats = ['image/png', 'text/html'];
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'text/html', 'image/png']);
    }
    finally {
        f.relay.stop();
    }
});
test('fix10 strict refusal without a valid MIME uses sensitive fallback', async () => {
    const invalid = 'image/' + 'x'.repeat(128);
    const diff = new PollDiff({ strict: true, formats: [invalid] });
    const f = fixture(false, diff);
    mimeRead = () => [invalid];
    try {
        assert.deepEqual(diff.strictRefusalMimes([invalid]), []);
        await f.poll();
        assert.equal(f.frames.length, 1);
        const params = f.frames[0].params;
        assert.equal(params.event.sensitive, true);
        assert.deepEqual(params.event.offers, []);
        assert.deepEqual(params.payloads, {});
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
    }
    finally {
        f.relay.stop();
    }
});
test('fix10 relay hash mismatch preserves an equal-size real copy during self-write TTL', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain'];
    text = 'other';
    f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode('paste') }]);
    try {
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain', inline_b64: Buffer.from('other').toString('base64') }]);
        text = 'paste';
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 1, 'the real echo still consumes the one-shot self-write marker');
    }
    finally {
        f.relay.stop();
    }
});
test('fix9 bare St fallback keeps recovering when no charset conversion ran', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', 'text/plain;charset=iso-8859-1'];
    textRead = done => done(null);
    try {
        for (let poll = 0; poll < 5; poll++)
            await f.poll();
        assert.equal(textReads, 5);
        assert.equal(conversions.length, 0);
        textRead = done => done('recovered bare text');
        await f.poll();
        assert.equal(textReads, 6);
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain', inline_b64: Buffer.from('recovered bare text').toString('base64') }]);
    }
    finally {
        f.relay.stop();
    }
});
for (const [charset, value] of [
    ['utf-16', 'a'.repeat(100)], ['utf-32', 'a'.repeat(100)],
    ['utf-16', 'a'.repeat(3)], ['utf-32', 'a'.repeat(3)],
    ['utf-16le', 'aaa😀 suffix'],
]) {
    for (const limited of [false, true]) {
        test(`round2 ordinary ${charset} ${value.length} units survives BOM or surrogate edge, limited=${limited}`, async () => {
            const diff = new PollDiff({ maxBytes: limited ? 100 : 3, formatLimits: limited ? { text: 3 } : {} });
            const f = fixture(false, diff);
            mimeRead = () => [`text/plain;charset=${charset}`];
            const raw = encodedText((/^utf-(16|32)$/.test(charset) ? '\ufeff' : '') + value, charset);
            boundedTransfer = (_t, _m, bound, stream, _c, done) => {
                stream.write(raw.subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(f.frames.length, 1);
                const params = f.frames[0].params;
                if (value.length === 3) {
                    assert.deepEqual(params.payloads, [{ mime: 'text/plain;charset=utf-8', inline_b64: 'YWFh' }]);
                }
                else if (limited) {
                    assert.ok(params.event.offers[0].bytes_hint > 3);
                    assert.deepEqual(params.payloads, []);
                    assert.deepEqual(params.event.truncated, []);
                }
                else {
                    assert.deepEqual(params.event.truncated, ['text/plain;charset=utf-8']);
                }
                assert.equal(textReads, 0);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const recoverLater of [false, true]) {
    test(`round2 failed charset conversion falls back to bare text, recovery=${recoverLater}`, async () => {
        const f = fixture();
        mimeRead = () => ['text/plain', 'text/plain;charset=ascii'];
        boundedTransfer = (_t, _m, _bound, stream, _c, done) => {
            stream.write(new Uint8Array([255]));
            done(null, { ok: true });
        };
        if (recoverLater)
            textRead = done => done(null);
        try {
            if (recoverLater) {
                for (let i = 0; i < 5; i++)
                    await f.poll();
                assert.equal(textReads, 5);
                assert.notEqual(f.relay.exhaustedTextOwner, 0);
                textRead = done => done(text);
            }
            await f.poll();
            assert.equal(textReads, recoverLater ? 6 : 1);
            assert.equal(f.frames.length, 1);
            assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain', inline_b64: Buffer.from(text).toString('base64') }]);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round2 native selection and sensitive keys cap names before sorting or joining', async () => {
    const f = fixture();
    const capped = [PASSWORD_HINT_MIME, 'UTF8_STRING', ...Array.from({ length: 254 }, (_, i) => `application/x-${i}`)];
    nativeMimeTypes = [...capped, 'application/x-tail'];
    mimeRead = () => nativeMimeTypes;
    try {
        ownerChanged();
        assert.equal(f.relay.privacyMemory.copySource.mimes, capped.slice().sort().join('\n'));
        await f.poll();
        assert.equal(f.relay.sensitiveRead.key, capped.join('\n'));
        const frames = f.frames.length;
        nativeMimeTypes = [...capped, 'application/x-other-tail'];
        await f.poll();
        assert.equal(f.frames.length, frames, 'a change outside the cap leaves the sensitive copy key stable');
    }
    finally {
        f.relay.stop();
    }
});
for (const failure of ['transfer', 'watchdog', 'charset', 'unavailable', 'throws']) {
    test(`round4 identity failure never exposes exact parameterized text: ${failure}`, async () => {
        const mime = `text/plain;charset=${failure === 'charset' ? 'unknown-charset' : 'utf-8'};format=flowed`;
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
        const raw = new TextEncoder().encode('private clipboard text');
        let attempts = 0;
        let pollReads = 0;
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
            assert.equal(f.frames[0].params.event.sensitive, true);
            assert.ok(f.relay.sensitiveTextHash);
            mimeRead = () => [mime];
            ownerChanged();
            contentBytes = raw;
            boundedTransfer = failure === 'unavailable' ? null : (_type, _mime, _bound, _stream, _cancel, done) => {
                attempts++;
                pollReads++;
                if (pollReads > 1) {
                    _stream.write(raw);
                    done(null, { ok: true });
                    return;
                }
                if (failure === 'throws')
                    throw new Error('transfer unavailable');
                if (failure !== 'watchdog')
                    done(null, { ok: false });
            };
            for (let poll = 0; poll < 6; poll++) {
                pollReads = 0;
                const pending = f.poll();
                if (failure === 'watchdog')
                    await expireClipboardRead();
                await pending;
                assert.equal(copies(f.frames).length, 1, 'an unavailable identity must never expose the former secret');
            }
            assert.deepEqual(contentReads, [], 'identity failures must never fall back to raw bytes');
            const transient = failure === 'transfer' || failure === 'watchdog';
            assert.equal(attempts, transient ? 6 : failure === 'throws' ? 1 : 0);
            assert.equal(f.relay.binaryOffers.get(mime)?.identityFailed, transient ? undefined : true, 'only failures that cannot recover for this owner stay cached');
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const exactFirst of [false, true]) {
    test(`round4 ordinary text and exact identity caches coexist: exactFirst=${exactFirst}`, async () => {
        const mime = 'text/plain;charset=utf-8;format=flowed';
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
        let raw = new TextEncoder().encode('private clipboard text');
        const calls = [];
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
            calls.push(target);
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            raw = new TextEncoder().encode('new public clipboard text');
            mimeRead = () => exactFirst ? [mime, 'text/plain;charset=utf-8'] : ['text/plain;charset=utf-8', mime];
            ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, 2);
            assert.deepEqual(f.frames[1].params.payloads.map((offer) => offer.mime), exactFirst ? [mime, 'text/plain'] : ['text/plain', mime]);
            assert.equal(calls.length, 4, 'one hinted read, ordinary text, exact identity and exact bytes');
            await f.poll();
            assert.equal(calls.length, 4, 'unchanged polls must reuse both text identities');
            assert.equal(textReads, 0);
            assert.equal(f.frames.length, 2);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round4 spaced plain text hinted identity suppresses an unhinted re-offer', async () => {
    const mime = 'text/plain ; format=flowed';
    const f = fixture(false, new PollDiff({ formats: [mime] }));
    const raw = new TextEncoder().encode('private clipboard text');
    const calls = [];
    mimeRead = () => [mime, PASSWORD_HINT_MIME];
    boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
        calls.push(target);
        stream.write(raw.subarray(0, bound));
        done(null, { ok: true });
    };
    try {
        await f.poll();
        assert.deepEqual(calls, [mime]);
        assert.ok(f.relay.sensitiveTextHash);
        mimeRead = () => [mime];
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1, 'a spaced MIME name must preserve sensitive text identity');
        assert.equal(f.frames[0].params.event.sensitive, true);
        assert.deepEqual(calls, [mime, mime]);
    }
    finally {
        f.relay.stop();
    }
});
for (const droppedText of [false, true]) {
    for (const failedHook of [false, true]) {
        test(`round4 relay stepwise max_bytes restoration never resurrects an image: droppedText=${droppedText}, noSignal=${failedHook}`, async () => {
            const diff = new PollDiff({ maxBytes: 100, formatLimits: droppedText ? { text: 2 } : {} });
            const f = fixture(failedHook, diff);
            mimeRead = () => ['text/plain;charset=utf-8', 'image/png'];
            let image = new Uint8Array(8).fill(1);
            const companion = new TextEncoder().encode(droppedText ? 'companion exceeds its text limit' : 'hi');
            boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
                stream.write((mime === 'image/png' ? image : companion).subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(f.frames.length, 1);
                const payloads = payloadMap(f.frames[0].params.payloads);
                assert.equal(payloads['image/png'], Buffer.from(image).toString('base64'));
                assert.equal(payloads['text/plain'] !== undefined, !droppedText);
                for (let cycle = 0; cycle < 2; cycle++) {
                    for (const maxBytes of [3, 5, 100]) {
                        diff.maxBytes = maxBytes;
                        for (let poll = 0; poll < 2; poll++)
                            await f.poll();
                        assert.equal(f.frames.length, 1, `limit ${maxBytes} must not restore a deleted clip`);
                    }
                }
                image = image.map(byte => byte + 1);
                if (!failedHook)
                    ownerChanged();
                await f.poll();
                assert.equal(f.frames.length, 2, 'new image bytes must still be captured');
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const failure of ['transfer', 'watchdog']) {
    for (const publicText of [false, true]) {
        for (const noSignal of [false, true]) {
            test(`round5 identity retries transient failures: ${failure}, public=${publicText}, noSignal=${noSignal}`, async () => {
                const mime = 'text/plain;charset=utf-8;format=flowed';
                const f = fixture(noSignal, new PollDiff({ formats: ['text/plain', mime] }));
                let raw = new TextEncoder().encode('private clipboard text');
                let failing = false;
                let attempts = 0;
                const calls = [];
                mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
                    calls.push(target);
                    if (failing) {
                        attempts++;
                        if (failure === 'transfer')
                            done(null, { ok: false });
                    }
                    else {
                        stream.write(raw.subarray(0, bound));
                        done(null, { ok: true });
                    }
                };
                try {
                    await f.poll();
                    assert.equal(copies(f.frames).length, 1);
                    mimeRead = () => [mime];
                    if (!noSignal)
                        ownerChanged();
                    failing = true;
                    for (let poll = 0; poll < 3; poll++) {
                        const pending = f.poll();
                        if (failure === 'watchdog')
                            await expireClipboardRead();
                        await pending;
                        assert.equal(copies(f.frames).length, 1);
                    }
                    assert.equal(attempts, 3);
                    assert.deepEqual(contentReads, []);
                    failing = false;
                    if (publicText)
                        raw = new TextEncoder().encode('new public clipboard text');
                    const beforeRecovery = calls.length;
                    await f.poll();
                    assert.equal(calls.length, beforeRecovery + (publicText ? 2 : 1), 'the next poll must retry the identity');
                    assert.equal(copies(f.frames).length, publicText ? 2 : 1, 'a recovered identity must still protect the former secret');
                    if (publicText)
                        assert.deepEqual(copies(f.frames)[1].params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
                    await f.poll();
                    assert.equal(copies(f.frames).length, publicText ? 2 : 1);
                    assert.deepEqual(contentReads, []);
                }
                finally {
                    f.relay.stop();
                }
            });
        }
    }
}
for (const failure of ['transfer', 'watchdog', 'charset', 'unavailable', 'throws']) {
    test(`round5 identity refusal expires with the password hash: ${failure}`, async () => {
        const mime = `text/plain;charset=${failure === 'charset' ? 'unknown-charset' : 'utf-8'};format=flowed`;
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
        const glib = globalThis.__captureShell.GLib;
        const monotonic = glib.get_monotonic_time;
        let now = 1000000;
        glib.get_monotonic_time = () => now;
        const raw = new TextEncoder().encode('private clipboard text');
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        boundedTransfer = (_type, _mime, bound, stream, _cancel, done) => {
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            const memory = f.relay.privacyMemory;
            assert.ok((memory.sensitiveTexts.at(-1)?.hash ?? null));
            mimeRead = () => [mime];
            ownerChanged();
            contentBytes = raw;
            boundedTransfer = failure === 'unavailable' ? null : (_type, _mime, _bound, _stream, _cancel, done) => {
                if (failure === 'throws')
                    throw new Error('transfer unavailable');
                if (failure !== 'watchdog')
                    done(null, { ok: false });
            };
            for (let poll = 0; poll < 3; poll++) {
                const pending = f.poll();
                if (failure === 'watchdog')
                    await expireClipboardRead();
                await pending;
            }
            assert.equal(copies(f.frames).length, 1);
            assert.deepEqual(contentReads, []);
            now = (memory.sensitiveTexts.at(-1)?.expiresAt ?? 0) - 1;
            const beforeExpiry = f.poll();
            if (failure === 'watchdog' && !f.relay.binaryOffers.has(mime))
                await expireClipboardRead();
            await beforeExpiry;
            assert.equal(copies(f.frames).length, 1);
            now++;
            boundedTransfer = failure === 'unavailable' || failure === 'throws' ? null
                : (_type, _mime, bound, stream, _cancel, done) => {
                    stream.write(raw.subarray(0, bound));
                    done(null, { ok: true });
                };
            await f.poll();
            assert.equal((memory.sensitiveTexts.at(-1)?.hash ?? null), null);
            assert.equal(copies(f.frames).length, 2, 'the same owner must be treated normally once the hash expires');
            assert.deepEqual(copies(f.frames)[1].params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
            assert.equal(f.relay.binaryOffers.get(mime)?.identityFailed, undefined);
            await f.poll();
            assert.equal(copies(f.frames).length, 2);
        }
        finally {
            glib.get_monotonic_time = monotonic;
            f.relay.stop();
        }
    });
}
for (const noSignal of [false, true]) {
    test(`round5 relay stepwise format-limit restoration never resurrects an image: noSignal=${noSignal}`, async () => {
        const diff = new PollDiff({ maxBytes: 100 });
        const f = fixture(noSignal, diff);
        mimeRead = () => ['text/plain;charset=utf-8', 'image/png'];
        let image = new Uint8Array(8).fill(1);
        const companion = new TextEncoder().encode('hi');
        boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
            stream.write((mime === 'image/png' ? image : companion).subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {
                'text/plain': Buffer.from(companion).toString('base64'), 'image/png': Buffer.from(image).toString('base64'),
            });
            for (let cycle = 0; cycle < 2; cycle++) {
                for (const limit of [4, 6, undefined]) {
                    diff.formatLimits = limit === undefined ? {} : { image: limit };
                    for (let poll = 0; poll < 2; poll++)
                        await f.poll();
                    assert.equal(f.frames.length, 1, `image limit ${limit} must not restore a deleted clip`);
                }
            }
            image = image.map(byte => byte + 1);
            if (!noSignal)
                ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, 2, 'new image bytes must still be captured');
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const mime of ['text/html ; charset=utf-8', 'text/rtf ; charset=utf-8', 'application/rtf ; charset=utf-8']) {
    test(`round5 spaced rich text relay skips companions of format-limited text: ${mime}`, async () => {
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime], formatLimits: { text: 2 } }));
        const calls = [];
        mimeRead = () => ['text/plain;charset=utf-8', mime];
        boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
            calls.push(target);
            stream.write(new TextEncoder().encode(target.startsWith('text/plain') ? 'long text' : 'rich text').subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.deepEqual(calls, ['text/plain;charset=utf-8']);
            assert.equal(f.frames.length, 1);
            assert.deepEqual(payloadMap(f.frames[0].params.payloads), {});
            await f.poll();
            assert.equal(f.frames.length, 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const noSignal of [false, true]) {
    for (const recovery of ['identity', 'expiry', 'control']) {
        test(`round6 item1 raw read retains retries after ${recovery}: noSignal=${noSignal}`, async () => {
            const mime = 'text/plain;charset=utf-8;format=flowed';
            const f = fixture(noSignal, new PollDiff({ formats: ['text/plain', mime] }));
            const glib = globalThis.__captureShell.GLib;
            const monotonic = glib.get_monotonic_time;
            let now = 1000000;
            glib.get_monotonic_time = () => now;
            const raw = new TextEncoder().encode('new public clipboard text');
            const calls = [];
            try {
                if (recovery !== 'control') {
                    mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
                        stream.write(new TextEncoder().encode('private clipboard text').subarray(0, bound));
                        done(null, { ok: true });
                    };
                    await f.poll();
                }
                const before = copies(f.frames).length;
                mimeRead = () => [mime];
                if (!noSignal)
                    ownerChanged();
                if (recovery !== 'control') {
                    boundedTransfer = (_type, _target, _bound, _stream, _cancel, done) => {
                        calls.push('identity:fail');
                        done(null, { ok: false });
                    };
                    for (let poll = 0; poll < 4; poll++)
                        await f.poll();
                    assert.equal(copies(f.frames).length, before, 'failed identities must never produce a report');
                    assert.equal(calls.length, 4);
                }
                if (recovery === 'expiry')
                    now = (f.relay.privacyMemory.sensitiveTexts.at(-1)?.expiresAt ?? 0);
                let identityNext = recovery === 'identity';
                let failRaw = true;
                boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
                    if (identityNext) {
                        calls.push('identity:ok');
                        identityNext = false;
                    }
                    else {
                        calls.push(failRaw ? 'raw:fail' : 'raw:ok');
                        if (failRaw) {
                            failRaw = false;
                            done(null, { ok: false });
                            return;
                        }
                    }
                    stream.write(raw.subarray(0, bound));
                    done(null, { ok: true });
                };
                await f.poll();
                assert.equal(copies(f.frames).length, before, 'a failed raw read must retry before any metadata-only report');
                if (noSignal && recovery === 'identity')
                    identityNext = true;
                await f.poll();
                assert.equal(copies(f.frames).length, before + 1);
                assert.deepEqual(copies(f.frames)[before].params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
                for (let poll = 0; poll < 3; poll++) {
                    if (noSignal && recovery === 'identity')
                        identityNext = true;
                    await f.poll();
                }
                assert.equal(copies(f.frames).length, before + 1, 'capture the bytes exactly once');
                assert.deepEqual(calls.filter(call => call.startsWith('raw:')).slice(0, 2), ['raw:fail', 'raw:ok']);
                assert.deepEqual(contentReads, []);
            }
            finally {
                glib.get_monotonic_time = monotonic;
                f.relay.stop();
            }
        });
    }
}
for (const row of [8, 9, 10]) {
    for (const noSignal of [false, true]) {
        test(`round6 item2 relay captures new same-length text at a limit change: row=${row}, noSignal=${noSignal}`, async () => {
            const diff = new PollDiff({ maxBytes: 100 });
            const f = fixture(noSignal, diff);
            let companion = 'hi';
            mimeRead = () => ['text/plain;charset=utf-8', 'image/png'];
            boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
                stream.write((mime === 'image/png' ? new Uint8Array(8).fill(1) : new TextEncoder().encode(companion)).subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(f.frames.length, 1);
                for (const limit of row === 8 ? [4] : [4, 6]) {
                    if ((row !== 10 || limit === 6) && companion === 'hi') {
                        companion = 'yo';
                        if (!noSignal)
                            ownerChanged();
                    }
                    diff.formatLimits = { image: limit };
                    for (let poll = 0; poll < 2; poll++)
                        await f.poll();
                    assert.equal(f.frames.length, companion === 'yo' ? 2 : 1);
                }
                assert.deepEqual(payloadMap(f.frames[1].params.payloads), { 'text/plain': Buffer.from('yo').toString('base64') });
                await f.poll();
                assert.equal(f.frames.length, 2);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const companion of ['image/png', 'text/html']) {
    test(`round7 item1 strict Latin-1 text survives a ${companion} companion`, async () => {
        const f = fixture(false, new PollDiff({ strict: true }));
        const target = 'text/plain;charset=iso-8859-1';
        const reads = [];
        mimeRead = () => [companion, target];
        boundedTransfer = (_type, mime, _bound, stream, _cancel, done) => {
            reads.push(mime);
            stream.write(Buffer.from('café', 'latin1'));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.equal(f.frames.length, 1);
            const params = f.frames[0].params;
            assert.deepEqual(params.payloads, [{ mime: 'text/plain;charset=utf-8', inline_b64: Buffer.from('café').toString('base64') }]);
            assert.deepEqual(params.event.offers, [{ mime: 'text/plain;charset=utf-8', bytes_hint: 5 }]);
            assert.deepEqual(reads, [target]);
            assert.deepEqual(contentReads, []);
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.deepEqual(reads, [target]);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const target of ['text/x-unknown', 'text/plain;charset=unknown-charset', 'text/plain;format=flowed']) {
    test(`round7 item1 strict unknown text stays refused: ${target}`, async () => {
        const f = fixture(false, new PollDiff({ strict: true }));
        mimeRead = () => [target, 'image/png'];
        try {
            await f.poll();
            assert.equal(f.frames.length, 1);
            const params = f.frames[0].params;
            assert.equal(params.event.sensitive, false);
            assert.deepEqual(params.event.offers, [{ mime: 'image/png', bytes_hint: null }]);
            assert.deepEqual(payloadMap(params.payloads), {});
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round7 item1 strict normalized text still honors a password hint beyond the capture cap', async () => {
    const f = fixture(false, new PollDiff({ strict: true }));
    mimeRead = () => ['image/png', 'text/plain;charset=iso-8859-1',
        ...Array.from({ length: 255 }, (_, index) => `application/x-${index}`), PASSWORD_HINT_MIME];
    try {
        await f.poll();
        assert.equal(f.frames.length, 1);
        const params = f.frames[0].params;
        assert.equal(params.event.sensitive, true);
        assert.deepEqual(params.event.offers, []);
        assert.deepEqual(payloadMap(params.payloads), {});
        assert.deepEqual(contentReads, []);
    }
    finally {
        f.relay.stop();
    }
});
for (const bounded of [false, true]) {
    for (const pictureFailure of ['failure', 'stall']) {
        test(`round7 item2 parameterized Office text skips a ${pictureFailure} picture, bounded=${bounded}`, async () => {
            const target = 'text/plain;format=flowed';
            const diff = new PollDiff({ formats: [target, 'image/png'] });
            const f = fixture(false, diff);
            const raw = new TextEncoder().encode('Office text');
            const reads = [];
            mimeRead = () => ['image/png', target, 'application/x-openoffice-objectdescriptor-xml'];
            contentRead = (mime, done) => {
                reads.push(mime);
                if (mime === target)
                    done({ get_data: () => raw });
                else if (pictureFailure === 'failure')
                    done(null);
            };
            if (bounded)
                boundedTransfer = (_type, mime, _bound, stream, _cancel, done) => {
                    reads.push(mime);
                    if (mime === target) {
                        stream.write(raw);
                        done(null, { ok: true });
                    }
                    else if (pictureFailure === 'failure')
                        done(null, { ok: false });
                };
            try {
                for (let poll = 0; poll < 2; poll++) {
                    let settled = false;
                    const pending = f.poll().then(() => { settled = true; });
                    for (let tick = 0; tick < 30 && !settled; tick++)
                        await Promise.resolve();
                    const stalled = !settled;
                    if (stalled)
                        await expireClipboardRead();
                    await pending;
                    assert.equal(stalled, false, 'discarded pictures must not hold back the text');
                    assert.equal(f.frames.length, 1, 'text is delivered on the first poll without duplicates');
                    const params = f.frames[0].params;
                    assert.deepEqual(params.payloads, [{ mime: target, inline_b64: Buffer.from(raw).toString('base64') }]);
                    assert.equal(params.event.offers.some((offer) => offer.mime.startsWith('image/')), false);
                    assert.deepEqual(reads, [target], 'cached text must also decide picture policy before any image read');
                }
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const charset of ['US-ASCII', 'UTF-16LE']) {
    for (const release of ['expiry', 'owner']) {
        test(`round6 item3 deterministic identity conversion refusal is cached: charset=${charset}, release=${release}`, async () => {
            const mime = `text/plain;charset=${charset};format=flowed`;
            const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
            const glib = globalThis.__captureShell.GLib;
            const monotonic = glib.get_monotonic_time;
            let now = 1000000;
            glib.get_monotonic_time = () => now;
            let raw = new TextEncoder().encode('private clipboard text');
            let calls = 0;
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
                calls++;
                stream.write(raw.subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                mimeRead = () => [mime];
                ownerChanged();
                raw = new Uint8Array([0xff]);
                calls = 0;
                for (let poll = 0; poll < 3; poll++)
                    await f.poll();
                assert.equal(calls, 3);
                assert.equal(conversions.length, 3);
                now = (f.relay.privacyMemory.sensitiveTexts.at(-1)?.expiresAt ?? 0) - 1;
                for (let poll = 0; poll < 4; poll++)
                    await f.poll();
                assert.equal(calls, 3, 'a deterministic conversion failure must not transfer again for this owner');
                assert.equal(f.relay.binaryOffers.get(mime)?.identityFailed, true);
                assert.equal(f.relay.binaryOffers.get(mime)?.retryable, false);
                assert.equal(copies(f.frames).length, 1);
                assert.deepEqual(contentReads, []);
                if (release === 'expiry')
                    now++;
                else {
                    raw = charset === 'US-ASCII' ? new TextEncoder().encode('public text') : new Uint8Array(Buffer.from('public text', 'utf16le'));
                    ownerChanged();
                }
                await f.poll();
                assert.equal(copies(f.frames).length, 2);
                assert.deepEqual(copies(f.frames)[1].params.payloads, [{ mime, inline_b64: Buffer.from(raw).toString('base64') }]);
                assert.equal(f.relay.binaryOffers.get(mime)?.identityFailed, undefined);
                assert.equal(calls, release === 'expiry' ? 4 : 5);
                assert.equal(conversions.length, release === 'expiry' ? 3 : 4);
                await f.poll();
                assert.equal(copies(f.frames).length, 2);
            }
            finally {
                glib.get_monotonic_time = monotonic;
                f.relay.stop();
            }
        });
    }
}
for (const strict of [false, true]) {
    for (const unsupported of ['shift_jis', 'gb2312']) {
        test(`round8 supported text after ${unsupported} is captured: strict=${strict}`, async () => {
            const f = fixture(false, new PollDiff({ strict }));
            const target = 'text/plain;charset=iso-8859-1';
            const image = new Uint8Array([1, 2]);
            const reads = [];
            mimeRead = () => [`text/plain;charset=${unsupported}`, target, ...(unsupported === 'gb2312' ? ['image/png'] : [])];
            boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
                reads.push(mime);
                stream.write((mime === 'image/png' ? image : Buffer.from('café', 'latin1')).subarray(0, bound));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(f.frames.length, 1, 'supported text must be delivered on the first poll');
                const payloads = [{ mime: 'text/plain;charset=utf-8', inline_b64: Buffer.from('café').toString('base64') }];
                if (!strict && unsupported === 'gb2312')
                    payloads.push({ mime: 'image/png', inline_b64: Buffer.from(image).toString('base64') });
                assert.deepEqual(f.frames[0].params.payloads, payloads);
                assert.deepEqual(reads, [target, ...(!strict && unsupported === 'gb2312' ? ['image/png'] : [])]);
                assert.deepEqual(conversions, ['iso-8859-1']);
                assert.equal(textReads, 0);
                assert.deepEqual(contentReads, []);
                await f.poll();
                assert.equal(f.frames.length, 1, 'cached text must not produce another report');
                assert.equal(reads.filter(mime => mime === target).length, 1);
            }
            finally {
                f.relay.stop();
            }
        });
    }
    test(`round8 unsupported charset alone stays uncaptured: strict=${strict}`, async () => {
        const f = fixture(false, new PollDiff({ strict }));
        mimeRead = () => ['text/plain;charset=shift_jis'];
        const reads = [];
        boundedTransfer = (_type, mime) => { reads.push(mime); };
        try {
            for (let poll = 0; poll < 4; poll++)
                await f.poll();
            assert.deepEqual(f.frames, []);
            assert.deepEqual(reads, []);
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.deepEqual(conversions, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const unsupported of ['shift_jis', 'gb2312']) {
    test(`round8 sensitive identity skips ${unsupported} before supported text`, async () => {
        const f = fixture();
        const target = 'text/plain;charset=iso-8859-1';
        const reads = [];
        let hinted = true;
        let raw = Buffer.from('café', 'latin1');
        mimeRead = () => [`text/plain;charset=${unsupported}`, target, ...(hinted ? [PASSWORD_HINT_MIME] : [])];
        boundedTransfer = (_type, mime, bound, stream, _cancel, done) => {
            reads.push(mime);
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await f.poll();
            assert.deepEqual(reads, [target], 'hash the supported representation of the hinted text');
            assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update('café').digest('hex'));
            assert.equal(copies(f.frames).length, 1);
            assert.equal(copies(f.frames)[0].params.event.sensitive, true);
            hinted = false;
            ownerChanged();
            await f.poll();
            assert.deepEqual(reads, [target, target], 'the ordinary identity uses the same supported target');
            assert.equal(copies(f.frames).length, 1, 'removing the hint must not expose the secret');
            raw = Buffer.from('public café', 'latin1');
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 2);
            assert.deepEqual(copies(f.frames)[1].params.payloads, [{ mime: 'text/plain;charset=utf-8', inline_b64: Buffer.from('public café').toString('base64') }]);
            assert.equal(textReads, 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round8 St fallback cache ignores unsupported charset target order', async () => {
    const f = fixture();
    let reordered = false;
    mimeRead = () => [...(reordered ? ['text/plain;charset=shift_jis'] : []), 'text/plain', 'text/plain;charset=gb2312'];
    text = 'bare fallback';
    try {
        await f.poll();
        assert.equal(f.frames.length, 1);
        assert.equal(textReads, 1);
        reordered = true;
        await f.poll();
        assert.equal(textReads, 1, 'an unsupported target must not change the cached St read key');
        assert.equal(f.frames.length, 1);
        assert.deepEqual(f.frames[0].params.payloads, [{ mime: 'text/plain', inline_b64: Buffer.from(text).toString('base64') }]);
    }
    finally {
        f.relay.stop();
    }
});
test('t24 item1 unanswered config stays closed and logs once', async () => {
    const ipc = new IpcClient();
    ipc.request = async () => await new Promise(() => { });
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    try {
        void ipc.refreshConfig();
        const deadline = [...timers].find(([, timer]) => timer.ms === 3000);
        timers.delete(deadline[0]);
        deadline[1].fn();
        assert.equal(ipc.captureReady, false);
        assert.equal(warnings.length, 1);
        assert.match(warnings[0], /config.*capture.*off/i);
        assert.equal([...timers.values()].filter(timer => timer.ms === 3000).length, 0);
        ipc.closeSocket();
        void ipc.refreshConfig();
        const retry = [...timers].find(([, timer]) => timer.ms === 3000);
        timers.delete(retry[0]);
        retry[1].fn();
        assert.equal(warnings.length, 1, 'reconnects must not repeat the same unanswered-config warning');
    }
    finally {
        ipc.disable();
        console.warn = warn;
    }
});
test('t24 item3 lifting the no-signal block refreshes focus history', async () => {
    const diff = new PollDiff();
    const f = fixture(true, diff);
    try {
        focusWindow = { get_gtk_application_id: () => 'old-allowed' };
        await f.poll();
        diff.denylist = ['secret-app'];
        focusWindow = { get_gtk_application_id: () => 'secret-app' };
        await f.poll();
        diff.denylist = [];
        text = 'copy after settings changed';
        await f.poll();
        const event = f.frames.at(-1).params.event;
        assert.deepEqual(event.source_apps, ['secret-app']);
        focusWindow = { get_title: () => POPUP_TITLE };
        text = 'copy while popup focused';
        await f.poll();
        assert.equal(f.frames.at(-1).params.event.source_app, 'secret-app');
    }
    finally {
        f.relay.stop();
    }
});
test('t24 item5 stopping during MIME discovery remembers the password copy', async () => {
    const f = fixture();
    const memory = f.relay.privacyMemory;
    let release = () => { };
    mimeRead = () => new Promise(resolve => { release = resolve; });
    nativeMimeTypes = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
    ownerChanged();
    const pending = f.poll();
    f.relay.stop();
    release(['text/plain;charset=utf-8', PASSWORD_HINT_MIME]);
    await pending;
    mimeRead = () => ['text/plain;charset=utf-8'];
    nativeMimeTypes = mimeRead();
    const ipc = f.relay.ipc;
    const restarted = new CaptureRelay(ipc, new PollDiff(), 500, memory);
    try {
        restarted.start();
        await restarted.pollOnce();
        assert.equal(f.frames.length, 0, 'a cancelled MIME observation stays unreported after an unhinted restart');
    }
    finally {
        restarted.stop();
    }
});
for (const mode of ['unsupported-hint', 'unsupported-reoffer', 'failed-text', 'failed-exact', 'html-only']) {
    test(`t24 item6 uncertain password identity blocks every companion: ${mode}`, async () => {
        const exact = 'text/plain;charset=unknown-charset;format=flowed';
        const f = fixture(false, new PollDiff({ formats: ['text/plain', exact, 'text/html', 'text/rtf'] }));
        try {
            mimeRead = () => [mode === 'unsupported-hint' ? 'text/plain;charset=unknown-charset' : 'text/plain;charset=utf-8',
                ...(mode === 'unsupported-hint' ? ['text/html', 'text/rtf'] : []), PASSWORD_HINT_MIME];
            text = 'private text';
            await f.poll();
            const before = copies(f.frames).length;
            mimeRead = () => [...(mode === 'html-only' ? [] : [mode === 'failed-exact' ? exact
                        : mode.startsWith('unsupported') ? 'text/plain;charset=unknown-charset' : 'text/plain;charset=utf-8']), 'text/html', 'text/rtf'];
            ownerChanged();
            boundedTransfer = (_type, _target, _bound, _stream, _cancel, done) => done(null, { ok: false });
            textRead = done => done(null);
            for (let poll = 0; poll < 6; poll++)
                await f.poll();
            assert.equal(copies(f.frames).length, before, 'unidentified text cannot expose rich text or metadata');
            assert.deepEqual(contentReads, [], 'companions must not even be read');
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t24 item6 unidentified password refusal expires after one hour', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        mimeRead = () => ['text/plain;charset=unsupported', 'text/html', PASSWORD_HINT_MIME];
        await f.poll();
        mimeRead = () => ['text/plain;charset=unsupported', 'text/html'];
        ownerChanged();
        now += 3600 * 1000000 - 1;
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.deepEqual(contentReads, []);
        now++;
        await f.poll();
        assert.equal(copies(f.frames).length, 2);
        assert.deepEqual(contentReads, ['text/html']);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        f.relay.stop();
    }
});
test('t24 item8 exact text identities have separate cache slots', async () => {
    const names = ['text/plain;charset=iso-8859-1;format=flowed', 'text/plain;charset=iso-8859-1;format=fixed'];
    const f = fixture(false, new PollDiff({ maxBytes: 64, formatLimits: { text: 4 }, formats: ['text/plain', ...names] }));
    const identities = [];
    const raw = [];
    boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
        if (bound === 5) {
            raw.push(target);
            done(null, { ok: false });
            return;
        }
        identities.push(target);
        stream.write(new TextEncoder().encode(target.includes('utf-8') ? 'private text' : 'public text'));
        done(null, { ok: true });
    };
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        await f.poll();
        mimeRead = () => names;
        ownerChanged();
        await f.poll();
        await f.poll();
        assert.deepEqual(identities, ['text/plain;charset=utf-8', ...names], 'each identity is read once while both raw formats retry');
        assert.deepEqual(raw, [...names, ...names]);
    }
    finally {
        f.relay.stop();
    }
});
test('t24 item8 deterministic identity refusal stays cached without owner signals', async () => {
    const mime = 'text/plain;charset=US-ASCII;format=flowed';
    const f = fixture(true, new PollDiff({ formats: ['text/plain', mime, 'text/html'] }));
    let raw = new TextEncoder().encode('private');
    let calls = 0;
    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
        calls++;
        stream.write(raw.subarray(0, bound));
        done(null, { ok: true });
    };
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        await f.poll();
        mimeRead = () => [mime, 'text/html'];
        raw = new Uint8Array([0xff]);
        calls = 0;
        for (let poll = 0; poll < 10; poll++)
            await f.poll();
        assert.equal(calls, 3, 'a refused identity gets three bounded attempts for the same MIME list');
        assert.equal(conversions.length, 3);
        assert.equal(copies(f.frames).length, 1);
        mimeRead = () => [mime, 'text/html', 'application/new-owner'];
        await f.poll();
        assert.equal(calls, 4, 'changed MIME names invalidate the refusal');
    }
    finally {
        f.relay.stop();
    }
});
test('t24 item8 identity retries do not prolong exhausted raw transfers', async () => {
    const first = 'text/plain;charset=utf-8;format=flowed';
    const second = 'text/plain;charset=utf-8;format=fixed';
    const f = fixture(false, new PollDiff({ formats: ['text/plain', first, second] }));
    let phase = 'hint';
    let firstReads = 0;
    let secondReads = 0;
    boundedTransfer = (_type, target, _bound, stream, _cancel, done) => {
        if (phase === 'hint') {
            stream.write(new TextEncoder().encode('private'));
            done(null, { ok: true });
            return;
        }
        const count = target === first ? ++firstReads : ++secondReads;
        if (count === 1) {
            stream.write(new TextEncoder().encode('public'));
            done(null, { ok: true });
        }
        else
            done(null, { ok: false });
    };
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        await f.poll();
        phase = 'ordinary';
        mimeRead = () => [first, second];
        ownerChanged();
        for (let poll = 0; poll < 8; poll++)
            await f.poll();
        assert.equal(secondReads, 4, 'one identity read plus exactly three raw attempts, even if another identity starts failing later');
        assert.equal(f.frames.length, 2, 'known public identities may finish with metadata after raw exhaustion');
    }
    finally {
        f.relay.stop();
    }
});
for (const [charset, supported] of [
    ['WINDOWS1252', false], ['WINDOWS_1252', false], ['ISO_8859_1', false], ['IBM-819', false], ['L9', false],
    ['ARMSCII-8', true], ['GEORGIAN-ACADEMY', true], ['HP-ROMAN8', true], ['ISO-IR-203', true],
]) {
    test(`t24 item9 exact converter label: ${charset}`, async () => {
        const f = fixture();
        let reads = 0;
        boundedTransfer = (_type, _target, _bound, stream, _cancel, done) => {
            reads++;
            stream.write(new Uint8Array([0x41]));
            done(null, { ok: true });
        };
        mimeRead = () => [`text/plain;charset=${charset}`, PASSWORD_HINT_MIME];
        try {
            await f.poll();
            assert.equal(reads, supported ? 1 : 0, 'only a converter-supported label may transfer bytes');
            assert.equal(f.relay.sensitiveTextHash !== null, supported);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t24 item9 GLib conversion mock rejects a lone low surrogate', () => {
    assert.throws(() => globalThis.__captureShell.GLib.convert(new Uint8Array([0, 0xdc]), 'UTF-8', 'UTF-16LE'));
});
for (const invalid of [false, true]) {
    test(`t24 item9 enable wiring retains live password memory across restart, invalid=${invalid}`, async () => {
        const f = await extensionFixture();
        const { extension, relays } = f;
        extension.enable();
        relays[0].ipc.onConfig({ privacy: { denylist: [] } });
        focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
        let raw = invalid ? new Uint8Array([0, 0xdc]) : encodedText('private café', 'utf-16le');
        mimeRead = () => ['text/plain;charset=utf-16le', 'text/html', PASSWORD_HINT_MIME];
        boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
            stream.write(raw.subarray(0, bound));
            done(null, { ok: true });
        };
        try {
            await relays[0].pollOnce();
            if (invalid)
                assert.equal((relays[0].privacyMemory.sensitiveTexts.at(-1)?.hash ?? null), null);
            else
                assert.ok((relays[0].privacyMemory.sensitiveTexts.at(-1)?.hash ?? null));
            const before = f.frames.length;
            extension.disable();
            mimeRead = () => [invalid ? 'text/plain;charset=utf-16le' : 'text/plain;charset=utf-8', 'text/html'];
            raw = new TextEncoder().encode('private café');
            nativeMimeTypes = mimeRead();
            extension.enable();
            relays[1].ipc.onConfig({ privacy: { denylist: [] } });
            for (let poll = 0; poll < 5; poll++)
                await relays[1].pollOnce();
            assert.equal(f.frames.length, before, 'a manager re-offer stays private across actual enable cycles');
            assert.deepEqual(contentReads, []);
        }
        finally {
            extension.disable();
        }
    });
}
test('t24 item9 every accepted label opens in the native converter and agrees with MIME negotiation', () => {
    for (const label of supportedTextCharsets) {
        assert.doesNotThrow(() => globalThis.__captureShell.GLib.convert(encodedText('A', label), 'UTF-8', label), label);
        assert.ok(textCharacterWidth(label));
        assert.equal(CHARSET_TEXT_MIME.test(`text/plain;charset="${label}"`), true, label);
    }
});
test('t24 item6 an unread second hinted copy cannot reuse the first password identity', async () => {
    const f = fixture(true);
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        text = 'first private text';
        await f.poll();
        textRead = done => done(null);
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        text = 'second private text';
        textRead = done => done(text);
        for (let poll = 0; poll < 5; poll++)
            await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.deepEqual(contentReads, []);
    }
    finally {
        f.relay.stop();
    }
});
for (const kind of ['empty', 'no-text', 'unrelated', 'same-shape']) {
    test(`round1 D1 unidentified hinted copy: ${kind}`, async () => {
        const f = fixture();
        const warn = console.warn;
        const warnings = [];
        console.warn = message => warnings.push(String(message));
        try {
            mimeRead = () => [...(kind === 'no-text' ? [] : ['text/plain;charset=utf-8']), 'text/html', PASSWORD_HINT_MIME];
            text = kind === 'empty' ? '' : 'secret';
            if (kind === 'unrelated' || kind === 'same-shape')
                textRead = done => done(null);
            await f.poll();
            await f.poll();
            // Markup alone arms too: it can carry the password with no text to identify.
            assert.equal(warnings.filter(m => m.includes('unidentified password refusal armed')).length, 1);
            textRead = done => done('public copy');
            mimeRead = () => kind === 'unrelated' ? ['text/plain'] : ['text/html', 'text/plain;charset=utf-8'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
        }
        finally {
            console.warn = warn;
            f.relay.stop();
        }
    });
}
test('round1 D1 normalized MIME lists and one expiry warning', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    const warn = console.warn;
    const warnings = [];
    glib.get_monotonic_time = () => now;
    console.warn = m => warnings.push(String(m));
    try {
        mimeRead = () => ['text/plain;charset=unsupported', 'text/html', PASSWORD_HINT_MIME];
        await f.poll();
        now += 100;
        await f.poll();
        mimeRead = () => ['text/html', ' TEXT/PLAIN ; charset = "unsupported" '];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        assert.deepEqual(contentReads, []);
        now = 3600 * 1000000 + 1000000;
        await f.poll();
        await f.poll();
        assert.equal(warnings.filter(m => m.includes('unidentified password refusal armed')).length, 1);
        assert.equal(warnings.filter(m => m.includes('unidentified password refusal lifted')).length, 1);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        console.warn = warn;
        f.relay.stop();
    }
});
for (const mime of ['image/png', 'text/uri-list', 'text/html', 'application/rtf']) {
    test(`round1 D2 live password hash with ${mime} only`, async () => {
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            text = 'private text';
            await f.poll();
            mimeRead = () => [mime];
            ownerChanged();
            await f.poll();
            const markup = mime === 'text/html' || mime === 'application/rtf';
            assert.equal(copies(f.frames).length, markup ? 1 : 2);
            assert.deepEqual(contentReads, markup ? [] : [mime]);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const kind of ['error', 'invalid', 'missing-privacy']) {
    test(`round1 D5 ${kind} config stays closed and retries with backoff`, async () => {
        fixture().relay.stop();
        const ipc = new IpcClient();
        ipc.relay.state = 'Ready';
        let requests = 0;
        let applied = 0;
        ipc.request = async () => {
            requests++;
            if (requests > 2)
                return { privacy: { denylist: [] } };
            if (kind === 'error')
                throw new Error('daemon error');
            return kind === 'invalid' ? { privacy: { denylist: [42] } } : {};
        };
        ipc.onConfig = () => { applied++; };
        const warn = console.warn;
        const warnings = [];
        console.warn = m => warnings.push(String(m));
        try {
            await ipc.refreshConfig();
            assert.equal(ipc.captureReady, false);
            assert.equal(applied, 0);
            assert.match(warnings[0], kind === 'error' ? /config.*error/ : /config.*invalid/);
            for (const [low, high] of [[800, 1200], [1600, 2400]]) {
                const retry = [...timers].find(([, t]) => t.ms >= low && t.ms <= high);
                assert.ok(retry, 'config failures must retry using reconnect backoff');
                timers.delete(retry[0]);
                retry[1].fn();
                for (let i = 0; i < 6; i++)
                    await Promise.resolve();
            }
            assert.equal(requests, 3);
            assert.equal(ipc.captureReady, true);
            assert.equal(applied, 1);
        }
        finally {
            ipc.disable();
            console.warn = warn;
        }
    });
}
test('round1 D5 later settings failure leaves applied denylist ready', async () => {
    const f = await extensionFixture();
    f.extension.enable();
    const ipc = f.relays[0].ipc;
    f.extension.hotkeys.registerPopup = () => { throw new Error('hotkey registration failed'); };
    try {
        ipc.captureReady = false;
        assert.throws(() => ipc.onConfig({ privacy: { denylist: ['daemon-private'] } }));
        assert.deepEqual(f.relays[0].diff.denylist, ['daemon-private', 'private-editor']);
        assert.equal(ipc.captureReady, true, 'capture must open after the denylist was applied');
    }
    finally {
        f.extension.disable();
    }
});
test('round1 D6 popup focused when the no-signal denylist block lifts', async () => {
    const diff = new PollDiff();
    const f = fixture(true, diff);
    try {
        focusWindow = { get_gtk_application_id: () => 'stale-editor' };
        await f.poll();
        diff.denylist = ['private-editor'];
        focusWindow = { get_gtk_application_id: () => 'private-editor' };
        await f.poll();
        focusWindow = { get_title: () => POPUP_TITLE };
        diff.denylist = [];
        text = 'clipboard after blocked interval';
        await f.poll();
        const event = f.frames.at(-1).params.event;
        assert.equal(event.source_app, null);
        assert.deepEqual(event.source_apps ?? [], [], 'stale focus cannot attribute a copy when the popup is focused at lift');
    }
    finally {
        f.relay.stop();
    }
});
test('round1 D6 actual enable wiring stays closed until privacy config is applied', async () => {
    const f = await extensionFixture();
    f.extension.enable();
    try {
        const ipc = f.relays[0].ipc;
        assert.equal(ipc.captureReady, false);
        focusWindow = { get_gtk_application_id: () => 'allowed-editor' };
        await f.relays[0].pollOnce();
        assert.equal(f.frames.length, 0);
        assert.equal(textReads, 0);
        assert.deepEqual(contentReads, []);
        ipc.onConfig({ privacy: { denylist: [] } });
        await f.relays[0].pollOnce();
        assert.equal(f.frames.length, 1);
    }
    finally {
        f.extension.disable();
    }
});
for (const label of ['"ISO - 8859 - 1"', 'ISO - 8859 - 1']) {
    test(`round1 D6 spaced charset label ${label}`, async () => {
        const f = fixture();
        const target = `text/plain;charset=${label}`;
        boundedTransfer = (_t, _m, _bound, stream, _c, done) => {
            stream.write(Buffer.from('café', 'latin1'));
            done(null, { ok: true });
        };
        try {
            mimeRead = () => [target, PASSWORD_HINT_MIME];
            await f.poll();
            assert.equal(f.relay.sensitiveTextHash, createHash('sha256').update('café').digest('hex'));
            mimeRead = () => [target];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const label of ['CP874', 'invalid-round1-charset']) {
    test(`round1 D7 probe ${label} once for bounded text`, async () => {
        const f = fixture();
        charsetProbes = [];
        const target = `text/plain;charset=${label}`;
        let reads = 0;
        boundedTransfer = (_t, _m, _bound, stream, _c, done) => {
            reads++;
            stream.write(new Uint8Array([0x41]));
            done(null, { ok: true });
        };
        try {
            mimeRead = () => [target, PASSWORD_HINT_MIME];
            await f.poll();
            await f.poll();
            assert.equal(reads, label === 'CP874' ? 1 : 0);
            assert.equal(textCharacterWidth(label), label === 'CP874' ? 1 : null);
            assert.deepEqual(charsetProbes, [label.toUpperCase()]);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round1 D7 probe cache is bounded and labels cannot request converter options', () => {
    charsetProbes = [];
    for (let index = 0; index < 65; index++)
        assert.equal(textCharacterWidth(`round1-invalid-${index}`), null);
    assert.equal(textCharacterWidth('round1-invalid-0'), null);
    assert.equal(charsetProbes.length, 66, 'the oldest answer must be evicted at 64');
    const before = charsetProbes.length;
    for (const label of ['UTF-8//IGNORE', 'A;B', 'A\nB', 'a'.repeat(129)])
        assert.equal(textCharacterWidth(label), null);
    assert.equal(charsetProbes.length, before, 'invalid syntax must never reach the native converter');
});
for (const state of ['daemon-down', 'paused', 'config-pending']) {
    test(`round1 F2 ordinary copies do no reads or hashing while ${state}`, async () => {
        const f = fixture();
        const ipc = f.relay.ipc;
        const glib = globalThis.__captureShell.GLib;
        const checksum = glib.compute_checksum_for_bytes;
        let hashes = 0;
        let transfers = 0;
        glib.compute_checksum_for_bytes = (...args) => { hashes++; return checksum(...args); };
        boundedTransfer = (_t, _m, _bound, stream, _c, done) => {
            transfers++;
            stream.write(new Uint8Array([0x41]));
            done(null, { ok: true });
        };
        mimeRead = () => ['text/plain', 'image/png'];
        if (state === 'daemon-down')
            f.connection.state = 'Degraded';
        if (state === 'paused')
            f.connection.capturePaused = true;
        if (state === 'config-pending')
            ipc.captureReady = false;
        try {
            for (let poll = 0; poll < 6; poll++)
                await f.poll();
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.equal(transfers, 0);
            assert.equal(hashes, 0);
            assert.equal(f.frames.length, 0);
            f.connection.state = 'Ready';
            f.connection.recordSuccess();
            ipc.captureReady = true;
            await f.poll();
            assert.equal(f.frames.length, 1);
            assert.deepEqual(flags(f.frames), [true], 'the pending initial observation must survive the closed gate');
        }
        finally {
            glib.compute_checksum_for_bytes = checksum;
            f.relay.stop();
        }
    });
}
test('round1 D1 unidentified memory re-arms after identity recovery without signals', async () => {
    const f = fixture(true);
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        textRead = done => done('first recovered secret');
        await f.poll();
        textRead = done => done(null);
        await f.poll();
        const before = copies(f.frames).length;
        textRead = done => done('second unread secret');
        mimeRead = () => ['text/plain;charset=utf-8'];
        await f.poll();
        assert.equal(copies(f.frames).length, before, 'a later unread hinted copy needs its own refusal after recovery');
    }
    finally {
        f.relay.stop();
    }
});
test('round1 D1 cancelled discovery without owner signals refuses text until expiry', async () => {
    const f = fixture(true);
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    const memory = f.relay.privacyMemory;
    mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
    await f.poll();
    const before = copies(f.frames).length;
    text = 'pending password';
    let release = () => { };
    mimeRead = () => new Promise(resolve => { release = resolve; });
    const pending = f.poll();
    f.relay.stop();
    release(['text/plain;charset=utf-8', PASSWORD_HINT_MIME]);
    await pending;
    mimeRead = () => ['text/plain;charset=utf-8'];
    nativeMimeTypes = mimeRead();
    const next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, memory);
    try {
        next.start();
        await next.pollOnce();
        assert.equal(copies(f.frames).length, before, 'cancelling discovery must not expose the pending clipboard after restart');
        now += 3600 * 1000000;
        await next.pollOnce();
        assert.equal(copies(f.frames).length, before + 1, 'a cancelled observation must expire after one hour');
        mimeRead = () => ['image/png'];
        nativeMimeTypes = mimeRead();
        await next.pollOnce();
        assert.equal(copies(f.frames).length, before + 2, 'a different ordinary copy must still be captured');
    }
    finally {
        glib.get_monotonic_time = monotonic;
        next.stop();
    }
});
for (const kind of ['html-added', 'html-dropped', 'x11-added', 'text-subset', 'different-text', 'charset-alias', 'compound-text', 'html-only', 'rtf-only', 'markdown-only', 'image-markup', 'mixed-case', 'image', 'files']) {
    test(`round2 item1 uncertain re-offer ${kind}`, async () => {
        const f = fixture(false, new PollDiff({ formats: ['text/plain', 'image/png', 'text/uri-list', 'text/html', 'application/rtf', 'text/markdown'] }));
        try {
            const original = kind === 'html-dropped' ? ['text/plain;charset=utf-8', 'text/html']
                : kind === 'text-subset' ? ['text/plain;charset=utf-8', 'UTF8_STRING', 'STRING', 'TEXT']
                    : ['text/plain;charset=utf-8'];
            mimeRead = () => [...original, PASSWORD_HINT_MIME];
            textRead = done => done(null);
            await f.poll();
            const offered = kind === 'html-added' ? [...original, 'text/html']
                : kind === 'x11-added' ? [...original, 'TIMESTAMP']
                    : kind === 'different-text' ? ['text/plain']
                        : kind === 'charset-alias' ? ['text/plain;charset=utf8', 'image/png']
                            : kind === 'compound-text' ? ['COMPOUND_TEXT', 'image/png']
                                : kind === 'html-only' ? ['text/html']
                                    : kind === 'rtf-only' ? ['application/rtf']
                                        : kind === 'markdown-only' ? ['text/markdown']
                                            : kind === 'image-markup' ? ['image/png', 'text/html']
                                                : kind === 'mixed-case' ? ['Application/RTF', 'image/png']
                                                    : kind === 'image' ? ['image/png']
                                                        : kind === 'files' ? ['text/uri-list'] : ['text/plain;charset=utf-8'];
            mimeRead = () => offered;
            textRead = done => done('public copy');
            const readsBefore = textReads;
            ownerChanged();
            await f.poll();
            assert.equal(textReads, readsBefore, 'an armed refusal never reads a later text identity');
            const nonText = kind === 'image' || kind === 'files';
            assert.equal(copies(f.frames).length, nonText ? 2 : 1);
            assert.deepEqual(contentReads, nonText ? offered : []);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const existing of [false, true]) {
    test(`round2 item2 zero-byte hinted identity retries and preserves arming ${existing}`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            if (existing) {
                textRead = done => done(null);
                await f.poll();
                ownerChanged();
            }
            let reads = 0;
            textRead = done => { reads++; done(''); };
            for (let attempt = 1; attempt <= 5; attempt++) {
                await f.poll();
                assert.equal(reads, Math.min(attempt, 3), 'empty native answers spend the failed-read allowance');
                assert.equal(f.relay.privacyMemory.uncertainText, true, 'the first empty answer arms at once');
            }
            mimeRead = () => ['text/plain;charset=utf-8'];
            ownerChanged();
            textRead = done => done('unidentified secret');
            const before = copies(f.frames).length;
            await f.poll();
            assert.equal(copies(f.frames).length, before, 'a zero-byte answer cannot release a possible password');
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const markup of ['text/html', 'text/rtf', 'application/rtf', 'text/markdown;charset=utf-8']) {
    for (const picture of [false, true]) {
        test(`round2 item3 live password strips ${markup}, picture ${picture}`, async () => {
            const diff = new PollDiff({ formats: ['text/plain', 'image/png', markup] });
            const f = fixture(false, diff);
            try {
                mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                text = 'private text';
                await f.poll();
                mimeRead = () => picture ? ['image/png', markup] : [markup];
                ownerChanged();
                await f.poll();
                await f.poll();
                assert.equal(copies(f.frames).length, picture ? 2 : 1);
                assert.deepEqual(contentReads, picture ? ['image/png'] : []);
                if (picture)
                    assert.deepEqual(Object.keys(payloadMap(f.frames[1].params.payloads)), ['image/png']);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const armed of [false, true]) {
    test(`round3 item1 text classification is bounded and needs arming ${armed}`, async () => {
        const f = fixture(false, new PollDiff({ formats: ['text/plain', 'image/png', 'text/html'] }));
        try {
            if (armed) {
                mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                textRead = done => done(null);
                await f.poll();
            }
            mimeRead = () => armed ? ['image/png', ...Array(255).fill('TIMESTAMP'), 'text/html'] : ['image/png', 'text/html'];
            ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, armed ? 2 : 1);
            assert.deepEqual(contentReads, armed ? ['image/png'] : ['image/png', 'text/html']);
            assert.deepEqual(Object.keys(payloadMap(f.frames.at(-1).params.payloads)), contentReads);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round2 item5 uncertain refusal logs once per owner generation across relay restart', async () => {
    const f = fixture();
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    let next;
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        textRead = done => done('never log this secret');
        for (let copy = 0; copy < 2; copy++) {
            ownerChanged();
            for (let poll = 0; poll < 3; poll++)
                await f.poll();
            assert.equal(warnings.filter(m => m.includes('may be a re-offered password')).length, copy + 1);
        }
        f.relay.stop();
        next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
        next.start();
        await next.pollOnce();
        assert.equal(warnings.filter(m => m.includes('may be a re-offered password')).length, 2);
        assert.equal(warnings.some(m => m.includes('never log this secret')), false);
        assert.equal(copies(f.frames).length, 1);
    }
    finally {
        console.warn = warn;
        next?.stop();
        f.relay.stop();
    }
});
test('round2 item6 quoted spaced probed charset is negotiated for an ordinary copy', async () => {
    const f = fixture();
    const target = 'text/plain;charset="CP 874"';
    let reads = 0;
    boundedTransfer = (_t, mime, _bound, stream, _c, done) => {
        assert.equal(mime, target);
        reads++;
        stream.write(new Uint8Array([0x41]));
        done(null, { ok: true });
    };
    try {
        mimeRead = () => [target];
        await f.poll();
        assert.equal(reads, 1, 'ordinary negotiation must recognize a quoted label with internal spaces');
        assert.equal(f.frames.length, 1);
        assert.equal(Buffer.from(payloadMap(f.frames[0].params.payloads)['text/plain;charset=utf-8'], 'base64').toString(), 'A');
    }
    finally {
        f.relay.stop();
    }
});
test('round2 item6 a converter that consumes zero probe bytes is refused', async () => {
    const f = fixture();
    charsetProbes = [];
    let transfers = 0;
    boundedTransfer = () => { transfers++; throw new Error('must not transfer'); };
    try {
        const [converted, consumed] = globalThis.__captureShell.GLib.convert(new Uint8Array([0x20]), 'UTF-8', 'UCS-2LE');
        assert.equal(converted.length, 0);
        assert.equal(consumed, 0);
        charsetProbes = [];
        mimeRead = () => ['text/plain;charset=UCS-2LE', PASSWORD_HINT_MIME];
        for (let poll = 0; poll < 4; poll++)
            await f.poll();
        assert.equal(textCharacterWidth('UCS-2LE'), null);
        assert.deepEqual(charsetProbes, ['UCS-2LE']);
        assert.equal(transfers, 0);
        mimeRead = () => ['text/plain;charset=UCS-2LE'];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
    }
    finally {
        f.relay.stop();
    }
});
for (const applied of [false, true]) {
    test(`round2 item6 IPC onConfig throws after privacy applied ${applied}`, async () => {
        fixture().relay.stop();
        const ipc = new IpcClient();
        ipc.relay.state = 'Ready';
        const warn = console.warn;
        const warnings = [];
        console.warn = message => warnings.push(String(message));
        ipc.request = async () => ({ config: { privacy: { denylist: [], strict: false } }, load_problems: [] });
        ipc.onConfig = () => { ipc.captureReady = applied; throw new Error('settings failed'); };
        try {
            await ipc.refreshConfig();
            assert.equal(ipc.captureReady, applied);
            assert.match(warnings[0], applied ? /privacy applied; later settings update failed/ : /config error; capture remains off/);
            assert.equal(ipc.configRetryTimer !== null, !applied);
            assert.equal(ipc.configTimer, null);
        }
        finally {
            ipc.disable();
            console.warn = warn;
        }
    });
}
test('round2 item7 start initializes the selection once', () => {
    const f = fixture();
    f.relay.stop();
    let assignments = 0;
    let selection = f.relay.selection;
    Object.defineProperty(f.relay, 'selection', {
        configurable: true, get: () => selection,
        set: value => { assignments++; selection = value; },
    });
    try {
        f.relay.start();
        assert.equal(selection, nativeSelection);
        assert.equal(assignments, 1);
        assert.equal(selectionHandlers.size, 1);
    }
    finally {
        f.relay.stop();
    }
});
test('round3 item1 re-arming extends the global refusal for every text shape', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    const warn = console.warn;
    const warnings = [];
    glib.get_monotonic_time = () => now;
    console.warn = message => warnings.push(String(message));
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        now += 1800 * 1000000;
        mimeRead = () => ['STRING', PASSWORD_HINT_MIME];
        ownerChanged();
        await f.poll();
        now += 1800 * 1000000;
        textRead = done => done('public copy');
        mimeRead = () => ['text/plain;charset=utf-8'];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'the first shape stays refused after its original expiry');
        mimeRead = () => ['text/plain'];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'a new text shape also stays refused');
        now += 1800 * 1000000 - 1;
        await f.poll();
        assert.equal(copies(f.frames).length, 2);
        now++;
        textRead = done => done('public copy');
        await f.poll();
        assert.equal(copies(f.frames).length, 3, 'capture resumes one hour after the last arming');
        assert.equal(warnings.filter(m => m.includes('unidentified password refusal armed')).length, 1);
        assert.equal(warnings.filter(m => m.includes('unidentified password refusal lifted')).length, 1);
    }
    finally {
        glib.get_monotonic_time = monotonic;
        console.warn = warn;
        f.relay.stop();
    }
});
for (const emptyTries of [1, 2]) {
    test(`round3 item2 owner changes after ${emptyTries} empty identity answers`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => done('');
            for (let attempt = 0; attempt < emptyTries; attempt++)
                await f.poll();
            assert.equal(textReads, emptyTries);
            assert.equal(f.relay.sensitiveTextHash, null);
            mimeRead = () => ['text/plain;charset=utf-8', 'text/html'];
            textRead = done => done('secret from the replacement owner');
            ownerChanged();
            for (let poll = 0; poll < 4; poll++)
                await f.poll();
            assert.equal(copies(f.frames).length, 1, 'a replacement must stay private before the retry allowance ends');
            assert.equal(textReads, emptyTries);
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const replacement of [false, true]) {
    test(`round3 item2 nonempty retry only lifts for the observed owner, replacement ${replacement}`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => done('');
            await f.poll();
            assert.equal(f.relay.privacyMemory.uncertainText, true);
            let finish = () => { };
            textRead = done => { finish = done; };
            const pending = f.poll();
            await Promise.resolve();
            if (replacement) {
                mimeRead = () => ['text/plain'];
                ownerChanged();
            }
            finish('recovered secret');
            await pending;
            assert.equal(f.relay.privacyMemory.uncertainText, replacement);
            assert.equal(f.relay.sensitiveTextHash, replacement ? null : createHash('sha256').update('recovered secret').digest('hex'));
            assert.equal(f.relay.sensitiveRead.failures, replacement ? 1 : 0);
            assert.equal(f.relay.sensitiveRead.hashed, !replacement);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round3 item3 no-signal refusal logs once per observed MIME fingerprint', async () => {
    const f = fixture(true);
    const warn = console.warn;
    const warnings = [];
    console.warn = message => warnings.push(String(message));
    let next;
    const refusalCount = () => warnings.filter(m => m.includes('may be a re-offered password')).length;
    const pollCopy = async (names, expected) => {
        mimeRead = () => names;
        for (let poll = 0; poll < 3; poll++)
            await f.poll();
        assert.equal(refusalCount(), expected);
    };
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        textRead = done => done('never log this secret');
        const generation = f.relay.privacyMemory.ownerGeneration;
        await pollCopy(['text/plain;charset=utf-8', 'text/html'], 1);
        await pollCopy(['text/html', 'text/plain;charset=utf-8'], 1);
        await pollCopy(['text/plain'], 2);
        await pollCopy(['text/plain', 'TIMESTAMP'], 3);
        await pollCopy(['image/png'], 3);
        await pollCopy(['text/plain', 'TIMESTAMP'], 4);
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        await pollCopy(['text/plain', 'TIMESTAMP'], 5);
        assert.equal(f.relay.privacyMemory.ownerGeneration, generation, 'MIME changes must distinguish copies without native owner changes');
        f.relay.stop();
        next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
        next.start();
        await next.pollOnce();
        assert.equal(refusalCount(), 5, 'restarting the relay does not log the same refused copy again');
        assert.equal(warnings.some(m => m.includes('never log this secret') || m.includes('TIMESTAMP')), false);
        assert.equal(copies(f.frames).length, 3, 'both hinted copies and the picture are reported');
        assert.equal(copies(f.frames).filter(frame => frame.params.event.sensitive).length, 2);
        assert.deepEqual(contentReads, Array(3).fill('image/png'), 'without owner signals, ordinary pictures are read on every poll');
    }
    finally {
        console.warn = warn;
        next?.stop();
        f.relay.stop();
    }
});
for (const markup of ['Application/RTF', 'APPLICATION/RTF;charset=utf-8', 'TeXt/HtMl', 'TeXt/RtF', 'TeXt/Markdown;charset=utf-8']) {
    for (const picture of [false, true]) {
        test(`round3 item4 live password strips mixed-case ${markup}, picture ${picture}`, async () => {
            const f = fixture(false, new PollDiff({ formats: ['text/plain', 'image/png', markup] }));
            try {
                mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                text = 'private text';
                await f.poll();
                mimeRead = () => picture ? ['image/png', markup] : [markup];
                ownerChanged();
                await f.poll();
                await f.poll();
                assert.equal(copies(f.frames).length, picture ? 2 : 1);
                assert.deepEqual(contentReads, picture ? ['image/png'] : [], 'mixed-case markup must never be read');
                if (picture)
                    assert.deepEqual(Object.keys(payloadMap(f.frames[1].params.payloads)), ['image/png']);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
for (const armed of [false, true]) {
    test(`round3 item4 mixed-case files stay captured, unidentified refusal ${armed}`, async () => {
        const mime = 'TeXt/UrI-LiSt';
        const f = fixture(false, new PollDiff({ formats: ['text/plain', mime] }));
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            if (armed)
                textRead = done => done(null);
            else
                text = 'private text';
            await f.poll();
            mimeRead = () => [mime];
            ownerChanged();
            await f.poll();
            assert.equal(f.frames.length, 2);
            assert.deepEqual(contentReads, [mime]);
            assert.deepEqual(Object.keys(payloadMap(f.frames[1].params.payloads)), [mime]);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const unreadFirst of [true, false]) {
    test(`round4 item1 two passwords retain protection, first unread ${unreadFirst}`, async () => {
        const f = fixture();
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            text = 'private password A';
            if (unreadFirst)
                textRead = done => done(null);
            await f.poll();
            text = 'private password B';
            textRead = done => done(text);
            ownerChanged();
            await f.poll();
            const before = copies(f.frames).length;
            mimeRead = () => ['text/plain;charset=utf-8'];
            for (const secret of ['private password A', 'private password B']) {
                text = secret;
                ownerChanged();
                await f.poll();
                assert.equal(copies(f.frames).length, before, `${secret.slice(-1)} must remain private after reading another password`);
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round4 item1 same owner retry lifts its own uncertain refusal', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        textRead = done => done('recovered private password');
        await f.poll();
        assert.equal(f.relay.privacyMemory.uncertainText, false);
        mimeRead = () => ['text/plain;charset=utf-8'];
        text = 'ordinary public text';
        textRead = done => done(text);
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 2, 'successful recovery allows unrelated text again');
    }
    finally {
        f.relay.stop();
    }
});
test('round4 item1 recovering the newest failed copy cannot lift an older refusal', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        ownerChanged();
        await f.poll();
        textRead = done => done('recovered B');
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        textRead = done => done('unread A');
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'merged refusal still protects the older unread copy');
    }
    finally {
        f.relay.stop();
    }
});
for (const exact of [false, true]) {
    test(`round4 item1 password bounds stay independent, exact ${exact}`, async () => {
        const diff = new PollDiff({ maxBytes: 4, formats: ['text/plain', 'text/plain;version=1'] });
        const f = fixture(false, diff);
        boundedTransfer = sensitiveTransfer;
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            text = 'first oversize password';
            await f.poll();
            diff.maxBytes = 32;
            text = 'second password';
            ownerChanged();
            await f.poll();
            mimeRead = () => [exact ? 'text/plain;version=1' : 'text/plain;charset=utf-8'];
            for (const secret of ['first oversize password', 'second password']) {
                text = secret;
                ownerChanged();
                await f.poll();
                assert.equal(copies(f.frames).length, 2, 'each stored identity uses its original bound');
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round4 item1 password entries expire independently', async () => {
    const f = fixture();
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        text = 'password A';
        await f.poll();
        now += 1800 * 1000000;
        text = 'password B';
        ownerChanged();
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        text = 'password A';
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'A is live while B is live');
        now += 1800 * 1000000;
        await f.poll();
        assert.equal(copies(f.frames).length, 3, 'A expires one hour after A was read');
        text = 'password B';
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 3);
        now += 1800 * 1000000;
        await f.poll();
        assert.equal(copies(f.frames).length, 4, 'B has its own expiry');
    }
    finally {
        glib.get_monotonic_time = monotonic;
        f.relay.stop();
    }
});
test('round4 item1 password memory keeps eight newest identities', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        for (let index = 0; index < 9; index++) {
            text = `password ${index}`;
            ownerChanged();
            await f.poll();
        }
        mimeRead = () => ['text/plain;charset=utf-8'];
        for (let index = 1; index < 9; index++) {
            text = `password ${index}`;
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 9, 'the eight newest identities stay private');
        }
        text = 'password 0';
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 10, 'the oldest identity is evicted');
    }
    finally {
        f.relay.stop();
    }
});
for (const stage of ['discovery', 'identity', 'answered-identity']) {
    for (const replaceRelay of [false, true]) {
        test(`round4 item2 cancelled ${stage} survives changed formats on restart, replace ${replaceRelay}`, async () => {
            const diff = new PollDiff({ formats: ['text/plain', 'image/png'] });
            const f = fixture(false, diff);
            const glib = globalThis.__captureShell.GLib;
            const monotonic = glib.get_monotonic_time;
            let now = 1000000;
            glib.get_monotonic_time = () => now;
            let next = f.relay;
            let releaseMimes = () => { };
            let releaseText = () => { };
            try {
                const hinted = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                nativeMimeTypes = hinted;
                mimeRead = stage === 'discovery' ? () => new Promise(resolve => { releaseMimes = resolve; }) : () => hinted;
                text = 'password whose read is cancelled';
                textRead = done => { releaseText = done; };
                ownerChanged();
                const memory = f.relay.privacyMemory;
                assert.equal(memory.copySource.mimes, hinted.slice().sort().join('\n'));
                const pending = f.poll();
                if (stage !== 'discovery') {
                    await Promise.resolve();
                    assert.equal(textReads, 1, 'stop must interrupt an identity read');
                }
                if (stage === 'answered-identity')
                    releaseText(text);
                f.relay.stop();
                releaseMimes(hinted);
                await pending;
                releaseText(text);
                await Promise.resolve();
                nativeMimeTypes = ['text/plain;charset=utf-8'];
                mimeRead = () => nativeMimeTypes;
                textRead = done => done(text);
                if (replaceRelay)
                    next = new CaptureRelay(f.relay.ipc, new PollDiff({ formats: ['text/plain', 'image/png'] }), 500, memory);
                next.start();
                assert.equal(memory.copySource, null, 'changed native formats forget the old source');
                await next.pollOnce();
                const refusals = stage === 'discovery' ? 0 : 1;
                assert.equal(copies(f.frames).length, refusals, 'the cancelled identity reports only a private observation');
                if (refusals) {
                    assert.equal(copies(f.frames)[0].params.event.sensitive, true);
                    assert.deepEqual(copies(f.frames)[0].params.event.offers, []);
                    assert.deepEqual(copies(f.frames)[0].params.payloads, {});
                }
                nativeMimeTypes = ['image/png'];
                ownerChanged();
                await next.pollOnce();
                assert.equal(copies(f.frames).length, refusals + 1, 'an image without text is still captured during the refusal');
                assert.deepEqual(copies(f.frames)[refusals].params.event.offers.map((offer) => offer.mime), ['image/png']);
                nativeMimeTypes = ['text/plain;charset=utf-8'];
                ownerChanged();
                now += 3600 * 1000000 - 1;
                await next.pollOnce();
                assert.equal(copies(f.frames).length, refusals + 1);
                now++;
                await next.pollOnce();
                assert.equal(copies(f.frames).length, refusals + 2, 'the uncertain refusal expires after one hour');
            }
            finally {
                glib.get_monotonic_time = monotonic;
                next.stop();
                f.relay.stop();
            }
        });
    }
}
test('round4 item1 different hinted formats without owner signals cannot lift an unread copy', async () => {
    const f = fixture(true);
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        await f.poll();
        mimeRead = () => ['UTF8_STRING', PASSWORD_HINT_MIME];
        textRead = done => done('password B');
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        textRead = done => done('password A');
        await f.poll();
        assert.equal(copies(f.frames).length, 2, 'changed hinted formats identify another observation even without owner signals');
    }
    finally {
        f.relay.stop();
    }
});
const round5Hinted = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
const round5Plain = ['text/plain;charset=utf-8'];
function round5Offer(names, value) {
    nativeMimeTypes = names;
    mimeRead = () => names;
    textRead = done => done(value);
    if (value !== null)
        text = value;
}
function round5Restart(f, diff = new PollDiff()) {
    const next = new CaptureRelay(f.relay.ipc, diff, 500, f.relay.privacyMemory);
    next.start();
    return { relay: next, poll: () => next.pollOnce() };
}
test('round5 item1 without owner signals reading another password keeps the unread one private', async () => {
    const f = fixture(true);
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        round5Offer(round5Hinted, null);
        await f.poll();
        round5Offer(round5Hinted, 'password B');
        await f.poll();
        const before = copies(f.frames).length;
        round5Offer(round5Plain, 'password A');
        await f.poll();
        assert.equal(copies(f.frames).length, before, 'A must not be reported after B was read');
        now += 3600 * 1000000;
        await f.poll();
        assert.equal(copies(f.frames).length, before + 1, 'text is reported again after the hour');
    }
    finally {
        glib.get_monotonic_time = monotonic;
        f.relay.stop();
    }
});
for (const [armedWithout, restartedWithout] of [[false, false], [false, true], [true, false]]) {
    test(`round5 item1 a restart cannot lift the refusal, signals ${!armedWithout} then ${!restartedWithout}`, async () => {
        const f = fixture(armedWithout);
        let next;
        try {
            round5Offer(round5Hinted, null);
            await f.poll();
            f.relay.stop();
            hookFails = restartedWithout;
            next = round5Restart(f);
            round5Offer(round5Hinted, 'password B');
            await next.poll();
            const before = copies(f.frames).length;
            round5Offer(round5Plain, 'password A');
            if (!restartedWithout)
                ownerChanged();
            await next.poll();
            assert.equal(copies(f.frames).length, before, 'A must not be reported after B was read by a new relay');
        }
        finally {
            next?.relay.stop();
            f.relay.stop();
        }
    });
}
test('round5 item1 an identity read cancelled by stop cannot be lifted by another password', async () => {
    const f = fixture();
    let next;
    try {
        round5Offer(round5Hinted, null);
        textRead = () => { };
        const pending = f.poll();
        await Promise.resolve();
        assert.equal(textReads, 1, 'stop must interrupt an identity read');
        f.relay.stop();
        await pending;
        next = round5Restart(f);
        round5Offer(round5Hinted, 'password B');
        await next.poll();
        const before = copies(f.frames).length;
        round5Offer(round5Plain, 'password A');
        ownerChanged();
        await next.poll();
        assert.equal(copies(f.frames).length, before, 'A must not be reported after B was read');
    }
    finally {
        next?.relay.stop();
        f.relay.stop();
    }
});
// Stop the relay while it waits for the owner's format list.
async function round5StopInDiscovery(f, names) {
    let release = () => { };
    mimeRead = () => new Promise(resolve => { release = resolve; });
    const pending = f.poll();
    f.relay.stop();
    release(names);
    await pending;
}
// What a new relay reports when it is offered unhinted text.
async function round5ReportsText(f, value) {
    const next = round5Restart(f);
    try {
        const before = copies(f.frames).length;
        round5Offer(round5Plain, value);
        await next.poll();
        return copies(f.frames).length - before;
    }
    finally {
        next.relay.stop();
    }
}
test('round5 item2 stopping during discovery of an ordinary copy arms nothing', async () => {
    const f = fixture();
    try {
        round5Offer(round5Plain, 'ordinary text');
        ownerChanged();
        await round5StopInDiscovery(f, round5Plain);
        assert.equal(await round5ReportsText(f, 'ordinary text'), 1);
    }
    finally {
        f.relay.stop();
    }
});
for (const failedHook of [false, true]) {
    test(`round5 item2 stopping with nothing known arms nothing, signals ${!failedHook}`, async () => {
        const f = fixture(failedHook);
        try {
            await round5StopInDiscovery(f, round5Plain);
            assert.equal(await round5ReportsText(f, 'ordinary text'), 1);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round5 item2 without signals an ordinary copy replaces the hinted observation', async () => {
    const f = fixture(true);
    try {
        round5Offer(round5Hinted, 'password A');
        await f.poll();
        round5Offer(round5Plain, 'ordinary text');
        await f.poll();
        await round5StopInDiscovery(f, round5Plain);
        assert.equal(await round5ReportsText(f, 'later ordinary text'), 1);
    }
    finally {
        f.relay.stop();
    }
});
for (const failedHook of [false, true]) {
    test(`round5 item2 a hinted copy seen by an earlier poll still arms, signals ${!failedHook}`, async () => {
        const f = fixture(failedHook);
        try {
            round5Offer(round5Hinted, 'password A');
            await f.poll();
            text = 'password B';
            textRead = done => done(text);
            await round5StopInDiscovery(f, round5Hinted);
            assert.equal(await round5ReportsText(f, 'password B'), 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('round5 item2 a marked copy recorded by the owner handler still arms', async () => {
    const f = fixture();
    try {
        round5Offer(round5Hinted, 'password A');
        ownerChanged();
        await round5StopInDiscovery(f, round5Hinted);
        assert.equal(await round5ReportsText(f, 'password A'), 0);
    }
    finally {
        f.relay.stop();
    }
});
test('round5 item2 the password hint beyond the format cap still arms', async () => {
    const f = fixture();
    try {
        const names = [...round5Plain, ...Array.from({ length: 256 }, (_, i) => `application/x-test-${i}`), PASSWORD_HINT_MIME];
        round5Offer(names, 'password A');
        ownerChanged();
        await round5StopInDiscovery(f, names);
        assert.equal(await round5ReportsText(f, 'password A'), 0);
    }
    finally {
        f.relay.stop();
    }
});
for (const failedReads of [1, 2]) {
    test(`round5 item3 stop after failed identity read ${failedReads} keeps the password private`, async () => {
        const diff = () => new PollDiff({ formats: ['text/plain', 'image/png'] });
        const f = fixture(false, diff());
        let next;
        try {
            round5Offer(round5Hinted, null);
            ownerChanged();
            for (let read = 0; read < failedReads; read++)
                await f.poll();
            assert.equal(textReads, failedReads);
            f.relay.stop();
            const before = f.frames.length;
            round5Offer(round5Plain, 'password A');
            next = round5Restart(f, diff());
            await next.poll();
            assert.equal(f.frames.length, before, 'the unhinted password must not be reported after restart');
            round5Offer(['image/png'], null);
            ownerChanged();
            await next.poll();
            assert.equal(f.frames.length, before + 1);
            assert.deepEqual(Object.keys(payloadMap(f.frames[before].params.payloads)), ['image/png']);
        }
        finally {
            next?.relay.stop();
            f.relay.stop();
        }
    });
}
for (const failedHook of [false, true]) {
    test(`round5 item3 a file copy without other text is stored during the refusal, signals ${!failedHook}`, async () => {
        const files = ['text/uri-list', 'x-special/gnome-copied-files'];
        const f = fixture(failedHook, new PollDiff({ formats: ['text/plain', ...files] }));
        try {
            round5Offer(round5Hinted, null);
            await f.poll();
            assert.equal(f.relay.privacyMemory.uncertainText, true);
            const before = f.frames.length;
            round5Offer(files, null);
            ownerChanged?.();
            await f.poll();
            assert.equal(f.frames.length, before + 1);
            assert.deepEqual(Object.keys(payloadMap(f.frames[before].params.payloads)).sort(), files);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const failedHook of [false, true]) {
    test(`round6 a GTK 3 picture is stored during the refusal, signals ${!failedHook}`, async () => {
        // The names GTK 3 really offers for a copied picture.
        const picture = ['image/png', 'image/jpeg', 'image/bmp', 'image/x-icon', 'application/ico', 'image/ico', 'text/ico', 'image/tiff', 'image/webp', 'audio/x-riff'];
        const f = fixture(failedHook, new PollDiff({ formats: ['text/plain', 'image/png'] }));
        try {
            round5Offer(round5Hinted, null);
            await f.poll();
            assert.equal(f.relay.privacyMemory.uncertainText, true);
            const before = copies(f.frames).length;
            round5Offer(picture, null);
            ownerChanged?.();
            await f.poll();
            assert.equal(copies(f.frames).length, before + 1);
            assert.deepEqual(Object.keys(payloadMap(f.frames[before].params.payloads)), ['image/png']);
            round5Offer([...picture, 'text/x-note'], null);
            ownerChanged?.();
            await f.poll();
            assert.equal(copies(f.frames).length, before + 1, 'other text formats still keep the copy out');
        }
        finally {
            f.relay.stop();
        }
    });
}
// The program that owns the clipboard can quit; GNOME then offers one kept format.
const T26_TEXT = 'text/plain;charset=utf-8';
const T26_RICH = [T26_TEXT, 'text/html'];
function t26Emit(owner) {
    for (const handler of [...selectionHandlers.values()])
        handler(nativeSelection, 1, owner);
}
function t26Copy(mimes) { nativeMimeTypes = mimes; mimeRead = () => mimes; t26Emit({}); }
/** Both signals arrive in one main loop turn: no idle callback runs between them. */
function t26Quit(mime = T26_TEXT) {
    t26Emit(null);
    nativeMimeTypes = [mime];
    t26Emit(new MemorySource([mime]));
    mimeRead = () => [mime];
}
function t26Idle() {
    for (const [id, timer] of [...timers])
        if (timer.ms === 0 && !timer.fn())
            timers.delete(id);
}
function t26Reports(frames) {
    return copies(frames).filter(f => f.method === 'capture.report').map(f => Object.fromEntries(Object.entries(payloadMap(f.params.payloads ?? {}))
        .map(([mime, b64]) => [mime, Buffer.from(b64, 'base64').toString()])));
}
function t26Ipc(f) { return f.relay.ipc; }
function t26Restart(f) {
    f.relay.stop();
    const relay = new CaptureRelay(t26Ipc(f), new PollDiff(), 500, f.relay.privacyMemory);
    relay.start();
    return { relay, poll: () => relay.pollOnce() };
}
function t26Test(name, run, diff) {
    test(`t26 ${name}`, async () => {
        const f = fixture(false, diff?.());
        try {
            await run(f);
        }
        finally {
            f.relay.stop();
        }
    });
}
async function t26Reported(f, mimes = T26_RICH) {
    t26Copy(mimes);
    await f.poll();
    assert.equal(f.frames.length, 1, 'the original is reported');
}
function t26KeptText(f, total, value = text) {
    const reports = t26Reports(f.frames);
    assert.equal(reports.length, total);
    assert.deepEqual(reports.at(-1), { 'text/plain': value });
}
t26Test('R1 the kept copy of a reported rich copy is not reported', async (f) => {
    await t26Reported(f);
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(t26Reports(f.frames).length, 1);
});
t26Test('R2 the kept picture of a reported copy is not reported', async (f) => {
    await t26Reported(f, ['image/png', 'text/html']);
    t26Quit('image/png');
    await f.poll();
    assert.equal(t26Reports(f.frames).length, 1);
});
t26Test('R3 the kept copy of a copy the daemon refused is not reported', async (f) => {
    f.fail(await daemonError('privacy'));
    await t26Reported(f);
    t26Quit();
    await f.poll();
    assert.equal(f.frames.length, 1);
});
t26Test('R4 a quit before the daemon answers does not report the kept copy', async (f) => {
    let answer;
    t26Ipc(f).request = (frame) => {
        f.frames.push(frame);
        return f.frames.length === 1 ? new Promise(resolve => { answer = resolve; }) : Promise.resolve();
    };
    t26Copy(T26_RICH);
    const first = f.poll();
    for (let i = 0; i < 50 && copies(f.frames).length === 0; i++)
        await Promise.resolve();
    assert.equal(copies(f.frames).length, 1);
    t26Quit();
    await f.poll();
    answer();
    await first;
    await f.poll();
    assert.equal(f.frames.length, 1);
});
t26Test('R5 the same text copied again after the quit is reported', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Quit();
    await f.poll();
    t26Copy([T26_TEXT]);
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('R6 the same rich copy after the quit adds exactly one report', async (f) => {
    await t26Reported(f);
    t26Quit();
    await f.poll();
    t26Copy(T26_RICH);
    await f.poll();
    const reports = t26Reports(f.frames);
    assert.equal(reports.length, 2);
    assert.deepEqual(reports[1], reports[0]);
});
t26Test('R7 the kept copy of a denylisted copy is not reported', async (f) => {
    focusWindow = { get_wm_class: () => 'private-editor' };
    t26Copy(T26_RICH);
    await f.poll();
    focusWindow = { get_wm_class: () => 'allowed-editor' };
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(t34Sent(f.frames).length, 0);
}, () => new PollDiff({ denylist: ['private-editor'] }));
t26Test('R8 a strict refusal is not reported again for the kept copy', async (f) => {
    await t26Reported(f, ['image/png']);
    t26Quit('image/png');
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, () => new PollDiff({ strict: true }));
t26Test('R9 the kept copy of an unidentified password refusal is never reported', async (f) => {
    const glib = globalThis.__captureShell.GLib;
    const monotonic = glib.get_monotonic_time;
    let now = 1000000;
    glib.get_monotonic_time = () => now;
    try {
        t26Copy(['text/plain;charset=unsupported', 'text/html', PASSWORD_HINT_MIME]);
        await f.poll();
        t26Copy(T26_RICH);
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        t26Quit('text/html');
        await f.poll();
        now += 3600 * 1000000 + 1;
        await f.poll();
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
    }
    finally {
        glib.get_monotonic_time = monotonic;
    }
});
t26Test('R10 a quit after disable and enable does not report the kept copy', async (f) => {
    await t26Reported(f);
    const next = t26Restart(f);
    try {
        await next.poll();
        const before = f.frames.length;
        t26Quit();
        await next.poll();
        assert.equal(f.frames.length, before);
    }
    finally {
        next.relay.stop();
    }
});
t26Test('R11 a dropped kept copy stays dropped after disable and enable', async (f) => {
    await t26Reported(f);
    t26Quit();
    await f.poll();
    const next = t26Restart(f);
    try {
        await next.poll();
        assert.equal(f.frames.length, 1);
    }
    finally {
        next.relay.stop();
    }
});
t26Test('R12 the kept picture of a captured copy adds no strict skip', async (f) => {
    await t26Reported(f, [T26_TEXT, 'image/png']);
    t26Quit('image/png');
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, () => new PollDiff({ strict: true }));
t26Test('R13 the kept copy of a marked password that was never read is not reported', async (f) => {
    const before = nativeMimeTypes;
    try {
        nativeMimeTypes = [T26_TEXT, PASSWORD_HINT_MIME];
        t26Copy(nativeMimeTypes);
        nativeMimeTypes = [];
        t26Emit(null);
        nativeMimeTypes = [T26_TEXT];
        t26Emit(new MemorySource([T26_TEXT]));
        mimeRead = () => [T26_TEXT];
        await f.poll();
        await f.poll();
        assert.deepEqual(t26Reports(f.frames), []);
        // The refusal belongs to that kept copy only.
        text = 'synthetic later copy';
        t26Copy([T26_TEXT]);
        await f.poll();
        t26KeptText(f, 1, 'synthetic later copy');
    }
    finally {
        nativeMimeTypes = before;
    }
});
t26Test('P18 a Shell copy made after a password owner left is reported', async (f) => {
    const before = nativeMimeTypes;
    try {
        nativeMimeTypes = [T26_TEXT, PASSWORD_HINT_MIME];
        t26Copy(nativeMimeTypes);
        nativeMimeTypes = [];
        t26Emit(null);
        t26Idle();
        nativeMimeTypes = [T26_TEXT];
        t26Emit(new MemorySource([T26_TEXT]));
        mimeRead = () => [T26_TEXT];
        await f.poll();
        t26KeptText(f, 1);
    }
    finally {
        nativeMimeTypes = before;
    }
});
function t26Oversized(f, accepted) {
    f.respond({ accepted });
    text = 'ok';
    contentBytes = new Uint8Array(20);
    return t26Reported(f, [T26_TEXT, 'image/png']);
}
const t26SmallLimit = () => new PollDiff({ maxBytes: 10 });
t26Test('R14 the kept text of a copy stored only as too large is reported', async (f) => {
    await t26Oversized(f, true);
    assert.deepEqual(t26Reports(f.frames), [{}]);
    // Later polls see no change; they must not turn the text into a stored one.
    await f.poll();
    await f.poll();
    t26Quit();
    await f.poll();
    await f.poll();
    t26KeptText(f, 2, 'ok');
}, t26SmallLimit);
t26Test('R15 the kept picture of a copy stored as too large is not reported again', async (f) => {
    await t26Oversized(f, true);
    await f.poll();
    t26Quit('image/png');
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, t26SmallLimit);
t26Test('R16 the kept text of a too large copy the daemon skipped is not reported', async (f) => {
    await t26Oversized(f, false);
    await f.poll();
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, t26SmallLimit);
for (const [name, accepted, total] of [
    ['R17 after a lock the kept text of a copy stored as too large is still reported', true, 1],
    ['R18 after a lock the kept text of a skipped too large copy is still not reported', false, 0],
])
    t26Test(name, async (f) => {
        await t26Oversized(f, accepted);
        // The daemon knows the copy, so it does not accept the report made after the lock.
        f.respond({ accepted: false });
        f.relay.stop();
        const relay = new CaptureRelay(t26Ipc(f), t26SmallLimit(), 500, f.relay.privacyMemory);
        relay.start();
        const poll = () => relay.pollOnce();
        try {
            await poll();
            await poll();
            assert.deepEqual(flags(f.frames), [false, true], 'the copy is reported again as an initial one');
            t26Quit();
            await poll();
            await poll();
            assert.deepEqual(t26Reports(f.frames).slice(2), Array(total).fill({ 'text/plain': 'ok' }));
        }
        finally {
            relay.stop();
        }
    }, t26SmallLimit);
t26Test('R19 a too large copy refused at the start may have been skipped, so its kept text stays out', async (f) => {
    f.relay.initialCapture = true;
    mimeRead = () => [T26_TEXT, 'image/png'];
    text = 'ok';
    contentBytes = new Uint8Array(20);
    f.respond({ accepted: false });
    await f.poll();
    assert.deepEqual(flags(f.frames), [true]);
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, t26SmallLimit);
t26Test('R20 a too large text with another charset name is not reported again', async (f) => {
    const latin = 'text/plain;charset=iso-8859-1';
    f.respond({ accepted: true });
    boundedTransfer = (_type, _target, bound, stream, _cancel, done) => {
        stream.write(new Uint8Array(bound).fill(65));
        queueMicrotask(() => done(null, {}));
    };
    await t26Reported(f, [latin]);
    assert.ok(f.frames[0].params.event.truncated.length > 0);
    t26Quit(latin);
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
}, t26SmallLimit);
t26Test('R21 the kept copy of an unlisted copy that was never judged is not reported', async (f) => {
    mimeRead = () => null;
    t26Emit({});
    t26Emit(null);
    nativeMimeTypes = [T26_TEXT];
    t26Emit(new MemorySource([T26_TEXT]));
    mimeRead = () => [T26_TEXT];
    await f.poll();
    await f.poll();
    assert.deepEqual(t26Reports(f.frames), []);
});
t34Unlisted('a marked copy that quits while its text is asked for is not stored', async (t) => {
    t.offered[PASSWORD_HINT_MIME] = t34Bytes('secret');
    t.offered[T26_TEXT] = t34Bytes('unlisted text');
    const answer = boundedTransfer;
    let quit = false;
    boundedTransfer = (type, target, bound, stream, cancel, done) => {
        if (target !== PASSWORD_HINT_MIME && !quit) {
            quit = true;
            t26Emit(null);
            nativeMimeTypes = [T26_TEXT];
            t26Emit(new MemorySource([T26_TEXT]));
            mimeRead = () => [T26_TEXT];
        }
        answer(type, target, bound, stream, cancel, done);
    };
    t26Emit({});
    await t.settle();
    await t.f.poll();
    await t.f.poll();
    assert.ok(quit, 'the text was asked for');
    assert.deepEqual(t34Payloads(t.f.frames), []);
});
t26Test('P1 a quit before the first poll reports the kept copy', async (f) => {
    t26Copy(T26_RICH);
    t26Quit();
    await f.poll();
    t26KeptText(f, 1);
});
t26Test('P2 a quit during discovery reports the kept copy', async (f) => {
    nativeMimeTypes = T26_RICH;
    t26Emit({});
    mimeRead = () => { t26Quit(); return T26_RICH; };
    await f.poll();
    await f.poll();
    t26KeptText(f, 1);
});
t26Test('P3 a quit during a content read reports the kept copy', async (f) => {
    contentRead = (_mime, done) => { t26Quit(); done({ get_data: () => contentBytes }); };
    t26Copy(T26_RICH);
    await f.poll();
    await f.poll();
    t26KeptText(f, 1);
});
t26Test('P4 a failed report leaves the kept copy to be reported', async (f) => {
    f.fail();
    await t26Reported(f);
    t26Quit();
    f.recover();
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P5 a report given up on leaves the kept copy to be reported', async (f) => {
    f.fail();
    await t26Reported(f);
    f.reconnect();
    await f.poll();
    f.reconnect();
    await f.poll();
    f.recover();
    await f.poll();
    assert.equal(f.frames.length, 3, 'gave up after three connections');
    t26Quit();
    await f.poll();
    t26KeptText(f, 4);
});
t26Test('P6 a copy never captured before the quit is reported', async (f) => {
    t26Ipc(f).captureReady = false;
    t26Copy(T26_RICH);
    await f.poll();
    t26Quit();
    t26Ipc(f).captureReady = true;
    await f.poll();
    t26KeptText(f, 1);
});
t26Test('P7 a text that could not be read is reported from the kept copy', async (f) => {
    textRead = done => done(null);
    t26Copy(T26_RICH);
    // The later polls skip the given-up text; they must not count as a full read either.
    for (let i = 0; i < 5; i++)
        await f.poll();
    assert.deepEqual(t26Reports(f.frames).map(Object.keys), [['text/html']]);
    textRead = done => done(text);
    t26Quit();
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P17 a picture that could not be read is reported from the kept copy', async (f) => {
    contentRead = (mime, done) => done(mime === 'image/png' ? null : { get_data: () => contentBytes });
    t26Copy(['image/png', 'text/html']);
    for (let i = 0; i < 5; i++)
        await f.poll();
    assert.deepEqual(t26Reports(f.frames).map(Object.keys), [['text/html']]);
    contentRead = (_mime, done) => done({ get_data: () => contentBytes });
    t26Quit('image/png');
    await f.poll();
    assert.deepEqual(t26Reports(f.frames).map(Object.keys), [['text/html'], ['image/png']]);
});
t26Test('P8 the kept text of a password stays out', async (f) => {
    await t26Reported(f, [T26_TEXT, PASSWORD_HINT_MIME]);
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
});
t26Test('P9 a memory owner in a later turn is a new copy', async (f) => {
    await t26Reported(f);
    t26Emit(null);
    t26Idle();
    t26Emit(new MemorySource([T26_TEXT]));
    mimeRead = () => [T26_TEXT];
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P10 a memory owner replacing a live owner is a new copy', async (f) => {
    await t26Reported(f);
    t26Emit(new MemorySource([T26_TEXT]));
    mimeRead = () => [T26_TEXT];
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P11 an ordinary owner right after an empty clipboard is a new copy', async (f) => {
    await t26Reported(f);
    t26Emit(null);
    t26Copy([T26_TEXT]);
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P12 a format the original never offered is a new copy', async (f) => {
    await t26Reported(f, ['text/uri-list']);
    t26Quit();
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P13 a memory owner with two formats is a new copy', async (f) => {
    await t26Reported(f);
    t26Emit(null);
    t26Emit(new MemorySource(T26_RICH));
    mimeRead = () => [T26_TEXT];
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P14 a kept format with other content is reported', async (f) => {
    await t26Reported(f);
    text = 'synthetic other content';
    t26Quit();
    await f.poll();
    t26KeptText(f, 2);
});
t26Test('P15 a replacement made while disabled is reported', async (f) => {
    await t26Reported(f);
    t26Quit();
    await f.poll();
    const before = f.frames.length;
    text = 'synthetic copy made while disabled';
    const next = t26Restart(f);
    try {
        await next.poll();
        t26KeptText(f, before + 1);
    }
    finally {
        next.relay.stop();
    }
});
t26Test('P16 stop with a pending idle leaves no timer behind', async (f) => {
    await t26Reported(f);
    t26Emit(null);
    f.relay.stop();
    assert.equal(timers.size, 0);
    assert.deepEqual(missingRemovals, []);
});
function t28Test(name, run) {
    test(`t28 A ${name}`, async () => {
        const shell = globalThis.global;
        const glib = globalThis.__captureShell.GLib;
        const monotonic = glib.get_monotonic_time;
        let now = 10_000_000;
        let idle = 50;
        glib.get_monotonic_time = () => now;
        shell.backend = { get_core_idle_monitor: () => ({ get_idletime: () => idle }) };
        const f = fixture();
        const t = { f,
            wait: ms => { now += ms * 1000; },
            idle: ms => { idle = ms; },
            copy: async (owner = {}) => { t26Emit(owner); await f.poll(); },
            reports: () => t26Reports(f.frames).length,
        };
        try {
            await t.copy();
            assert.equal(t.reports(), 1);
            await run(t);
        }
        finally {
            f.relay.stop();
            glib.get_monotonic_time = monotonic;
            delete shell.backend;
        }
    });
}
function t28Focus() { for (const changed of [...focusHandlers.values()])
    changed(); }
t28Test('the user copying the same content again is reported', async (t) => {
    t.wait(5000);
    await t.copy();
    assert.equal(t.reports(), 2);
    await t.f.poll();
    assert.equal(t.reports(), 2);
});
// What Mutter sends when a program replaces its own copy: no owner, a kept
// copy of the old one and the new copy, all within a millisecond.
function t28Replace() { t26Emit(null); t26Emit(new MemorySource([T26_TEXT])); }
t28Test('a program replacing its own copy is reported', async (t) => {
    t.wait(5000);
    t28Replace();
    await t.copy();
    assert.equal(t.reports(), 2);
    await t.f.poll();
    assert.equal(t.reports(), 2);
});
t28Test('a program replacing its own copy without input is not a copy', async (t) => {
    t.wait(60000);
    t.idle(60000);
    t28Replace();
    await t.copy();
    assert.equal(t.reports(), 1);
});
t28Test('a program replacing its own copy in a loop adds nothing', async (t) => {
    for (let i = 0; i < 12; i++) {
        t.wait(500);
        t28Replace();
        await t.copy();
    }
    assert.equal(t.reports(), 1);
});
t28Test('a program closing after recent input adds nothing', async (t) => {
    t.wait(5000);
    t28Replace();
    await t.f.poll();
    assert.equal(t.reports(), 1);
});
t28Test('an owner change without recent input is not a copy', async (t) => {
    t.wait(60000);
    t.idle(60000);
    await t.copy();
    assert.equal(t.reports(), 1);
});
t28Test('an unsupported idle time is not a copy', async (t) => {
    t.wait(5000);
    t.idle(-1);
    await t.copy();
    assert.equal(t.reports(), 1);
});
t28Test('a kept or Shell-written selection is not a copy', async (t) => {
    t.wait(5000);
    await t.copy(new MemorySource(['text/plain', 'text/html']));
    assert.equal(t.reports(), 1);
});
t28Test('an owner change right after a focus change is not a copy', async (t) => {
    t.wait(5000);
    t28Focus();
    t.wait(100);
    await t.copy();
    assert.equal(t.reports(), 1);
});
t28Test('a copy made a while after a focus change is reported', async (t) => {
    t.wait(5000);
    t28Focus();
    t.wait(600);
    await t.copy();
    assert.equal(t.reports(), 2);
});
t28Test('an owner re-asserting in a loop adds nothing', async (t) => {
    for (let i = 0; i < 12; i++) {
        t.wait(500);
        await t.copy();
    }
    assert.equal(t.reports(), 1);
});
t28Test('a copy that sets the selection twice adds one report', async (t) => {
    t.wait(5000);
    t26Emit({});
    t.wait(5);
    await t.copy();
    await t.f.poll();
    assert.equal(t.reports(), 2);
});
t28Test('a second selection after the report adds no other one', async (t) => {
    t.wait(5000);
    await t.copy();
    t.wait(5);
    await t.copy();
    assert.equal(t.reports(), 2);
});
t28Test('a re-copy that fails in transport is retried once', async (t) => {
    t.wait(5000);
    t.f.fail();
    await t.copy();
    t.f.recover();
    await t.f.poll();
    await t.f.poll();
    assert.equal(t.reports(), 3, 'first copy, failed attempt, one retry');
});
t28Test('a later selection that is not a copy drops the undelivered verdict', async (t) => {
    t.wait(5000);
    t.f.fail();
    await t.copy();
    t.f.recover();
    t.wait(60000);
    t.idle(60000);
    await t.copy();
    assert.equal(t.reports(), 2, 'first copy and the failed attempt');
});
t28Test('without an idle monitor identical content stays one report', async (t) => {
    delete globalThis.global.backend;
    t.wait(5000);
    await t.copy();
    assert.equal(t.reports(), 1);
});
t28Test('without focus notifications identical content stays one report', async (t) => {
    const display = globalThis.global.display;
    const connect = display.connect;
    t.f.relay.stop();
    assert.equal(focusHandlers.size, 0, 'stop disconnects the focus handler');
    delete display.connect;
    try {
        t.f.relay.start();
        t.wait(5000);
        await t.copy();
        const before = t.reports();
        t.wait(5000);
        await t.copy();
        assert.equal(t.reports(), before);
    }
    finally {
        display.connect = connect;
    }
});
// A list of formats is what shows a password mark, so no list means no read.
function t28Unlisted(name, run) {
    test(`t28 B ${name}`, async () => {
        const f = fixture();
        const log = console.log;
        const logs = [];
        console.log = message => logs.push(String(message));
        try {
            await run(f, logs);
        }
        finally {
            console.log = log;
            f.relay.stop();
        }
    });
}
const t28Outages = (logs) => logs.filter(line => line.includes('clipboard formats unavailable'));
t28Unlisted('no format list reads and reports nothing until one answers', async (f, logs) => {
    mimeRead = () => new Promise(() => { });
    for (let i = 0; i < 3; i++) {
        const poll = f.poll();
        await expireClipboardRead();
        await poll;
    }
    assert.equal(f.frames.length, 0);
    assert.equal(textReads, 0);
    assert.deepEqual(contentReads, []);
    assert.equal(t28Outages(logs).length, 1);
    assert.ok(t28Outages(logs)[0].startsWith('clipmonger: '));
    assert.ok(!logs.some(line => line.includes(text)));
    mimeRead = () => ['text/plain'];
    await f.poll();
    assert.deepEqual(flags(f.frames), [true]);
    mimeRead = () => { throw new Error('gone'); };
    await f.poll();
    await f.poll();
    assert.equal(t28Outages(logs).length, 2, 'a successful listing re-arms the log');
});
t28Unlisted('a failed St listing still sees the password mark in Mutter\'s list', async (f) => {
    mimeRead = () => Promise.reject(new Error('no list'));
    nativeMimeTypes = ['text/plain', PASSWORD_HINT_MIME];
    await f.poll();
    assert.equal(textReads, 0);
    assert.equal(f.frames.length, 1);
    assert.equal(f.frames[0].params.event.sensitive, true);
    assert.ok(!f.frames[0].params.payloads || Object.keys(f.frames[0].params.payloads).length === 0);
});
t28Unlisted('a failed St listing captures by Mutter\'s list', async (f, logs) => {
    mimeRead = () => Promise.reject(new Error('no list'));
    nativeMimeTypes = ['text/plain', 'image/png'];
    await f.poll();
    assert.deepEqual(contentReads, ['image/png']);
    assert.deepEqual(Object.keys(payloadMap(f.frames[0].params.payloads)).sort(), ['image/png', 'text/plain']);
    assert.equal(t28Outages(logs).length, 0);
});
// The monotonic clock stops while the computer is suspended; the wall clock does not.
for (const [name, monotonicMinutes, wallMinutes, released] of [
    ['a suspend counts towards the hour', 1, 121, true],
    ['a small clock correction keeps protection', 59, 63, false],
    ['a clock jump within the hour keeps protection', 10, 20, false],
    ['a clock set back cannot extend the hour', 60, 60 - 24 * 60, true],
]) {
    for (const refusal of ['password hash', 'unidentified password']) {
        test(`t28 D ${refusal}: ${name}`, async () => {
            const f = fixture();
            const glib = globalThis.__captureShell.GLib;
            const monotonic = glib.get_monotonic_time;
            const real = glib.get_real_time;
            let now = 1_000_000;
            let wall = 1_700_000_000_000_000;
            glib.get_monotonic_time = () => now;
            glib.get_real_time = () => wall;
            try {
                text = 'synthetic suspended password';
                if (refusal === 'unidentified password')
                    textRead = done => done(null);
                mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
                await f.poll();
                textRead = done => done(text);
                now += monotonicMinutes * 60_000_000;
                wall += wallMinutes * 60_000_000;
                mimeRead = () => ['text/plain'];
                ownerChanged();
                await f.poll();
                assert.equal(copies(f.frames).length, released ? 2 : 1);
            }
            finally {
                glib.get_monotonic_time = monotonic;
                glib.get_real_time = real;
                f.relay.stop();
            }
        });
    }
}
const t28Structured = ['application/json', 'application/xml', 'image/svg+xml', 'application/ld+json',
    'Application/Atom+XML; charset=utf-8'];
const t28Configured = () => new PollDiff({ formats: ['text/plain', 'image/png', ...t28Structured] });
async function t28Arm(f) {
    textRead = done => done(null);
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    await f.poll();
    textRead = done => done(text);
    assert.equal(f.frames.length, 1);
}
for (const mime of t28Structured) {
    test(`t28 G an armed refusal keeps out a copy offering only ${mime}`, async () => {
        const f = fixture(false, t28Configured());
        try {
            await t28Arm(f);
            mimeRead = () => [mime];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
            assert.deepEqual(contentReads, []);
        }
        finally {
            f.relay.stop();
        }
    });
    test(`t28 G a password hash keeps ${mime} out of a copy without text`, async () => {
        const f = fixture(false, t28Configured());
        try {
            text = 'synthetic structured password';
            mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
            await f.poll();
            mimeRead = () => [mime, 'image/png'];
            ownerChanged();
            await f.poll();
            assert.deepEqual(contentReads, ['image/png']);
            assert.deepEqual(Object.keys(payloadMap(f.frames.at(-1).params.payloads)), ['image/png']);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t28 G an unconfigured svg drawing still reports its picture while armed', async () => {
    const f = fixture(false, new PollDiff({ formats: ['text/plain', 'image/png'] }));
    try {
        await t28Arm(f);
        mimeRead = () => ['image/svg+xml', 'image/png'];
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.deepEqual(Object.keys(payloadMap(f.frames[1].params.payloads)), ['image/png']);
    }
    finally {
        f.relay.stop();
    }
});
for (const mime of ['text/html', 'text/rtf', 'application/json']) {
    test(`t28 F a marked copy offering only ${mime} arms the refusal without a read`, async () => {
        const f = fixture(false, t28Configured());
        try {
            mimeRead = () => [mime, PASSWORD_HINT_MIME];
            await f.poll();
            assert.equal(textReads, 0);
            assert.deepEqual(contentReads, []);
            assert.equal(copies(f.frames).length, 1);
            mimeRead = () => ['text/plain'];
            ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, 1);
            assert.equal(textReads, 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t28 F a marked picture arms nothing', async () => {
    const f = fixture(false, t28Configured());
    try {
        mimeRead = () => ['image/png', PASSWORD_HINT_MIME];
        await f.poll();
        mimeRead = () => ['text/plain'];
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.deepEqual(Object.keys(payloadMap(f.frames[1].params.payloads)), ['text/plain']);
    }
    finally {
        f.relay.stop();
    }
});
for (const signals of [false, true]) {
    test(`t28 H ${signals ? 'with owner signals an unreadable password keeps its first hour'
        : 'without owner signals the hour runs from when an unreadable password was last seen'}`, async () => {
        const f = fixture(!signals);
        const glib = globalThis.__captureShell.GLib;
        const monotonic = glib.get_monotonic_time;
        let now = 1_000_000;
        glib.get_monotonic_time = () => now;
        const warn = console.warn;
        const warnings = [];
        console.warn = message => warnings.push(String(message));
        try {
            textRead = done => done(null);
            mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
            for (let poll = 0; poll < 3; poll++)
                await f.poll();
            // A second password with the same formats looks no different here.
            now += 59 * 60_000_000;
            await f.poll();
            assert.equal(warnings.filter(m => m.includes('refusal armed')).length, 1);
            now += 2 * 60_000_000;
            textRead = done => done(text);
            mimeRead = () => ['text/plain'];
            if (signals)
                ownerChanged();
            await f.poll();
            assert.equal(copies(f.frames).length, signals ? 2 : 1);
        }
        finally {
            console.warn = warn;
            glib.get_monotonic_time = monotonic;
            f.relay.stop();
        }
    });
}
test('t28 C1 a bare text/plain copy is read through the bounded transfer', async () => {
    const f = fixture(false, new PollDiff({ maxBytes: 64 }));
    const huge = new Uint8Array(4096).fill(0x61);
    const reads = [];
    textRead = done => done('a'.repeat(huge.length));
    boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
        reads.push([target, bound]);
        stream.write(huge.subarray(0, bound));
        done(null, { ok: true });
    };
    try {
        await f.poll();
        assert.deepEqual(reads, [['text/plain', 65]]);
        assert.equal(textReads, 0);
        assert.deepEqual(f.frames[0].params.event.truncated, ['text/plain']);
    }
    finally {
        f.relay.stop();
    }
});
const MIB = 1024 * 1024;
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const largeImage = (fill) => new Uint8Array(3 * MIB).fill(fill);
test('t28 C2 a large image is hashed in pieces with main loop turns between them', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    contentBytes = largeImage(1);
    let turns = 0;
    let running = true;
    const tick = () => { turns++; if (running)
        setImmediate(tick); };
    setImmediate(tick);
    const at = [];
    onChecksumUpdate = () => at.push(turns);
    try {
        await f.poll();
        assert.deepEqual(checksumUpdates, [MIB, MIB, MIB]);
        assert.ok(at[0] < at[1] && at[1] < at[2], `updates in turns ${at}`);
        const eof = copies(f.frames).filter(frame => frame.method === 'blob.put').at(-1);
        assert.equal(eof.params.sha256, sha256(contentBytes));
    }
    finally {
        running = false;
        f.relay.stop();
    }
});
test('t28 C2 stopping the relay while hashing reports nothing and leaves no sources', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    contentBytes = largeImage(1);
    onChecksumUpdate = () => { if (checksumUpdates.length === 1)
        setImmediate(() => f.relay.stop()); };
    await f.poll();
    assert.equal(f.frames.length, 0);
    assert.equal(timers.size, 0);
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(checksumUpdates, [MIB]);
    assert.deepEqual(missingRemovals, []);
});
test('t28 C2 an owner change while hashing discards the old result', async () => {
    const f = fixture();
    mimeRead = () => ['image/png'];
    contentBytes = largeImage(1);
    const next = largeImage(2);
    onChecksumUpdate = () => {
        if (checksumUpdates.length === 1)
            setImmediate(() => { contentBytes = next; ownerChanged(); });
    };
    try {
        await f.poll();
        assert.equal(f.frames.length, 0);
        await f.poll();
        assert.equal(f.frames.filter(frame => frame.method === 'capture.report').length, 1);
        const eof = f.frames.filter(frame => frame.method === 'blob.put').at(-1);
        assert.equal(eof.params.sha256, sha256(next));
    }
    finally {
        f.relay.stop();
    }
});
test('t28 C2 a large password keeps its identity across the pieces', async () => {
    const f = fixture();
    let secret = largeImage(0x61);
    boundedTransfer = (_t, _m, bound, stream, _c, done) => {
        stream.write(secret.subarray(0, bound));
        done(null, { ok: true });
    };
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        mimeRead = () => ['text/plain'];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).length, 1, 'the re-offered secret stays out');
        secret = largeImage(0x62);
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).filter(frame => frame.method === 'capture.report').length, 2);
        const eof = copies(f.frames).filter(frame => frame.method === 'blob.put').at(-1);
        assert.equal(eof.params.sha256, sha256(secret));
    }
    finally {
        f.relay.stop();
    }
});
test('t28 C3 an unchanged Office copy has its text decoded once', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', 'application/x-openoffice-objectdescriptor-xml'];
    text = 'synthetic office text';
    const decode = TextDecoder.prototype.decode;
    let decodes = 0;
    TextDecoder.prototype.decode = function (...args) {
        const value = decode.apply(this, args);
        if (value === text)
            decodes++;
        return value;
    };
    try {
        for (let poll = 0; poll < 3; poll++)
            await f.poll();
        assert.equal(decodes, 1);
    }
    finally {
        TextDecoder.prototype.decode = decode;
        f.relay.stop();
    }
});
test('pin: window ids come from the GTK app id, WM_CLASS class and instance and the executable', () => {
    const window = { get_gtk_application_id: () => 'gtk-id', get_wm_class: () => 'class',
        get_wm_class_instance: () => 'instance', get_pid: () => 42 };
    assert.deepEqual(windowAppIds(window), ['gtk-id', 'class', 'instance', 'soffice.bin']);
    assert.deepEqual(windowAppIds(null), []);
});
test('pin: a window identity that cannot be read leaves the others', () => {
    const gone = () => { throw new Error('gone'); };
    const window = { get_gtk_application_id: () => 'gtk-id', get_wm_class: () => 'class',
        get_wm_class_instance: () => 'instance', get_pid: () => 42 };
    assert.deepEqual(windowAppIds({ ...window, get_gtk_application_id: gone }), ['class', 'instance', 'soffice.bin']);
    assert.deepEqual(windowAppIds({ ...window, get_wm_class: gone }), ['gtk-id', 'soffice.bin']);
    assert.deepEqual(windowAppIds({ ...window, get_pid: gone }), ['gtk-id', 'class', 'instance']);
    for (const get_pid of [undefined, () => 0, () => -1])
        assert.deepEqual(windowAppIds({ ...window, get_pid }), ['gtk-id', 'class', 'instance']);
});
test('pin: with owner signals a denylisted window sends nothing and another window is sent', async () => {
    const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
    const focus = (name) => {
        focusWindow = { get_title: () => name, get_wm_class: () => name };
        for (const changed of [...focusHandlers.values()])
            changed();
    };
    try {
        focus('private-editor');
        text = 'synthetic private copy';
        ownerChanged();
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 0);
        focus('other-editor');
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 0, 'the refused copy stays refused after the focus moves');
        text = 'synthetic allowed copy';
        ownerChanged();
        await f.poll();
        assert.equal(t34Sent(f.frames).length, 1);
        const payloads = payloadMap(t34Sent(f.frames)[0].params.payloads);
        assert.equal(Buffer.from(payloads['text/plain'], 'base64').toString(), text);
    }
    finally {
        f.relay.stop();
    }
});
test('t28 F a marked copy of configured JSON alone arms the refusal in strict mode', async () => {
    const f = fixture(false, new PollDiff({ strict: true, formats: ['text/plain', 'application/json'] }));
    mimeRead = () => ['application/json', PASSWORD_HINT_MIME];
    try {
        await f.poll();
        mimeRead = () => ['text/plain'];
        ownerChanged();
        await f.poll();
        assert.equal(copies(f.frames).filter(frame => frame.method === 'capture.report' && !frame.params.event.sensitive).length, 0);
    }
    finally {
        f.relay.stop();
    }
});
t28Test('a refused copy does not lend its verdict to the earlier content restored after it', async (t) => {
    t.wait(5000);
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    text = 'synthetic secret';
    await t.copy();
    t.wait(500);
    mimeRead = () => ['text/plain'];
    text = 'synthetic first clipboard';
    await t.copy();
    assert.equal(t26Reports(t.f.frames).filter(payloads => payloads['text/plain'] === text).length, 1);
});
test('a changed poll interval restarts the running poll timer, within bounds', async () => {
    const f = fixture();
    const pollTimers = () => [...timers].filter(([, timer]) => timer.ms !== 1500);
    try {
        const [[first, before]] = pollTimers();
        assert.equal(before.ms, 500);
        f.relay.setPollMs(500);
        assert.deepEqual(pollTimers().map(([id]) => id), [first], 'an unchanged value keeps the timer');
        for (const [set, runs] of [[2000, 2000], [1, 100], [2 ** 40, 60000]]) {
            f.relay.setPollMs(set);
            assert.deepEqual(pollTimers().map(([, timer]) => timer.ms), [runs], `set ${set}`);
        }
        const [[running]] = pollTimers();
        f.relay.setPollMs(120000);
        assert.deepEqual(pollTimers().map(([id]) => id), [running], 'still the longest interval');
        pollTimers()[0][1].fn();
        await new Promise(setImmediate);
        assert.equal(f.frames.length, 1, 'the new timer polls');
        f.relay.stop();
        f.relay.setPollMs(250);
        assert.deepEqual(pollTimers(), [], 'a stopped relay stays stopped');
        f.relay.start();
        assert.deepEqual(pollTimers().map(([, timer]) => timer.ms), [250]);
        assert.deepEqual(missingRemovals, []);
    }
    finally {
        f.relay.stop();
    }
});
for (const [charset, unit] of [['ascii', [255]], ['utf-16le', [0, 0xdc]]]) {
    for (const limited of [false, true]) {
        test(`oversize ${charset} text that fails to convert is never read unbounded, limited=${limited}`, async () => {
            const f = fixture(false, new PollDiff({ maxBytes: limited ? 100 : 3, formatLimits: limited ? { text: 3 } : {} }));
            mimeRead = () => ['text/plain', `text/plain;charset=${charset}`];
            boundedTransfer = (_t, _m, bound, stream, _c, done) => {
                stream.write(Uint8Array.from({ length: bound }, (_, i) => unit[i % unit.length]));
                done(null, { ok: true });
            };
            try {
                await f.poll();
                assert.equal(textReads, 0);
                assert.equal(f.frames.length, 1);
                const params = f.frames[0].params;
                assert.deepEqual(payloadMap(params.payloads), {});
                assert.deepEqual(params.event.offers, [{ mime: 'text/plain', bytes_hint: limited ? 4 : null }]);
                assert.deepEqual(params.event.truncated, limited ? [] : ['text/plain']);
            }
            finally {
                f.relay.stop();
            }
        });
    }
}
test('oversize text that fails to convert stays refused while a password may be re-offered', async () => {
    const f = fixture();
    mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
    text = 'private';
    try {
        await f.poll();
        assert.equal(copies(f.frames).length, 1);
        const before = textReads;
        boundedTransfer = (_t, _m, bound, stream, _c, done) => {
            stream.write(new Uint8Array(bound).fill(255));
            done(null, { ok: true });
        };
        mimeRead = () => ['text/plain', 'text/plain;charset=ascii'];
        ownerChanged();
        for (let poll = 0; poll < 5; poll++)
            await f.poll();
        assert.equal(textReads, before, 'no unbounded read');
        assert.equal(copies(f.frames).length, 1, 'an unidentified copy is not reported');
    }
    finally {
        f.relay.stop();
    }
});
// Emptying the clipboard of a removed clip: the daemon names the content by
// the token the report carried.
function t33Token(frame) { return frame.params.token; }
function t33Empty(f) {
    f.relay.emptyClipboard(() => { text = ''; mimeRead = () => [T26_TEXT]; t26Emit({}); });
}
t26Test('t33 a report names the content it was read from', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const token = t33Token(f.frames[0]);
    assert.equal(typeof token, 'string');
    assert.equal(f.relay.holds(token), true);
});
t26Test('t33 a later copy makes the token stale', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const token = t33Token(f.frames[0]);
    t26Copy([T26_TEXT]);
    assert.equal(f.relay.holds(token), false);
});
t26Test('t33 a token of an earlier run of the extension is stale', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const token = t33Token(f.frames[0]);
    const next = t26Restart(f);
    try {
        assert.equal(next.relay.holds(token), false);
        assert.equal(next.relay.holds(next.relay.clipboardToken()), true);
    }
    finally {
        next.relay.stop();
    }
});
t26Test('t33 the token follows the kept copy of a closed program, also unread', async (f) => {
    await t26Reported(f);
    const token = t33Token(f.frames[0]);
    t26Quit();
    assert.equal(f.relay.holds(token), true);
    await f.poll();
    assert.equal(f.relay.holds(token), true);
    t26Copy([T26_TEXT]);
    assert.equal(f.relay.holds(token), false);
});
t26Test('t33 the token follows a clipboard manager that takes the same copy over', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const token = t33Token(f.frames[0]);
    const value = text;
    for (let owner = 0; owner < 2; owner++) {
        t26Emit({});
        await f.poll();
    }
    assert.equal(f.frames.length, 1, 'the same copy is not reported again');
    assert.equal(f.relay.holds(token), true);
    text = `${value} and more`;
    t26Emit({});
    await f.poll();
    assert.equal(f.relay.holds(token), false, 'other content is another copy');
});
t26Test('t33 a paste of another clip with the same text keeps its own token', async (f) => {
    mimeRead = () => [T26_TEXT, 'text/html'];
    contentRead = (_mime, done) => done({ get_data: () => new TextEncoder().encode('<b>x</b>') });
    t26Emit({});
    await f.poll();
    assert.equal(f.frames.length, 1);
    const rich = t33Token(f.frames[0]);
    // Shell writes through a source of its own.
    mimeRead = () => [T26_TEXT];
    t26Emit(new MemorySource([T26_TEXT]));
    f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
    const pasted = f.relay.clipboardToken();
    for (let poll = 0; poll < 2; poll++) {
        await f.poll();
        assert.equal(f.relay.holds(pasted), true);
        assert.equal(f.relay.holds(rich), false);
    }
});
t26Test('t33 other formats beside the same text are not the same copy', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const token = t33Token(f.frames[0]);
    mimeRead = () => [T26_TEXT, 'text/html'];
    contentRead = (_mime, done) => done({ get_data: () => new TextEncoder().encode('<b>x</b>') });
    t26Emit({});
    await f.poll();
    assert.equal(f.relay.holds(token), false);
});
t26Test('t33 a refused copy is named too, and its kept copy follows', async (f) => {
    t26Copy([T26_TEXT, PASSWORD_HINT_MIME]);
    await f.poll();
    const report = f.frames.find(frame => frame.method === 'capture.report');
    assert.equal(report.params.event.sensitive, true);
    t26Quit();
    assert.equal(f.relay.holds(t33Token(report)), true);
});
t26Test('t33 emptying reports nothing, and the same text copied again is reported', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    const value = text;
    t33Empty(f);
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
    text = value;
    t26Copy([T26_TEXT]);
    await f.poll();
    t26KeptText(f, 2, value);
});
const t34Events = (frames) => frames.filter(frame => frame.method === 'capture.report').map(frame => frame.params.event);
const t34Window = (id) => ({ get_gtk_application_id: () => id });
// Without owner signals a copy may come from either of the last two windows.
for (const oversized of [false, true]) {
    test(`t34 a copy seen across a focus change names each window, oversized=${oversized}`, async () => {
        const f = fixture(true, new PollDiff(oversized ? { maxBytes: 8 } : {}));
        try {
            focusWindow = t34Window('first-editor');
            text = 'one';
            await f.poll();
            focusWindow = t34Window('second-editor');
            text = oversized ? 'far too long' : 'two';
            await f.poll();
            const event = t34Events(f.frames).at(-1);
            assert.deepEqual(event.source_windows, [['second-editor'], ['first-editor']]);
            assert.deepEqual(event.source_apps, ['second-editor', 'first-editor']);
            assert.equal(event.source_app, 'second-editor');
            assert.equal((event.truncated ?? []).length, oversized ? 1 : 0);
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t34 a copy seen in one window sends no window list', async () => {
    const f = fixture(true);
    try {
        focusWindow = t34Window('first-editor');
        text = 'one';
        await f.poll();
        text = 'two';
        await f.poll();
        assert.deepEqual(t34Events(f.frames).map(event => 'source_windows' in event), [false, false]);
    }
    finally {
        f.relay.stop();
    }
});
test('t34 the popup focused at the previous poll is not a second window', async () => {
    const f = fixture(true);
    try {
        focusWindow = { get_title: () => POPUP_TITLE, get_wm_class: () => 'popup-class' };
        await f.poll();
        focusWindow = t34Window('second-editor');
        text = 'two';
        await f.poll();
        assert.equal('source_windows' in t34Events(f.frames).at(-1), false);
    }
    finally {
        f.relay.stop();
    }
});
test('t34 a copy made in the popup and seen in another window names both real windows', async () => {
    const f = fixture();
    try {
        focusWindow = t34Window('first-editor');
        await f.poll();
        focusWindow = { get_title: () => POPUP_TITLE };
        text = 'from the popup';
        ownerChanged();
        focusWindow = t34Window('second-editor');
        await f.poll();
        assert.deepEqual(t34Events(f.frames).at(-1).source_windows, [['second-editor'], ['first-editor']]);
    }
    finally {
        f.relay.stop();
    }
});
const t34Reports = (frames) => copies(frames).filter(frame => frame.method === 'capture.report').map(frame => frame.params);
function t34Denied(name, run) {
    test(`t34 an ignored app: ${name}`, async () => {
        const f = fixture(false, new PollDiff({ denylist: ['private-editor'] }));
        focusWindow = t34Window('private-editor');
        try {
            await run(f);
        }
        finally {
            f.relay.stop();
        }
    });
}
t34Denied('each copy is reported once, with nothing from it', async (f) => {
    ownerChanged();
    await f.poll();
    focusWindow = t34Window('allowed-editor');
    await f.poll();
    await f.poll();
    const reports = t34Reports(f.frames);
    assert.equal(reports.length, 1);
    const { clip, ...event } = reports[0].event;
    assert.deepEqual(event, { origin: 'Clipboard', source_app: null, sensitive: true, refused: 'app', offers: [], initial: false });
    assert.deepEqual(reports[0].payloads, {});
    assert.equal(reports[0].token, f.relay.clipboardToken());
    assert.equal(textReads, 0);
    assert.deepEqual(contentReads, []);
    focusWindow = t34Window('private-editor');
    ownerChanged();
    await f.poll();
    assert.equal(t34Reports(f.frames).length, 2);
});
t34Denied('the copy found at startup is not reported', async (f) => {
    await f.poll();
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 0);
});
t34Denied('a report that could not be sent is sent again, once', async (f) => {
    ownerChanged();
    f.fail();
    await f.poll();
    f.recover();
    f.reconnect();
    await f.poll();
    await f.poll();
    const reports = t34Reports(f.frames);
    assert.equal(reports.length, 2);
    assert.equal(reports[0].report_key, reports[1].report_key);
});
t34Denied('our own paste into it is not reported', async (f) => {
    ownerChanged();
    f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 0);
});
const T34_WAIT = 1600;
const t34Bytes = (value) => new TextEncoder().encode(value);
const t34Payloads = (frames) => t34Reports(frames).map(report => Object.fromEntries(Object.entries(payloadMap(report.payloads)).map(([mime, data]) => [mime, Buffer.from(data, 'base64').toString()])));
function t34Unlisted(name, run, options = {}) {
    test(`t34 unlisted: ${name}`, async () => {
        const diff = new PollDiff(options.diff);
        diff.skipUnlisted = options.skip ?? false;
        const f = fixture(options.noSignal, diff);
        const glib = globalThis.__captureShell.GLib;
        const monotonic = glib.get_monotonic_time;
        let now = 0;
        glib.get_monotonic_time = () => now;
        const offered = { 'text/plain': t34Bytes('unlisted text') };
        const asked = [];
        boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
            asked.push([target, bound]);
            const bytes = offered[target];
            if (bytes === 'silent')
                return;
            if (bytes)
                stream.write(bytes.subarray(0, bound));
            // A format the owner does not have, as an X11 owner answers.
            done(null, bytes ? { ok: true } : { error: new IOErrorEnum({ code: IOErrorEnum.NOT_FOUND, message: 'not found' }) });
        };
        mimeRead = () => Promise.reject(new Error('no list'));
        const wait = (ms) => { now += ms * 1000; };
        try {
            await run({ f, offered, asked, wait, settle: async () => { await f.poll(); wait(T34_WAIT); await f.poll(); } });
        }
        finally {
            glib.get_monotonic_time = monotonic;
            f.relay.stop();
        }
    });
}
t34Unlisted('ordinary text is stored once, and only after the listing timeout', async (t) => {
    ownerChanged();
    await t.f.poll();
    t.wait(1400);
    await t.f.poll();
    assert.deepEqual(t.asked, []);
    assert.equal(t.f.frames.length, 0);
    t.wait(200);
    await t.f.poll();
    assert.equal(t.asked[0][0], PASSWORD_HINT_MIME, 'the password mark is asked for first');
    assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'unlisted text' }]);
    const asked = t.asked.length;
    t.wait(T34_WAIT);
    await t.f.poll();
    await t.f.poll();
    assert.equal(t.asked.length, asked, 'the copy is not read again');
    assert.equal(t.f.frames.length, 1);
});
t34Unlisted('pictures and other configured formats are read by name', async (t) => {
    t.offered['image/png'] = new Uint8Array([1, 2, 3]);
    t.offered['text/html'] = t34Bytes('<b>unlisted</b>');
    ownerChanged();
    await t.settle();
    assert.deepEqual(Object.keys(t34Payloads(t.f.frames)[0]).sort(), ['image/png', 'text/html', 'text/plain']);
});
t34Unlisted('a text offered only as UTF8_STRING is stored', async (t) => {
    delete t.offered['text/plain'];
    t.offered['UTF8_STRING'] = t34Bytes('old program');
    ownerChanged();
    await t.settle();
    assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'old program' }]);
});
t34Unlisted('with the setting on nothing is asked for', async (t) => {
    ownerChanged();
    await t.settle();
    t.wait(60000);
    await t.f.poll();
    assert.deepEqual(t.asked, []);
    assert.equal(textReads, 0);
    assert.equal(copies(t.f.frames).length, 0);
}, { skip: true });
for (const skip of [false, true]) {
    t34Unlisted(`a marked password whose formats arrive late is refused, skip=${skip}`, async (t) => {
        ownerChanged();
        await t.f.poll();
        t.wait(1000);
        mimeRead = () => ['text/plain', PASSWORD_HINT_MIME];
        await t.f.poll();
        assert.equal(copies(t.f.frames).length, 1);
        assert.equal(t34Reports(t.f.frames)[0].event.sensitive, true);
        assert.deepEqual(t34Payloads(t.f.frames), [{}]);
    }, { skip });
}
for (const [shape, mark] of [['its usual value', t34Bytes('secret')], ['a trailing newline', t34Bytes('secret\n')], ['another value', t34Bytes('yes')]]) {
    t34Unlisted(`a password mark read by name with ${shape} refuses the copy`, async (t) => {
        t.offered[PASSWORD_HINT_MIME] = mark;
        t.offered['image/png'] = new Uint8Array([1, 2, 3]);
        ownerChanged();
        await t.settle();
        assert.equal(copies(t.f.frames).length, 1);
        assert.equal(t34Reports(t.f.frames)[0].event.sensitive, true);
        assert.deepEqual(t34Payloads(t.f.frames), [{}]);
        assert.ok(!t.asked.some(([target]) => target === 'image/png'));
        await t.f.poll();
        assert.equal(copies(t.f.frames).length, 1);
        // The same secret offered again without its mark stays out.
        mimeRead = () => ['text/plain'];
        textRead = done => done('unlisted text');
        ownerChanged();
        await t.f.poll();
        assert.equal(copies(t.f.frames).length, 1);
    });
}
t34Unlisted('an unanswered request for the password mark reads nothing', async (t) => {
    t.offered[PASSWORD_HINT_MIME] = 'silent';
    ownerChanged();
    await t.f.poll();
    t.wait(T34_WAIT);
    const poll = t.f.poll();
    for (let i = 0; i < 20; i++)
        await Promise.resolve();
    const watchdog = [...timers].find(([, timer]) => timer.ms === 1500);
    assert.ok(watchdog, 'the request has a watchdog');
    timers.delete(watchdog[0]);
    watchdog[1].fn();
    await poll;
    assert.deepEqual(t.asked.map(([target]) => target), [PASSWORD_HINT_MIME]);
    assert.equal(copies(t.f.frames).length, 0);
    delete t.offered[PASSWORD_HINT_MIME];
    await t.f.poll();
    assert.equal(copies(t.f.frames).length, 1);
});
/** Answers each named request the way one kind of source does. */
function t34Source(t, absent) {
    boundedTransfer = (_type, target, bound, stream, _cancel, done) => {
        t.asked.push([target, bound]);
        const bytes = t.offered[target];
        const answer = bytes instanceof Uint8Array ? { bytes, ok: true } : absent(target);
        if (answer.bytes)
            stream.write(answer.bytes.subarray(0, bound));
        done(null, answer);
    };
}
const t34Error = (code, message) => ({ error: new IOErrorEnum({ code, message }) });
for (const [kind, answer] of [
    ['a Wayland client', { ok: true }],
    ['an X11 owner', t34Error(IOErrorEnum.NOT_FOUND, 'Could not find data type')],
    ['the kept copy', t34Error(IOErrorEnum.FAILED, 'Mimetype not in selection')],
]) {
    t34Unlisted(`${kind} without a password mark has its text stored`, async (t) => {
        t34Source(t, () => answer);
        ownerChanged();
        await t.settle();
        assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'unlisted text' }]);
    });
}
for (const [kind, answer] of [
    ['an X11 owner', t34Error(IOErrorEnum.NOT_FOUND, 'Could not find data type')],
    ['the kept copy', t34Error(IOErrorEnum.FAILED, 'Mimetype not in selection')],
]) {
    t34Unlisted(`${kind} with an empty password mark has nothing stored`, async (t) => {
        t.offered[PASSWORD_HINT_MIME] = new Uint8Array();
        t34Source(t, () => answer);
        ownerChanged();
        await t.settle();
        await t.f.poll();
        assert.equal(t.f.frames.length, 1);
        assert.equal(t34Reports(t.f.frames)[0].event.sensitive, true);
        assert.deepEqual(t34Payloads(t.f.frames), [{}]);
    });
}
for (const [shape, answer] of [
    ['fails', t34Error(IOErrorEnum.FAILED, 'Broken pipe')],
    ['is cancelled', t34Error(IOErrorEnum.CANCELLED, 'Operation was cancelled')],
    ['throws another error', { error: new Error('Mimetype not in selection') }],
    ['reports no success', { ok: false }],
]) {
    t34Unlisted(`a password mark request that ${shape} stores nothing`, async (t) => {
        t34Source(t, target => target === PASSWORD_HINT_MIME ? answer : { ok: true });
        ownerChanged();
        await t.settle();
        await t.f.poll();
        assert.deepEqual([...new Set(t.asked.map(([target]) => target))], [PASSWORD_HINT_MIME]);
        assert.equal(textReads, 0);
        assert.equal(copies(t.f.frames).length, 0);
        // A later poll asks again and can settle it.
        t34Source(t, () => ({ ok: true }));
        await t.f.poll();
        assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'unlisted text' }]);
    });
}
t34Unlisted('an owner that answers every name is not marked, and only its text is read', async (t) => {
    const content = t34Bytes('unlisted text');
    t34Source(t, () => ({ bytes: content, ok: true }));
    t.offered['text/plain'] = content;
    ownerChanged();
    await t.settle();
    await t.f.poll();
    assert.equal(t.f.frames.length, 1);
    assert.equal(t34Reports(t.f.frames)[0].event.sensitive, false);
    assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'unlisted text' }]);
    assert.ok(!t.asked.some(([target]) => /html|png|rtf|uri/.test(target)));
    assert.equal(t.asked.filter(([target]) => target === 'application/x-clipmonger-probe').length, 1);
});
t34Unlisted('a password manager that marks its copy has nothing stored', async (t) => {
    t.offered[PASSWORD_HINT_MIME] = t34Bytes('secret');
    ownerChanged();
    await t.settle();
    await t.f.poll();
    assert.equal(t.f.frames.length, 1);
    assert.equal(t34Reports(t.f.frames)[0].event.sensitive, true);
    assert.deepEqual(t34Payloads(t.f.frames), [{}]);
    assert.ok(!t.asked.some(([target]) => target === 'application/x-clipmonger-probe'));
});
t34Unlisted('an unknown answer to the made-up name reads nothing', async (t) => {
    t.offered[PASSWORD_HINT_MIME] = t34Bytes('unlisted text');
    t34Source(t, () => t34Error(IOErrorEnum.FAILED, 'Broken pipe'));
    ownerChanged();
    await t.settle();
    await t.f.poll();
    assert.ok(t.asked.every(([target]) => target === PASSWORD_HINT_MIME || target === 'application/x-clipmonger-probe'));
    assert.equal(textReads, 0);
    assert.equal(copies(t.f.frames).length, 0);
});
for (const [shape, mark, stored] of [['no bytes object', null, 0], ['empty bytes', new Uint8Array(), 1]]) {
    t34Unlisted(`without bounded transfers, a mark answered with ${shape} stores ${stored}`, async (t) => {
        boundedTransfer = null;
        contentRead = (mime, done) => done(mime === PASSWORD_HINT_MIME
            ? mark && { get_data: () => mark }
            : mime === 'text/plain' ? { get_data: () => t34Bytes('unlisted text') } : { get_data: () => new Uint8Array() });
        textRead = done => done('unlisted text');
        ownerChanged();
        await t.settle();
        assert.equal(copies(t.f.frames).length, stored);
    });
}
t34Unlisted('a new owner waits for its own timeout', async (t) => {
    ownerChanged();
    await t.f.poll();
    t.wait(T34_WAIT);
    ownerChanged();
    await t.f.poll();
    assert.deepEqual(t.asked, []);
    t.wait(T34_WAIT);
    await t.f.poll();
    assert.equal(t.f.frames.length, 1);
});
t34Unlisted('an owner that changes while the mark is asked for is not read', async (t) => {
    const transfer = boundedTransfer;
    boundedTransfer = (...args) => { ownerChanged(); transfer(...args); };
    ownerChanged();
    await t.settle();
    assert.deepEqual(t.asked.map(([target]) => target), [PASSWORD_HINT_MIME]);
    assert.equal(t.f.frames.length, 0);
});
t34Unlisted('a listing that answers again takes over', async (t) => {
    ownerChanged();
    await t.f.poll();
    mimeRead = () => ['text/plain'];
    textRead = done => done('listed text');
    delete t.offered['text/plain'];
    t.offered['text/plain'] = t34Bytes('listed text');
    await t.f.poll();
    assert.equal(t.f.frames.length, 1);
    mimeRead = () => Promise.reject(new Error('no list'));
    t.wait(T34_WAIT);
    await t.f.poll();
    t.wait(T34_WAIT);
    await t.f.poll();
    assert.equal(t.f.frames.length, 1, 'a handled copy is left alone');
});
t34Unlisted('a denylisted program is refused and only the mark is asked for', async (t) => {
    focusWindow = t34Window('private-editor');
    ownerChanged();
    await t.settle();
    await t.f.poll();
    assert.deepEqual(t.asked.map(([target]) => target), [PASSWORD_HINT_MIME]);
    assert.equal(t.f.frames.length, 1);
    assert.equal(t34Reports(t.f.frames)[0].event.refused, 'app');
}, { diff: { denylist: ['private-editor'] } });
t34Unlisted('strict mode asks for plain text only', async (t) => {
    t.offered['image/png'] = new Uint8Array([1, 2, 3]);
    t.offered['text/html'] = t34Bytes('<b>unlisted</b>');
    ownerChanged();
    await t.settle();
    assert.ok(t.asked.every(([target]) => target === PASSWORD_HINT_MIME || !/html|png|rtf|uri/.test(target)));
    assert.deepEqual(t34Payloads(t.f.frames), [{ 'text/plain': 'unlisted text' }]);
}, { diff: { strict: true } });
t34Unlisted('the size cap applies', async (t) => {
    ownerChanged();
    await t.settle();
    assert.deepEqual(t34Reports(t.f.frames)[0].event.truncated, ['text/plain']);
    assert.deepEqual(t34Payloads(t.f.frames), [{}]);
}, { diff: { maxBytes: 4 } });
t34Unlisted('an empty list is an empty copy', async (t) => {
    mimeRead = () => [];
    ownerChanged();
    await t.settle();
    assert.deepEqual(t.asked, []);
    assert.deepEqual(nothingSent(t.f.frames), ['emptied']);
});
t34Unlisted('without owner signals nothing is read', async (t) => {
    await t.settle();
    t.wait(60000);
    await t.f.poll();
    assert.deepEqual(t.asked, []);
    assert.equal(copies(t.f.frames).length, 0);
}, { noSignal: true });
test('t34 the setting is off only when the daemon says so', () => {
    const skips = (privacy) => mergeConfig({ privacy }).privacy.skip_unlisted_types;
    assert.equal(skips({ denylist: [] }), true, 'an older daemon');
    assert.equal(skips({ skip_unlisted_types: 'no' }), true);
    assert.equal(skips({ skip_unlisted_types: true }), true);
    assert.equal(skips({ skip_unlisted_types: false }), false);
});
test('t34 the daemon setting reaches the capture poll', async () => {
    const f = await extensionFixture();
    const { extension, relays } = f;
    extension.enable();
    try {
        for (const skip of [false, true]) {
            relays[0].ipc.onConfig({ privacy: { denylist: [], skip_unlisted_types: skip } });
            assert.equal(relays[0].diff.skipUnlisted, skip);
        }
    }
    finally {
        extension.disable();
    }
});
// A copy judged only after its program quit: the focus has moved on by then.
function focusProgram(name) {
    focusWindow = name === null ? null : { get_wm_class: () => name };
}
const t39Sources = (frames) => frames.filter(f => f.method === 'capture.report')
    .map(f => f.params.event).filter(event => event.refused !== 'app')
    .map(event => event.source_app ?? event.source_apps ?? null);
const t39Named = (frames) => frames.filter(f => f.method === 'capture.report')
    .flatMap(f => f.params.event.source_apps ?? []);
const t39Denylist = () => new PollDiff({ denylist: ['private-editor'] });
t26Test('t39 a copy of an ignored program that quit unjudged is not stored', async (f) => {
    focusProgram('private-editor');
    t26Copy([T26_TEXT]);
    focusProgram('allowed-editor');
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(t34Sent(f.frames).length, 0);
}, t39Denylist);
t26Test('t39 a copy of a program that quit unjudged is stored under its name', async (f) => {
    focusProgram('writer');
    t26Copy([T26_TEXT]);
    focusProgram('other');
    t26Quit();
    await f.poll();
    await f.poll();
    assert.deepEqual(t26Reports(f.frames), [{ 'text/plain': text }]);
    assert.deepEqual(t39Named(f.frames), ['writer']);
}, t39Denylist);
for (const [name, ignored, stored] of [
    ['with an ignore list is not stored', ['private-editor'], 0],
    ['without an ignore list is stored without a name', [], 1],
])
    t26Test(`t39 a quit copy of an unknown program ${name}`, async (f) => {
        focusProgram(null);
        t26Copy([T26_TEXT]);
        focusProgram('allowed-editor');
        t26Quit();
        await f.poll();
        await f.poll();
        assert.equal(t26Reports(f.frames.filter(frame => frame.params.event.refused !== 'app')).length, stored);
        assert.deepEqual(t39Named(f.frames), []);
        assert.equal(t39Sources(f.frames).includes('allowed-editor'), false);
    }, () => new PollDiff({ denylist: ignored }));
t26Test('t39 a handled copy of an unknown program adds no refusal when it quits', async (f) => {
    focusProgram(null);
    t26Copy([T26_TEXT]);
    f.relay.diff.denylist = [];
    await f.poll();
    f.relay.diff.denylist = ['private-editor'];
    t26Quit();
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
});
async function logged(run) {
    const messages = [];
    const log = console.log;
    console.log = message => messages.push(String(message));
    try {
        await run();
    }
    finally {
        console.log = log;
    }
    return messages;
}
test('a missing or unreachable daemon is logged once until the state changes', async () => {
    const gio = globalThis.__captureShell.Gio;
    const names = ['File', 'SocketClient', 'UnixSocketAddress'];
    const saved = new Map(names.map(name => [name, gio[name]]));
    let present = false;
    Object.assign(gio, {
        File: { new_for_path: (path) => ({ load_contents: () => [present,
                    new TextEncoder().encode(path.endsWith('/token') ? 'test-token' : '{"socket":"/test/socket"}')] }) },
        UnixSocketAddress: { new: (path) => path },
        SocketClient: class {
            connect_async(_address, _cancel, done) { queueMicrotask(() => done(this, null)); }
            connect_finish() { throw new Error('connection refused'); }
        },
    });
    const ipc = new IpcClient('/test/profile');
    const client = ipc;
    try {
        const messages = await logged(async () => {
            await client.connect();
            await client.connect();
            present = true;
            await client.connect();
            await client.connect();
            present = false;
            await client.connect();
            await client.connect();
        });
        assert.deepEqual(messages, ['clipmonger: daemon not discovered (no rendezvous/token)',
            'clipmonger: connect failed: connection refused', 'clipmonger: daemon not discovered (no rendezvous/token)']);
    }
    finally {
        ipc.disable();
        for (const [name, value] of saved)
            gio[name] = value;
    }
});
test('a refused hello is logged once, and a later success ends that state', async () => {
    const ipc = new IpcClient();
    const client = ipc;
    let refusal = 'auth_failed';
    client.request = async () => { if (refusal)
        throw new Error(refusal); return {}; };
    ipc.relay.handleHelloOk = () => { };
    ipc.relay.handleHelloError = () => { };
    try {
        const messages = await logged(async () => {
            await client.sendHello();
            await client.sendHello();
            refusal = null;
            await client.sendHello();
            refusal = 'auth_failed';
            await client.sendHello();
            await client.sendHello();
        });
        assert.equal(messages.length, 3);
        assert.equal(messages.filter(message => message.includes('hello failed: auth_failed')).length, 2);
        assert.match(messages[1], /connected to daemon/);
    }
    finally {
        ipc.disable();
    }
});
test('a copy, and its owner quitting, write no log line naming a program', async () => {
    const f = fixture();
    focusWindow = { get_gtk_application_id: () => 'org.example.Private', get_wm_class: () => 'private-program' };
    try {
        const messages = await logged(async () => {
            t26Copy(T26_RICH);
            await f.poll();
            t26Quit();
            await f.poll();
        });
        assert.equal(f.frames.length, 1);
        assert.deepEqual(messages.filter(message => !message.startsWith('clipmonger: clipboard read (')), []);
    }
    finally {
        f.relay.stop();
    }
});
function nothingSent(frames) {
    return frames.filter(f => f.method === 'capture.report').map(f => f.params.event.nothing);
}
t26Test('an emptied clipboard is reported once per owner, with nothing of it', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Copy([]);
    await f.poll();
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'emptied']);
    const { event, payloads } = f.frames[1].params;
    assert.deepEqual([event.offers, event.truncated, event.sensitive, event.initial], [[], [], false, false]);
    assert.deepEqual(payloads, {});
    t26Copy([T26_TEXT]);
    await f.poll();
    assert.equal(f.frames.length, 3, 'the same text copied again is reported');
});
t26Test('a copy with no format to take is reported as unsupported', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Copy(['application/x-private']);
    await f.poll();
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'unsupported']);
});
t26Test('a copy whose formats are never listed is reported as unsupported', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    nativeMimeTypes = null;
    mimeRead = () => null;
    t26Emit({});
    await f.poll();
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'unsupported']);
});
t26Test('formats left out for a remembered password are reported too', async (f) => {
    t26Copy([T26_TEXT, PASSWORD_HINT_MIME]);
    await f.poll();
    t26Copy(['text/html']);
    await f.poll();
    t26Copy([]);
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'unsupported', 'emptied']);
});
t26Test('what was already there at the start is not reported as nothing', async (f) => {
    mimeRead = () => [];
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 0);
});
t26Test('our own write is never reported as nothing', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Copy(['image/x-unconfigured']);
    f.relay.markSelfWrite([{ mime: 'image/x-unconfigured', bytes: new Uint8Array([1]) }]);
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
});
// Without owner signals only the content shows whether our write is still there.
function unsignalledTest(name, run) {
    test(`without owner signals ${name}`, async () => {
        const diff = new PollDiff();
        const f = fixture(true, diff);
        try {
            f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
            await f.poll();
            assert.equal(f.frames.length, 0, 'our own write');
            await run(f, diff);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const same of [false, true]) {
    test(`t65 item1 ${same ? 'pin: ' : ''}private re-offer after our write, same content=${same}`, async () => {
        const f = fixture(true);
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            text = 'synthetic private value';
            await f.poll();
            const privateText = text;
            if (!same)
                text = 'synthetic history value';
            f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
            mimeRead = () => ['text/plain;charset=utf-8'];
            text = privateText;
            const reads = textReads;
            await f.poll();
            await f.poll();
            assert.equal(textReads - reads, 2, 'one identity read per fallback poll');
            assert.equal(f.frames.length, same ? 1 : 2, 'only a verified own write may hide the refusal');
            if (!same) {
                const { event, payloads } = f.frames[1].params;
                assert.equal(event.nothing, 'unsupported');
                assert.deepEqual(event.offers, []);
                assert.deepEqual(payloads, {});
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const changed of [false, true]) {
    test(`t65 item2 ${changed ? 'pin: ' : ''}own write survives denylist block, changed=${changed}`, async () => {
        const diff = new PollDiff();
        const f = fixture(true, diff);
        const now = Date.now;
        let time = now();
        Date.now = () => time;
        try {
            f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
            await f.poll();
            diff.denylist = ['private-editor'];
            await f.poll();
            const reads = textReads;
            time += 6000;
            if (changed)
                text = 'synthetic replacement copy';
            await f.poll();
            assert.equal(textReads, reads, 'capture stays off');
            assert.equal(f.frames.length, 0, 'capture stays off');
            diff.denylist = [];
            await f.poll();
            await f.poll();
            assert.equal(f.frames.length, changed ? 1 : 0, 'an unchanged own write is not a new copy');
            if (changed) {
                const event = f.frames[0].params.event;
                assert.equal(event.source_app, null, 'unknown focus must remain unknown');
                assert.equal(event.sensitive, false);
            }
        }
        finally {
            Date.now = now;
            f.relay.stop();
        }
    });
}
for (const interruption of ['exit', 'stop', 'replace']) {
    for (const startup of [false, true]) {
        test(`t65 item3 interrupted password identity reports a private skip, ${interruption}, startup=${startup}`, async () => {
            const cancelled = interruption !== 'exit';
            const f = fixture();
            let next = f.relay;
            let release = () => { };
            try {
                if (!startup) {
                    await f.poll();
                    f.frames.length = 0;
                }
                mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
                if (!startup)
                    ownerChanged();
                textRead = done => { release = done; };
                const pending = f.poll();
                await Promise.resolve();
                assert.equal(textReads, startup ? 1 : 2, 'the password identity read has started');
                if (cancelled)
                    f.relay.stop();
                else {
                    for (const handler of selectionHandlers.values())
                        handler(nativeSelection, 1, null);
                }
                release(null);
                await pending;
                assert.equal(f.frames.length, cancelled ? 0 : 1, 'stopped relays deliver only after restart');
                if (cancelled) {
                    mimeRead = () => ['image/png'];
                    if (interruption === 'replace')
                        next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
                    next.start();
                    await next.pollOnce();
                }
                const privateFrames = f.frames.filter(frame => frame.params.event?.sensitive);
                assert.equal(privateFrames.length, 1, 'the interrupted password is counted once');
                const { event, payloads } = privateFrames[0].params;
                assert.deepEqual(event.offers, []);
                assert.deepEqual(payloads, {});
                assert.equal(event.source_app, null);
                assert.equal(event.initial, startup);
                mimeRead = () => ['image/png'];
                await next.pollOnce();
                assert.equal(f.frames.filter(frame => frame.params.event?.sensitive).length, 1);
            }
            finally {
                release(null);
                next.stop();
                f.relay.stop();
            }
        });
    }
}
test('t65 item3 pin: an already reported password is not counted again when its retry loses the owner', async () => {
    const f = fixture();
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        ownerChanged();
        await f.poll();
        assert.equal(f.frames.length, 1);
        textRead = done => { ownerChanged(); done(null); };
        await f.poll();
        assert.equal(f.frames.length, 1, 'a delivered private observation remains delivered');
    }
    finally {
        f.relay.stop();
    }
});
unsignalledTest('a later copy that cannot be read is reported once', async (f) => {
    textRead = done => done(null);
    for (let poll = 0; poll < 6; poll++)
        await f.poll();
    assert.deepEqual(nothingSent(f.frames), ['unsupported']);
});
unsignalledTest('a reported copy ends our write', async (f, diff) => {
    text = 'synthetic later copy';
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined]);
    // Listed like our write, but nothing that may be taken.
    diff.formats = ['image/png'];
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'unsupported']);
});
unsignalledTest('our write stands for formats like its own only for a while', async (f, diff) => {
    diff.formats = ['image/png'];
    await f.poll();
    assert.equal(f.frames.length, 0);
    const now = Date.now;
    try {
        Date.now = () => now() + 6000;
        await f.poll();
        await f.poll();
        assert.deepEqual(nothingSent(f.frames), ['unsupported']);
    }
    finally {
        Date.now = now;
    }
});
t26Test('a kept copy is never reported as nothing', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Quit('application/x-private');
    await f.poll();
    await f.poll();
    assert.equal(f.frames.length, 1);
});
t26Test('nothing is reported once the daemon can be reached', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Ipc(f).captureReady = false;
    t26Copy([]);
    await f.poll();
    assert.equal(f.frames.length, 1);
    t26Ipc(f).captureReady = true;
    await f.poll();
    assert.deepEqual(nothingSent(f.frames), [undefined, 'emptied']);
});
// A copy that is kept out or cannot be read still replaces what was on the
// clipboard, which is all the daemon is told.
const T66_SECRET = 'synthetic hunter2';
const T66_EXACT = 'text/plain;charset=US-ASCII;format=flowed';
const T66_CHARSET = 'text/plain;charset=ascii';
const t66Exact = () => new PollDiff({ formats: ['text/plain', T66_EXACT, 'text/html'] });
const t66Transfer = (answer) => {
    boundedTransfer = (_type, _target, _bound, stream, _cancel, done) => done(null, { ok: answer(stream) });
};
const T66_PASSWORD = [T26_TEXT, PASSWORD_HINT_MIME];
const T66_PATHS = {
    'a copy that may be a re-offered password': { mimes: ['text/html'], arm: ['text/html', PASSWORD_HINT_MIME],
        reads: () => { }, polls: 1 },
    'text that cannot be read while a password is remembered': { mimes: [T26_TEXT], arm: T66_PASSWORD,
        reads: () => { textRead = done => done(null); }, polls: 3 },
    'a re-offered password': { mimes: [T26_TEXT], arm: T66_PASSWORD, reads: () => { }, polls: 1 },
    'a password re-offered under an exact format': { mimes: [T66_EXACT], arm: T66_PASSWORD, diff: t66Exact,
        reads: () => t66Transfer(stream => { stream.write(new TextEncoder().encode(T66_SECRET)); return true; }), polls: 1 },
    'an exact text format whose identity cannot be read': { mimes: [T66_EXACT, 'text/html'], arm: T66_PASSWORD,
        diff: t66Exact, reads: () => t66Transfer(() => false), polls: 3 },
};
async function t66Armed(f, path) {
    text = T66_SECRET;
    t26Copy(path.arm);
    await f.poll();
    assert.equal(f.frames.length, 1, 'the password marker');
    path.reads();
}
function t66Kept(frames) {
    assert.equal(frames.length, 2, 'exactly one report of the kept-out copy');
    const { event, payloads, token } = frames[1].params;
    assert.deepEqual([event.nothing, event.offers, event.truncated, event.sensitive, event.initial, event.source_app], ['unsupported', [], [], false, false, null]);
    assert.deepEqual(payloads, {});
    assert.equal(token, undefined);
    const sent = JSON.stringify(frames[1]);
    for (const trace of ['text/', 'ascii', 'ASCII', 'PasswordManager', T66_SECRET,
        Buffer.from(T66_SECRET).toString('base64'), createHash('sha256').update(T66_SECRET).digest('hex')])
        assert.ok(!sent.includes(trace), `the report names ${trace}`);
}
function t66Test(name, path, run) {
    test(`t66 ${name}`, async () => {
        const f = fixture(false, path.diff?.());
        try {
            await run(f);
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const [name, path] of Object.entries(T66_PATHS)) {
    t66Test(`${name} is reported once, with nothing of it`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        for (let poll = 1; poll < path.polls; poll++)
            await f.poll();
        assert.equal(f.frames.length, 1, 'a read that is still retried reports nothing');
        for (let poll = 0; poll < 4; poll++)
            await f.poll();
        t66Kept(f.frames);
    });
    t66Test(`pin: ${name} found at the start is not reported`, path, async (f) => {
        await t66Armed(f, path);
        nativeMimeTypes = path.mimes;
        mimeRead = () => path.mimes;
        const restarted = t26Restart(f);
        try {
            for (let poll = 0; poll < 5; poll++)
                await restarted.poll();
            assert.deepEqual(nothingSent(f.frames).slice(1), []);
        }
        finally {
            restarted.relay.stop();
        }
    });
    t66Test(`pin: ${name} written by us is not reported`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        f.relay.markSelfWrite(path.mimes.map(mime => ({ mime, bytes: new TextEncoder().encode(T66_SECRET) })));
        for (let poll = 0; poll < 5; poll++)
            await f.poll();
        assert.equal(f.frames.length, 1);
    });
    t66Test(`pin: ${name} left by a program that quit is not reported`, path, async (f) => {
        await t66Armed(f, path);
        t26Quit(path.mimes[0]);
        for (let poll = 0; poll < 5; poll++)
            await f.poll();
        assert.equal(f.frames.length, 1);
    });
}
// The cached refusals are reached again only when the first report got lost.
for (const [name, path] of Object.entries({
    'exhausted text conversion': { mimes: [T66_CHARSET], arm: T66_PASSWORD,
        reads: () => t66Transfer(stream => { stream.write(new Uint8Array([0xff])); return true; }), polls: 3 },
    'cached identity refusal': { mimes: [T66_EXACT, 'text/html'], arm: T66_PASSWORD, diff: t66Exact,
        reads: () => t66Transfer(stream => { stream.write(new Uint8Array([0xff])); return true; }), polls: 3 },
})) {
    t66Test(`${name} reports again after a lost report, without reading`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        for (let poll = 1; poll < path.polls; poll++)
            await f.poll();
        f.fail();
        await f.poll();
        assert.equal(f.frames.length, 2, 'the lost report');
        const reads = [conversions.length, textReads];
        f.recover();
        for (let poll = 0; poll < 3; poll++)
            await f.poll();
        assert.equal(f.frames.length, 3, 'delivered once');
        const [lost, sent] = [f.frames[1], f.frames[2]].map(frame => frame.params.report_key);
        assert.equal(sent, lost, 'the daemon counts it once');
        t66Kept([f.frames[0], f.frames[2]]);
        assert.deepEqual([conversions.length, textReads], reads);
    });
}
t66Test('a kept-out copy waits until the daemon can be reached', T66_PATHS['a re-offered password'], async (f) => {
    await t66Armed(f, T66_PATHS['a re-offered password']);
    t26Ipc(f).captureReady = false;
    t26Copy(['text/html']);
    t26Copy([T26_TEXT]);
    await f.poll();
    assert.equal(f.frames.length, 1);
    t26Ipc(f).captureReady = true;
    await f.poll();
    await f.poll();
    t66Kept(f.frames);
});
for (const name of ['text that cannot be read while a password is remembered',
    'an exact text format whose identity cannot be read']) {
    const path = T66_PATHS[name];
    t66Test(`${name} reaches the daemon once it can be read`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        for (let poll = 0; poll < 4; poll++)
            await f.poll();
        t66Kept(f.frames);
        text = 'synthetic public text';
        textRead = done => done(text);
        t66Transfer(stream => { stream.write(new TextEncoder().encode(text)); return true; });
        contentBytes = new TextEncoder().encode(text);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 3);
        assert.equal(Object.values(t26Reports(f.frames).at(-1))[0], text);
        assert.equal(t26Reports(f.frames).length, 2);
    });
}
// A program may quit before any poll looked at its copy. The daemon has not
// heard of that copy, so the kept one cannot stand for it when it is kept out.
async function t66Polls(f) {
    for (let poll = 0; poll < 8; poll++)
        await f.poll();
}
const t66Marked = () => { text = T66_SECRET; t26Copy(T66_PASSWORD); };
t26Test('t66 a marked password left by a quit program before any poll is reported once', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t66Marked();
    t26Quit();
    await t66Polls(f);
    t66Kept(f.frames);
});
t26Test('t66 a marked password quit before any poll waits until the daemon can be reached', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Ipc(f).captureReady = false;
    t66Marked();
    t26Quit();
    await t66Polls(f);
    assert.equal(f.frames.length, 1);
    t26Ipc(f).captureReady = true;
    await t66Polls(f);
    t66Kept(f.frames);
});
t26Test('t66 a copy with no format to take, quit before any poll, is reported once', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Copy(['application/x-private']);
    t26Quit('application/x-private');
    await t66Polls(f);
    t66Kept(f.frames);
});
for (const [name, path] of Object.entries(T66_PATHS)) {
    t66Test(`${name} quit before any poll is reported once`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        t26Quit(path.mimes[0]);
        await t66Polls(f);
        t66Kept(f.frames);
    });
    t66Test(`pin: ${name} looked at and then quit adds no report`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        await t66Polls(f);
        t26Quit(path.mimes[0]);
        await t66Polls(f);
        t66Kept(f.frames);
    });
    t66Test(`pin: ${name} quit before any poll, then written by us, is not reported`, path, async (f) => {
        await t66Armed(f, path);
        t26Copy(path.mimes);
        t26Quit(path.mimes[0]);
        f.relay.markSelfWrite(path.mimes.map(mime => ({ mime, bytes: new TextEncoder().encode(T66_SECRET) })));
        await t66Polls(f);
        assert.equal(f.frames.length, 1);
    });
}
t26Test('t66 pin: a marked password looked at and then quit adds no report', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t66Marked();
    await f.poll();
    t26Quit();
    await t66Polls(f);
    assert.deepEqual(nothingSent(f.frames), [undefined, undefined]);
});
t26Test('t66 pin: a copy reported as unsupported and then quit adds no report', async (f) => {
    await t26Reported(f, [T26_TEXT]);
    t26Copy(['application/x-private']);
    await f.poll();
    t26Quit('application/x-private');
    await t66Polls(f);
    assert.deepEqual(nothingSent(f.frames), [undefined, 'unsupported']);
});
t26Test('t66 pin: a program that quits before the first poll after the start is not reported', async (f) => {
    nativeMimeTypes = T66_PASSWORD;
    mimeRead = () => T66_PASSWORD;
    t26Quit();
    await t66Polls(f);
    assert.equal(f.frames.length, 0);
});
test('t65 fix1 item1 pin: pasting the newest captured clip with owner signals never reports it again', async () => {
    const f = fixture();
    try {
        await f.poll();
        ownerChanged();
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 1, 'both polls suppress the captured clip');
    }
    finally {
        f.relay.stop();
    }
});
test('t65 fix1 item2 interruption preserves the report key of a failed password skip', async () => {
    const f = fixture(true);
    let release = () => { };
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => done(null);
        f.fail();
        await f.poll();
        assert.equal(f.frames.length, 1);
        const reportKey = f.frames[0].params.report_key;
        textRead = done => { release = done; };
        const pending = f.poll();
        await Promise.resolve();
        f.relay.stop();
        release(null);
        await pending;
        f.recover();
        textRead = done => done(null);
        f.relay.start();
        await f.poll();
        assert.equal(f.frames.length, 2, 'the interrupted observation retries the original skip');
        assert.equal(f.frames[1].params.report_key, reportKey, 'a lost reply must not count the same password twice');
        assert.equal(f.relay.pendingSensitive, null, 'the promoted observation leaves no second pending skip');
    }
    finally {
        release(null);
        f.relay.stop();
    }
});
for (const state of ['daemon-down', 'paused', 'config-pending']) {
    test(`t65 fix1 item2 interrupted skip keeps reading and survives a later password while ${state}`, async () => {
        const f = fixture();
        const ipc = f.relay.ipc;
        const memory = f.relay.privacyMemory;
        const firstToken = f.relay.clipboardToken();
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => {
                if (state === 'daemon-down')
                    f.connection.state = 'Degraded';
                if (state === 'paused')
                    f.connection.capturePaused = true;
                if (state === 'config-pending')
                    ipc.captureReady = false;
                ownerChanged();
                done(null);
            };
            await f.poll();
            assert.equal(f.frames.length, 0, 'delivery waits for readiness');
            const secondToken = f.relay.clipboardToken();
            text = 'synthetic outage password';
            textRead = done => done(text);
            const before = textReads;
            await f.poll();
            assert.equal(textReads, before + 1, 'a pending interrupted skip must not stop identity reads');
            assert.equal(memory.sensitiveTexts.length, 1, 'the outage password identity is remembered');
            assert.equal(f.frames.length, 0, 'neither skip is delivered while unavailable');
            f.connection.state = 'Ready';
            f.connection.recordSuccess();
            ipc.captureReady = true;
            await f.poll();
            await f.poll();
            await f.poll();
            const reports = f.frames.map(frame => frame.params);
            assert.equal(reports.filter(report => report.event.sensitive).length, 2, 'both private observations survive');
            assert.deepEqual(reports.map(report => report.token), [firstToken, secondToken]);
            assert.notEqual(reports[0].report_key, reports[1].report_key);
            for (const report of reports) {
                assert.deepEqual(report.event.offers, []);
                assert.deepEqual(report.payloads, {});
                assert.equal(report.event.source_app, null);
            }
            mimeRead = () => ['text/plain;charset=utf-8'];
            ownerChanged();
            await f.poll();
            await f.poll();
            assert.equal(copies(f.frames).length, 2, 'the unhinted re-offer never enters history');
        }
        finally {
            f.relay.stop();
        }
    });
}
for (const restart of ['same-relay', 'replacement-relay']) {
    test(`t65 fix1 item3 interrupted fallback password is reported once after a lock, ${restart}`, async () => {
        const f = fixture(true);
        let next = f.relay;
        let release = () => { };
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => { release = done; };
            const pending = f.poll();
            await Promise.resolve();
            assert.equal(textReads, 1);
            f.relay.stop();
            release(null);
            await pending;
            assert.equal(f.frames.length, 0);
            if (restart === 'replacement-relay')
                next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
            textRead = done => done(text);
            next.start();
            for (let poll = 0; poll < 4; poll++)
                await next.pollOnce();
            assert.equal(f.frames.length, 1, 'learning the digest must not report the interrupted password twice');
            assert.equal(next.privacyMemory.sensitiveTexts.length, 1);
            const { event, payloads } = f.frames[0].params;
            assert.equal(event.sensitive, true);
            assert.deepEqual(event.offers, []);
            assert.deepEqual(payloads, {});
            text = 'synthetic different hinted password';
            await next.pollOnce();
            await next.pollOnce();
            assert.equal(f.frames.length, 2, 'a later different password still gets its own skip');
        }
        finally {
            release(null);
            next.stop();
            f.relay.stop();
        }
    });
}
test('t65 fix1 item3 owner change during interrupted delivery cannot start an identity read under a stale generation', async () => {
    const f = fixture();
    const ipc = f.relay.ipc;
    const memory = f.relay.privacyMemory;
    const firstToken = f.relay.clipboardToken();
    const firstGeneration = memory.ownerGeneration;
    const request = ipc.request;
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => { ipc.captureReady = false; ownerChanged(); done(null); };
        await f.poll();
        textRead = done => done(text);
        ipc.captureReady = true;
        ipc.request = async (frame) => {
            const response = await request(frame);
            ownerChanged();
            return response;
        };
        await f.poll();
        ipc.request = request;
        const currentToken = f.relay.clipboardToken();
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2, 'only the interrupted and current owners are reported');
        assert.deepEqual(f.frames.map(frame => frame.params.token), [firstToken, currentToken]);
        assert.equal(memory.uncertainSource?.generation, firstGeneration, 'delivery must not arm a refusal for an owner already replaced');
        assert.equal(memory.sensitiveTexts.length, 1, 'the current owner identity was learned');
    }
    finally {
        ipc.request = request;
        f.relay.stop();
    }
});
for (const replacement of ['our-write', 'polled-own-write', 'different-text', 'previous-text', 'picture', 'unsupported-picture', 'empty']) {
    test(`t65 fix1 item4 the same hinted password is skipped again after ${replacement}`, async () => {
        const f = fixture(true);
        try {
            const ordinary = text;
            if (replacement === 'previous-text')
                await f.poll();
            const mimes = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            mimeRead = () => mimes;
            text = 'synthetic repeated password';
            const password = text;
            await f.poll();
            await f.poll();
            assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 1);
            if (replacement === 'our-write' || replacement === 'polled-own-write') {
                text = ordinary;
                f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
                mimeRead = () => ['text/plain'];
                if (replacement === 'polled-own-write')
                    await f.poll();
            }
            else {
                text = replacement === 'previous-text' ? ordinary : 'synthetic different ordinary copy';
                mimeRead = () => replacement === 'picture' ? ['image/png']
                    : replacement === 'unsupported-picture' ? ['image/x-unconfigured']
                        : replacement === 'empty' ? [] : ['text/plain'];
                await f.poll();
            }
            text = password;
            mimeRead = () => mimes;
            await f.poll();
            await f.poll();
            const privateReports = f.frames.filter(frame => frame.params.event.sensitive);
            assert.equal(privateReports.length, 2, 'the repeated password replaces the intervening copy');
            for (const frame of privateReports) {
                const { event, payloads } = frame.params;
                assert.deepEqual(event.offers, []);
                assert.deepEqual(payloads, {});
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t65 fix1 item4 pin: an unhinted re-offer does not make the same hinted password another copy', async () => {
    const f = fixture(true);
    try {
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8'];
        await f.poll();
        await f.poll();
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        await f.poll();
        await f.poll();
        assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 1);
    }
    finally {
        f.relay.stop();
    }
});
for (const delivery of ['success', 'failure']) {
    test(`t65 fix2 item1 delivery-only poll preserves startup after ${delivery}`, async () => {
        const f = fixture();
        let next = f.relay;
        let release = () => { };
        try {
            ownerChanged();
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => { release = done; };
            const pending = f.poll();
            await Promise.resolve();
            assert.equal(textReads, 1);
            f.relay.stop();
            release(null);
            await pending;
            mimeRead = () => ['image/png'];
            next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
            next.start();
            if (delivery === 'failure')
                f.fail();
            await next.pollOnce();
            assert.equal(textReads, 1, 'delivery does not read the clipboard');
            f.recover();
            f.connection.state = 'Ready';
            f.connection.recordSuccess();
            await next.pollOnce();
            await next.pollOnce();
            const ordinary = f.frames.filter(frame => !frame.params.event.sensitive);
            assert.equal(ordinary.length, 1);
            assert.equal(ordinary[0].params.event.initial, true, 'the first actual read is still startup content');
        }
        finally {
            release(null);
            next.stop();
            f.relay.stop();
        }
    });
}
for (const restart of ['same-relay', 'replacement-relay']) {
    test(`t65 fix2 item2 lock then outage identity queues one skip, ${restart}`, async () => {
        const f = fixture(true);
        let next = f.relay;
        const ipc = f.relay.ipc;
        let release = () => { };
        try {
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            textRead = done => { release = done; };
            const pending = f.poll();
            await Promise.resolve();
            f.relay.stop();
            release(null);
            await pending;
            if (restart === 'replacement-relay')
                next = new CaptureRelay(ipc, new PollDiff(), 500, f.relay.privacyMemory);
            ipc.captureReady = false;
            textRead = done => done(text);
            next.start();
            await next.pollOnce();
            assert.equal(next.privacyMemory.sensitiveTexts.length, 1, 'the outage read identifies the password');
            assert.equal(next.pendingSensitive, null, 'the interrupted observation owns this digest');
            ipc.captureReady = true;
            for (let poll = 0; poll < 3; poll++)
                await next.pollOnce();
            mimeRead = () => ['image/png'];
            for (let poll = 0; poll < 3; poll++)
                await next.pollOnce();
            assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 1, 'a later copy must not flush a duplicate skip');
        }
        finally {
            release(null);
            next.stop();
            f.relay.stop();
        }
    });
}
test('t65 fix2 item2 different password after refused plain text gets its own skip', async () => {
    const f = fixture(true);
    let next = f.relay;
    let release = () => { };
    try {
        const mimes = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        mimeRead = () => mimes;
        textRead = done => { release = done; };
        const pending = f.poll();
        await Promise.resolve();
        f.relay.stop();
        release(null);
        await pending;
        next = new CaptureRelay(f.relay.ipc, new PollDiff(), 500, f.relay.privacyMemory);
        mimeRead = () => ['text/plain;charset=utf-8'];
        text = 'synthetic ordinary replacement';
        textRead = done => done(text);
        next.start();
        await next.pollOnce();
        await next.pollOnce();
        assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 1);
        mimeRead = () => mimes;
        text = 'synthetic second password';
        await next.pollOnce();
        await next.pollOnce();
        assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 2, 'matching formats cannot merge different passwords');
        for (const frame of f.frames) {
            const { event, payloads } = frame.params;
            assert.deepEqual(event.offers, []);
            assert.deepEqual(payloads, {});
        }
    }
    finally {
        release(null);
        next.stop();
        f.relay.stop();
    }
});
test('t65 fix2 item3 a paste during a fallback identity read drops that poll', async () => {
    const f = fixture(true);
    let release = () => { };
    try {
        const mimes = ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        mimeRead = () => mimes;
        await f.poll();
        assert.equal(f.frames.length, 1);
        const password = text;
        textRead = done => { release = done; };
        const pending = f.poll();
        await Promise.resolve();
        assert.equal(textReads, 2);
        text = 'synthetic pasted ordinary text';
        mimeRead = () => ['text/plain'];
        f.relay.markSelfWrite([{ mime: 'text/plain', bytes: new TextEncoder().encode(text) }]);
        release(password);
        await pending;
        assert.equal(f.frames.length, 1, 'a read spanning our write must report nothing');
        textRead = done => done(text);
        await f.poll();
        assert.equal(f.frames.length, 1, 'the next poll recognizes our write');
        text = password;
        mimeRead = () => mimes;
        await f.poll();
        await f.poll();
        assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 2, 'a genuinely later password is counted');
    }
    finally {
        release(null);
        f.relay.stop();
    }
});
test('t65 fix2 item4 interrupted skip precedes a newer skip when readiness changes during read', async () => {
    const f = fixture();
    const ipc = f.relay.ipc;
    try {
        ownerChanged();
        const firstToken = f.relay.clipboardToken();
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => { ipc.captureReady = false; ownerChanged(); done(null); };
        await f.poll();
        assert.equal(f.frames.length, 0);
        const newerToken = f.relay.clipboardToken();
        textRead = done => { ipc.captureReady = true; done(text); };
        await f.poll();
        await f.poll();
        await f.poll();
        assert.equal(f.frames.length, 2);
        assert.deepEqual(f.frames.map(frame => frame.params.token), [firstToken, newerToken], 'the daemon must retain the newer token');
        assert.notEqual(f.frames[0].params.report_key, f.frames[1].params.report_key);
        for (const frame of f.frames) {
            const { event, payloads } = frame.params;
            assert.equal(event.initial, false);
            assert.deepEqual(event.offers, []);
            assert.deepEqual(payloads, {});
        }
    }
    finally {
        f.relay.stop();
    }
});
for (const count of [2, 6]) {
    test(`t65 fix2 item5 retains ${Math.min(count, 4)} of ${count} interrupted observations oldest first`, async () => {
        const f = fixture();
        const ipc = f.relay.ipc;
        try {
            ownerChanged();
            ipc.captureReady = false;
            mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
            const tokens = [];
            for (let copy = 0; copy < count; copy++) {
                tokens.push(f.relay.clipboardToken());
                textRead = done => { ownerChanged(); done(null); };
                await f.poll();
            }
            assert.equal(f.frames.length, 0);
            ipc.captureReady = true;
            mimeRead = () => ['image/png'];
            for (let poll = 0; poll < count + 3; poll++)
                await f.poll();
            const reports = f.frames.filter(frame => frame.params.event.sensitive);
            assert.equal(reports.length, Math.min(count, 4), 'distinct interrupted observations survive the outage within the bound');
            assert.deepEqual(reports.map(frame => frame.params.token), tokens.slice(-4));
            assert.equal(new Set(reports.map(frame => frame.params.report_key)).size, reports.length);
            for (const frame of reports) {
                const { event, payloads } = frame.params;
                assert.equal(event.initial, false);
                assert.deepEqual(event.offers, []);
                assert.deepEqual(payloads, {});
            }
        }
        finally {
            f.relay.stop();
        }
    });
}
test('t65 fix2 item5 pin: repeated interruption of a known fallback digest reports once', async () => {
    const f = fixture(true);
    const ipc = f.relay.ipc;
    let release = () => { };
    try {
        ipc.captureReady = false;
        mimeRead = () => ['text/plain;charset=utf-8', PASSWORD_HINT_MIME];
        textRead = done => { release = done; };
        let pending = f.poll();
        await Promise.resolve();
        f.relay.stop();
        release(null);
        await pending;
        f.relay.start();
        textRead = done => done(text);
        await f.poll();
        textRead = done => { release = done; };
        pending = f.poll();
        await Promise.resolve();
        f.relay.stop();
        release(null);
        await pending;
        f.relay.start();
        textRead = done => done(text);
        ipc.captureReady = true;
        for (let poll = 0; poll < 6; poll++)
            await f.poll();
        mimeRead = () => ['image/png'];
        await f.poll();
        await f.poll();
        assert.equal(f.frames.filter(frame => frame.params.event.sensitive).length, 1);
    }
    finally {
        release(null);
        f.relay.stop();
    }
});
