import './native-checksum.js';
import test from 'node:test';
import assert from 'node:assert/strict';
import { emitCaptureReport } from '../src/report.js';
import { CHUNK_RAW_BYTES, MAX_LINE_BYTES, encodeEnvelope as encodeEnvelopeBytes, createIdGen } from '../src/codec.js';
const encodeEnvelope = (env) => encodeEnvelopeBytes(env).line;
import { PollDiff } from '../src/polddiff.js';
// Metadata-only reports may use an empty object; ordinary inline reports use ordered entries.
function payloadMap(payloads) {
    return Array.isArray(payloads)
        ? Object.fromEntries(payloads.map((o) => [o.mime, o.inline_b64])) : payloads;
}
test('actual relay preflights mixed truncation before any blob upload', async () => {
    const decision = new PollDiff({ maxBytes: CHUNK_RAW_BYTES + 1 }).decide({
        offers: [
            { mime: 'text/plain', bytes: new Uint8Array(CHUNK_RAW_BYTES + 1) },
            { mime: 'image/png', sizeHint: CHUNK_RAW_BYTES + 2 },
        ], nowMs: 0,
    });
    assert.equal(decision.kind, 'Report');
    assert.ok(decision.kind === 'Report');
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers);
    assert.deepEqual(frames.map((frame) => frame.method), ['capture.report']);
    const params = frames[0].params;
    assert.deepEqual(payloadMap(params.payloads), {});
    assert.deepEqual(params.event.truncated, ['image/png']);
    assert.deepEqual(params.event.offers, [
        { mime: 'text/plain', bytes_hint: CHUNK_RAW_BYTES + 1 },
        { mime: 'image/png', bytes_hint: CHUNK_RAW_BYTES + 2 },
    ]);
});
test('ordinary blob storage rejection propagates and stops capture report', async () => {
    const methods = [];
    await assert.rejects(emitCaptureReport(createIdGen(), async (frame) => {
        methods.push(frame.method);
        throw new Error('storage failure');
    }, [{ mime: 'text/plain', bytes_hint: CHUNK_RAW_BYTES + 1, bytes: new Uint8Array(CHUNK_RAW_BYTES + 1), hash: '' }], [], null), /storage failure/);
    assert.deepEqual(methods, ['blob.put']);
});
test('privacy preflight and current format filter run before any read', () => {
    const diff = new PollDiff({ strict: true });
    assert.equal(diff.preflight(['image/png'])?.kind, 'Sensitive');
    assert.equal(diff.preflight(['text/plain', 'image/png']), null);
    assert.equal(diff.wants('image/png'), false);
    assert.equal(diff.wants('text/plain'), true);
    assert.equal(diff.preflight(['text/plain', 'x-kde-passwordManagerHint'])?.kind, 'Sensitive');
    const filtered = new PollDiff({ formats: ['text/plain'], maxBytes: 4 });
    const decision = filtered.decide({ offers: [{ mime: 'image/png', sizeHint: 8 }, { mime: 'text/plain', bytes: new Uint8Array(2) }], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncated, []);
    assert.deepEqual(decision.offers.map((offer) => offer.mime), ['text/plain']);
});
test('oversize production decision does not hash ordinary or oversized payloads', () => {
    const noHash = () => { throw new Error('payload hash must not be read'); };
    const decision = new PollDiff({ maxBytes: 4 }).decide({ offers: [
            { mime: 'text/plain', sizeHint: 2, get hash() { return noHash(); } },
            { mime: 'image/png', sizeHint: 5, get hash() { return noHash(); } },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncatedOffers, [{ mime: 'image/png', bytes_hint: 5 }]);
});
test('format limit retains text bytes before whole-copy truncation', async () => {
    const diff = new PollDiff({ maxBytes: 4, formatLimits: { html: 2 } });
    const decision = diff.decide({ offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode('ok') },
            { mime: 'text/html', bytes: new Uint8Array(8) },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncated, []);
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers);
    const params = frames[0].params;
    assert.deepEqual(payloadMap(params.payloads), { 'text/plain': 'b2s=' });
    assert.ok(params.event.offers.some((o) => o.mime === 'text/html'));
});
test('all format-limited offers still reach daemon as bounded size metadata', async () => {
    const diff = new PollDiff({ maxBytes: 4, formatLimits: { html: 2 } });
    const decision = diff.decide({ offers: [{ mime: 'text/html', sizeHint: 8 }], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncated, []);
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers);
    const params = frames[0].params;
    assert.deepEqual(payloadMap(params.payloads), {});
    assert.deepEqual(params.event.offers, [{ mime: 'text/html', bytes_hint: 8 }]);
});
test('format-limited self writes retain one-shot suppression', () => {
    const diff = new PollDiff({ formatLimits: { text: 2 } });
    const offers = [{ mime: 'text/plain', bytes: new TextEncoder().encode('long') }];
    diff.markSelfWrite(offers, 0);
    assert.deepEqual(diff.decide({ offers, nowMs: 1 }), { kind: 'Ignore', reason: 'self-write' });
});
test('oversize text removes rich-text companions before truncation and relay', async () => {
    const decision = new PollDiff({ maxBytes: 4, formatLimits: { text: 2 } }).decide({ offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode('long') },
            { mime: 'text/html', sizeHint: 100 },
            { mime: 'application/rtf', sizeHint: 100 },
            { mime: 'image/png', bytes: new Uint8Array(2) },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncated, []);
    assert.deepEqual(decision.offers.filter((offer) => offer.bytes).map((offer) => offer.mime), ['image/png']);
});
test('office text over its limit reports no selection bitmap bytes', () => {
    const decision = new PollDiff({ maxBytes: 4, formatLimits: { text: 2 } }).decide({ offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode('long') },
            { mime: 'text/html', sizeHint: 100 },
            { mime: 'image/png', sizeHint: 100 },
            { mime: 'x-os/Embed Source', sizeHint: 0 },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.truncated, []);
    assert.ok(decision.offers.every((offer) => !offer.bytes));
    assert.ok(decision.offers.some((offer) => offer.mime === 'x-os/Embed Source'));
});
test('startup identity reaches capture.report after inline and blob payloads', async () => {
    for (const size of [5, CHUNK_RAW_BYTES + 1]) {
        const frames = [];
        await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, [{ mime: 'text/plain', bytes_hint: size, bytes: new Uint8Array(size), hash: '' }], [], null, [], [], false, true);
        const report = frames.at(-1);
        assert.equal(report.method, 'capture.report');
        assert.equal(report.params.event.initial, true);
    }
});
test('office split relays identities, marker and text beside oversized picture metadata', async () => {
    const diff = new PollDiff();
    Object.assign(diff, { officePictureSplit: ['SOFFICE.desktop'], maxBytes: 32 });
    const decision = diff.decide({ offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode('slide') },
            { mime: 'image/png', sizeHint: 100 },
            { mime: 'application/x-openoffice-embed-source-xml', sizeHint: 0 },
        ], focusedAppId: ['org.libreoffice', 'soffice.desktop'], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers, ['org.libreoffice', 'soffice.desktop'], decision.officePictures);
    assert.deepEqual(frames.map((frame) => frame.method), ['capture.report']);
    const params = frames[0].params;
    assert.equal(payloadMap(params.payloads)['text/plain'], 'c2xpZGU=');
    assert.deepEqual(params.event.source_apps, ['org.libreoffice', 'soffice.desktop']);
    assert.ok(params.event.offers.some((offer) => offer.mime.includes('embed-source')));
    assert.ok(params.event.offers.some((offer) => offer.mime === 'image/png' && offer.bytes_hint === 100));
});
test('default Office text relays its marker and text without uploading the selection picture', async () => {
    for (const size of [2, 100000]) {
        const diff = new PollDiff({ maxBytes: 32 });
        const decision = diff.decide({ offers: [
                { mime: 'text/plain', bytes: new TextEncoder().encode('slide') },
                { mime: 'image/png', bytes: new Uint8Array(size) },
                { mime: 'x-os/Embed Source', sizeHint: 0 },
            ], focusedAppId: ['soffice.bin'], nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        const frames = [];
        await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers, ['soffice.bin'], decision.officePictures);
        assert.deepEqual(frames.map((frame) => frame.method), ['capture.report']);
        const params = frames[0].params;
        assert.equal(payloadMap(params.payloads)['text/plain'], 'c2xpZGU=');
        assert.equal(payloadMap(params.payloads)['image/png'], undefined);
        assert.ok(params.event.offers.some((offer) => offer.mime === 'x-os/Embed Source'));
        assert.deepEqual(params.event.truncated, []);
    }
});
test('blank Office text retains its selection picture', () => {
    const decision = new PollDiff().decide({ offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode(' \r\n\0') },
            { mime: 'image/png', bytes: new Uint8Array([1, 2]) },
            { mime: 'x-os/Embed Source', sizeHint: 0 },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.ok(decision.offers.some((offer) => offer.mime === 'image/png' && offer.bytes));
});
test('200 KiB text plus 200 KiB HTML reports each payload once within the codec limit', async () => {
    const frames = [];
    const size = 200 * 1024;
    const offers = ['text/plain', 'text/html'].map(mime => ({ mime, bytes_hint: size, bytes: new Uint8Array(size), hash: '' }));
    await emitCaptureReport(createIdGen(), async (frame) => { encodeEnvelope(frame); frames.push(frame); }, offers, [], null);
    assert.deepEqual(frames.map(frame => frame.method), ['capture.report']);
    const params = frames[0].params;
    assert.equal(Object.keys(payloadMap(params.payloads)).length, 2);
    for (const offer of params.event.offers)
        assert.equal(offer.inline_b64, undefined);
    assert.ok(new TextEncoder().encode(encodeEnvelope(frames[0])).length <= MAX_LINE_BYTES);
});
test('cumulative inline overflow routes the largest payload as a blob before reporting', async () => {
    const frames = [];
    const specs = [['image/png', 100], ['text/html', 250], ['text/plain', 256], ['text/rtf', 240]];
    const offers = specs.map(([mime, kib]) => ({ mime, bytes_hint: kib * 1024, bytes: new Uint8Array(kib * 1024), hash: '' }));
    await emitCaptureReport(createIdGen(), async (frame) => { encodeEnvelope(frame); frames.push(frame); }, offers, [], 'Ľ'.repeat(128));
    assert.deepEqual(frames.map(frame => frame.method), ['blob.put', 'capture.report']);
    assert.equal(frames[0].params.mime, 'text/plain');
    const params = frames[1].params;
    assert.equal(params.event.clip, frames[0].params.clip);
    assert.equal(payloadMap(params.payloads)['text/plain'], undefined);
    assert.equal(Object.keys(payloadMap(params.payloads)).length, 3);
    assert.deepEqual(params.event.offers.filter((offer) => offer.blob).map((offer) => offer.mime), ['text/plain']);
    assert.ok(params.event.offers.every((offer) => offer.inline_b64 === undefined));
    assert.ok(frames.every(frame => new TextEncoder().encode(encodeEnvelope(frame)).length <= MAX_LINE_BYTES));
});
for (const mime of ['text/plain', 'text/x-Ľ"\\\t']) {
    for (const routed of [0, 1]) {
        for (const overflow of [0, 1]) {
            test(`routing boundary with ${JSON.stringify(mime)}, ${routed} planned blobs and ${overflow} extra byte`, async () => {
                const offers = [mime, 'text/html', 'text/rtf'].map((key, index) => ({
                    mime: key, bytes_hint: 12000 - index * 3000, bytes: new Uint8Array(12000 - index * 3000), hash: '',
                }));
                // Measure the expected wire frame independently of the routing estimator.
                const sample = [];
                await emitCaptureReport(createIdGen(), async (frame) => { sample.push(frame); }, offers, [], 'Ľ');
                const expected = structuredClone(sample[0]);
                const params = expected.params;
                if (routed) {
                    params.event.offers[0].blob = true;
                    params.payloads = params.payloads.filter((o) => o.mime !== mime);
                }
                const padding = MAX_LINE_BYTES - new TextEncoder().encode(JSON.stringify(expected)).length;
                const frames = [];
                await emitCaptureReport(createIdGen(), async (frame) => { encodeEnvelope(frame); frames.push(frame); }, offers, [], 'Ľ' + 'x'.repeat(padding + overflow));
                const blobs = frames.filter(frame => frame.method === 'blob.put');
                assert.equal(blobs.length, routed + overflow);
                assert.deepEqual(blobs.map(frame => frame.params.mime), offers.slice(0, routed + overflow).map(offer => offer.mime));
                const report = frames.at(-1);
                assert.equal(report.method, 'capture.report');
                if (!overflow)
                    assert.equal(new TextEncoder().encode(encodeEnvelope(report)).length, MAX_LINE_BYTES);
                const result = report.params;
                assert.equal(Object.keys(payloadMap(result.payloads)).length, offers.length - blobs.length);
                assert.deepEqual(result.event.offers.filter((offer) => offer.blob).map((offer) => offer.mime), blobs.map(frame => frame.params.mime));
                assert.ok(blobs.every(frame => frame.params.clip === result.event.clip));
                assert.equal(new Set(frames.map(frame => frame.id)).size, frames.length);
            });
        }
    }
}
for (const count of [1, 2]) {
    for (const overflow of [0, 1]) {
        test(`last inline payload boundary with ${count} offers and ${overflow} extra byte`, async () => {
            const offers = ['text/plain', 'text/html'].slice(0, count).map((mime, index) => ({
                mime, bytes_hint: 12000 - index * 3000, bytes: new Uint8Array(12000 - index * 3000), hash: '',
            }));
            const sample = [];
            await emitCaptureReport(createIdGen(), async (frame) => { sample.push(frame); }, offers, [], null);
            // Measure a report with exactly one inline payload left independently
            // of the estimator, including the empty-object boundary after routing it.
            const expected = structuredClone(sample[0]);
            const params = expected.params;
            params.event.source_app = '';
            if (count === 2) {
                params.event.offers[0].blob = true;
                params.payloads = params.payloads.filter((o) => o.mime !== offers[0].mime);
            }
            const padding = MAX_LINE_BYTES - new TextEncoder().encode(JSON.stringify(expected)).length;
            const frames = [];
            await emitCaptureReport(createIdGen(), async (frame) => { encodeEnvelope(frame); frames.push(frame); }, offers, [], 'x'.repeat(padding + overflow));
            const blobs = frames.filter(frame => frame.method === 'blob.put');
            assert.deepEqual(blobs.map(frame => frame.params.mime), offers.slice(0, count - 1 + overflow).map(offer => offer.mime));
            const report = frames.at(-1);
            assert.equal(report.method, 'capture.report');
            const result = report.params;
            assert.equal(Object.keys(payloadMap(result.payloads)).length, 1 - overflow);
            if (overflow)
                assert.deepEqual(payloadMap(result.payloads), {});
            else
                assert.equal(new TextEncoder().encode(encodeEnvelope(report)).length, MAX_LINE_BYTES);
            assert.deepEqual(result.event.offers.filter((offer) => offer.blob).map((offer) => offer.mime), blobs.map(frame => frame.params.mime));
            assert.ok(blobs.every(frame => frame.params.clip === result.event.clip));
            assert.equal(new Set(frames.map(frame => frame.id)).size, frames.length);
        });
    }
}
test('blob upload reuses the offer hash and encodes one chunk per awaited request', async () => {
    const { useNativeBase64, useNativeSha256 } = await import('../src/codec.js');
    const { createHash } = await import('node:crypto');
    let encoded = 0;
    let sent = 0;
    useNativeBase64(bytes => { encoded++; return Buffer.from(bytes).toString('base64'); }, value => new Uint8Array(Buffer.from(value, 'base64')));
    useNativeSha256(() => { assert.fail('upload must reuse the capture hash'); });
    try {
        const bytes = new Uint8Array(CHUNK_RAW_BYTES * 2 + 1);
        const hash = createHash('sha256').update(bytes).digest('hex');
        await emitCaptureReport(createIdGen(), async (frame) => {
            if (frame.method !== 'blob.put')
                return;
            sent++;
            assert.equal(encoded, sent, 'future chunks must wait for this response');
            const params = frame.params;
            assert.equal(params.sha256, params.eof ? hash : undefined);
            await new Promise(resolve => setImmediate(resolve));
            assert.equal(encoded, sent, 'no eager work while the daemon response is pending');
        }, [{ mime: 'image/png', bytes_hint: bytes.length, bytes, hash }], [], null);
        assert.equal(sent, 3);
    }
    finally {
        useNativeSha256(bytes => createHash('sha256').update(bytes).digest('hex'));
    }
});
test('fix5 inline report array reaches the daemon decoder in owner order', async () => {
    const frames = [];
    const offers = ['text/plain', 'image/png', 'text/html'].map(mime => ({
        mime, bytes_hint: 2, bytes: new Uint8Array([1, 2]), hash: '',
    }));
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, offers, [], null);
    const params = frames[0].params;
    assert.deepEqual(params.payloads, offers.map(({ mime }) => ({ mime, inline_b64: 'AQI=' })));
    // decode_report_payloads iterates this array directly; JSON object key order cannot reorder it.
    assert.deepEqual(JSON.parse(JSON.stringify(params)).payloads.map((o) => o.mime), offers.map(o => o.mime));
});
