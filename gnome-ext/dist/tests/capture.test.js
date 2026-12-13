import test from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { readCalcTargets } from './calc-targets.js';
import { PollDiff, PASSWORD_HINT_MIME } from '../src/polddiff.js';
import { createIdGen } from '../src/codec.js';
register('./shell-loader.js', import.meta.url);
let ownerChanged = null;
let mimeRead = () => ['text/plain'];
let text = 'synthetic first clipboard';
let hookFails = false;
let contentReads = [];
let textReads = 0;
let readOrder = [];
let focusWindow = null;
let contentBytes = new Uint8Array([1, 2]);
globalThis.__captureShell = {
    St: { ClipboardType: { CLIPBOARD: 1 }, Clipboard: { get_default: () => ({
                get_mimetypes: () => mimeRead(),
                get_text: (_type, done) => { textReads++; readOrder.push('text/plain'); done(null, text); },
                get_content: (_type, mime, done) => {
                    readOrder.push(mime);
                    contentReads.push(mime);
                    done(null, { get_data: () => contentBytes });
                },
            }) } },
    Meta: { SelectionType: { SELECTION_CLIPBOARD: 1 } },
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_CONTINUE: true, SOURCE_REMOVE: false,
        timeout_add: () => 1, source_remove: () => { }, file_read_link: () => '/usr/lib/libreoffice/program/soffice.bin' },
};
globalThis.global = { display: { get_focus_window: () => focusWindow, get_selection: () => ({
            connect: (_signal, changed) => {
                if (hookFails)
                    throw new Error('no owner signal');
                ownerChanged = () => changed(null, 1);
                return 1;
            }, disconnect: () => { },
        }) } };
const { CaptureRelay } = await import('../src/capture.js');
function fixture(failedHook = false, diff = new PollDiff()) {
    contentReads = [];
    contentBytes = new Uint8Array([1, 2]);
    textReads = 0;
    readOrder = [];
    focusWindow = null;
    ownerChanged = null;
    hookFails = failedHook;
    mimeRead = () => ['text/plain'];
    text = 'synthetic first clipboard';
    const frames = [];
    let reject = false;
    const ipc = { nextId: createIdGen(), relay: { capturePaused: false, recordSuccess() { }, recordFailure() { } },
        request: async (frame) => { frames.push(frame); if (reject)
            throw new Error('offline'); },
    };
    const relay = new CaptureRelay(ipc, diff);
    relay.start();
    return { frames, relay, fail: () => { reject = true; }, recover: () => { reject = false; },
        poll: () => relay.pollOnce() };
}
function flags(frames) {
    return frames.filter(f => f.method === 'capture.report').map(f => f.params.event.initial);
}
test('relay marks only its first startup poll initial', async () => {
    const f = fixture();
    await f.poll();
    text = 'synthetic second clipboard';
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
    await f.poll();
    assert.deepEqual(flags(f.frames), [true, false]);
    f.relay.stop();
});
test('an empty first poll consumes initial', async () => {
    const f = fixture();
    text = '';
    await f.poll();
    text = 'synthetic later clipboard';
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
    assert.equal(params.payloads['text/plain'], 'c3ludGhldGljIGZpcnN0IGNsaXBib2FyZA==');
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
            assert.equal(params.payloads['image/png'], expected ? 'AQI=' : undefined);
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
    assert.equal(report.params.payloads['image/png'], 'AQI=');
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
    assert.deepEqual(params.payloads, {});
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
        assert.equal(reports.at(-1).params.payloads['image/png'], 'AwQ=');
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
        assert.equal(f.frames.at(-1).params.payloads['image/png'], 'AQI=');
        diff.strict = true;
        ownerChanged();
        text = 'copy B while strict';
        contentBytes = new Uint8Array([3, 4]);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png']);
        diff.strict = false;
        await f.poll();
        const report = f.frames.filter((frame) => frame.method === 'capture.report').at(-1);
        assert.equal(report.params.payloads['text/plain'], Buffer.from(text).toString('base64'));
        assert.equal(report.params.payloads['image/png'], 'AwQ=');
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
        assert.equal(report.params.payloads['image/png'], 'AwQ=');
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
        await f.poll();
        assert.deepEqual(contentReads, ['image/png', 'image/png']);
    }
    finally {
        f.relay.stop();
    }
});
