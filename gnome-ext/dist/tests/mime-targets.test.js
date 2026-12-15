import './native-checksum.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { extensionPackageRoot, readCalcTargets } from './calc-targets.js';
import { PollDiff, officeDocumentOffer, PASSWORD_HINT_MIME } from '../src/polddiff.js';
import { copySource } from '../src/config.js';
import { emitCaptureReport } from '../src/report.js';
import { createIdGen } from '../src/codec.js';
const calcTargets = readCalcTargets(import.meta.url);
const enc = (s) => new TextEncoder().encode(s);
const validMime = (mime) => mime.length <= 128 && mime.includes('/') && /^[\x20-\x7e]+$/.test(mime);
const offersFor = (mimes) => mimes.map((mime) => ({ mime,
    ...(mime === 'text/plain' ? { bytes: enc('Calc cell') } : { sizeHint: 0 }),
}));
const fortyTargets = ['text/plain', ...Array.from({ length: 39 }, (_, i) => `application/x-extra-${i}`)];
test('exact Calc targets survive preflight and report text with a valid Office marker', () => {
    assert.equal(calcTargets.length, 25);
    assert.equal(Math.max(...calcTargets.map((mime) => mime.length)), 243);
    assert.equal(calcTargets.filter(officeDocumentOffer).length, 2);
    const diff = new PollDiff();
    assert.equal(diff.preflight(calcTargets), null);
    const decision = diff.decide({ offers: offersFor(calcTargets), nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.ok(decision.offers.some((offer) => offer.mime === 'text/plain' && offer.bytes));
    assert.ok(decision.offers.some((offer) => officeDocumentOffer(offer.mime)));
    assert.ok(decision.offers.every((offer) => validMime(offer.mime)));
});
test('Calc without embed-source retains one valid stand-in for its invalid Office marker', async () => {
    const mimes = calcTargets.filter((mime) => !mime.includes('embed-source'));
    assert.ok(mimes.some(officeDocumentOffer));
    assert.ok(mimes.filter(officeDocumentOffer).every((mime) => !validMime(mime)));
    const diff = new PollDiff();
    const selected = diff.captureMimes(mimes);
    const marker = 'application/x-openoffice-objectdescriptor-xml';
    assert.deepEqual(selected.filter(officeDocumentOffer), [marker]);
    assert.ok(selected.every(validMime));
    const decision = diff.decide({ offers: offersFor(mimes).map((offer) => offer.mime === 'image/png'
            ? { mime: offer.mime, bytes: new Uint8Array([1, 2]) } : offer), nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.offers.filter((offer) => officeDocumentOffer(offer.mime)).map((offer) => offer.mime), [marker]);
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers);
    const params = frames.at(-1).params;
    assert.ok(params.event.offers.every((offer) => validMime(offer.mime)));
    assert.equal(params.payloads.find((o) => o.mime === 'text/plain')?.inline_b64, 'Q2FsYyBjZWxs');
    assert.equal(params.payloads.find((o) => o.mime === 'image/png')?.inline_b64, undefined);
});
test('40 raw targets still report their wanted text', () => {
    const diff = new PollDiff();
    assert.equal(diff.preflight(fortyTargets), null);
    const decision = diff.decide({ offers: offersFor(fortyTargets), nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.offers.map((offer) => offer.mime), ['text/plain']);
});
test('a password hint among 40 targets remains Sensitive before filtering', () => {
    const mimes = [...fortyTargets.slice(0, 39), PASSWORD_HINT_MIME];
    const diff = new PollDiff();
    assert.deepEqual(diff.preflight(mimes), { kind: 'Sensitive', reason: 'password-hint' });
    assert.deepEqual(diff.decide({ offers: offersFor(mimes), nowMs: 0 }), { kind: 'Sensitive', reason: 'password-hint' });
});
test('strict privacy sees configured nontext targets even when those names cannot be reported', () => {
    const invalid = 'image/' + 'x'.repeat(124);
    const diff = new PollDiff({ strict: true, formats: [invalid] });
    const mimes = [...fortyTargets.slice(1), invalid];
    assert.deepEqual(diff.preflight(mimes), { kind: 'Sensitive', reason: 'strict' });
    assert.deepEqual(diff.decide({ offers: offersFor(mimes), nowMs: 0 }), { kind: 'Sensitive', reason: 'strict' });
});
test('unusable wanted names are skipped and UTF8_STRING reports as text/plain', async () => {
    const invalid = ['image/' + 'a'.repeat(123), 'image/\u00e9', 'image/a\n', 'TARGETS', '', 'text/plain;bad=\x7f'];
    const diff = new PollDiff({ formats: ['text/plain', ...invalid] });
    const decision = diff.decide({ offers: [
            ...invalid.map((mime) => ({ mime, bytes: enc('bad') })),
            { mime: 'UTF8_STRING', bytes: enc('good') },
            { mime: 'application/x-openoffice-objectdescriptor-' + 'x'.repeat(128), sizeHint: 0 },
        ], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.offers.map((offer) => offer.mime), ['text/plain', 'application/x-openoffice-objectdescriptor-xml']);
    const frames = [];
    await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, null, decision.truncatedOffers);
    const params = frames.at(-1).params;
    assert.ok(params.event.offers.every((offer) => validMime(offer.mime)));
    assert.ok(params.payloads.every((o) => validMime(o.mime)));
});
test('report budget includes wanted formats, Office markers and truncated metadata', async () => {
    for (const maxBytes of [1, 100]) {
        const formats = ['text/plain', ...Array.from({ length: 39 }, (_, i) => `image/x-${i}`)];
        const marker = 'application/x-openoffice-embed-source-xml';
        const diff = new PollDiff({ formats, maxBytes });
        diff.officePictureSplit = ['org.libreoffice'];
        const decision = diff.decide({ offers: [
                ...formats.map((mime, i) => i % 2 ? { mime, sizeHint: 1000 } : { mime, bytes: enc('x') }),
                { mime: marker, sizeHint: 0 },
                ...formats.slice(1).map((mime) => ({ mime, sizeHint: 1000 })),
            ], focusedAppId: ['org.libreoffice'], nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        assert.ok(decision.offers.some((offer) => offer.mime === marker));
        assert.ok(decision.offers.some((offer) => offer.mime === 'text/plain'));
        assert.ok(decision.truncatedOffers.length > 0);
        assert.ok(decision.offers.length + decision.truncatedOffers.length <= 32);
        const frames = [];
        await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, 'org.libreoffice', decision.truncatedOffers, ['org.libreoffice'], decision.officePictures);
        const params = frames.at(-1).params;
        assert.ok(params.event.offers.length <= 32);
        assert.ok(params.event.truncated.length <= 32);
        assert.ok(params.event.offers.every((offer) => validMime(offer.mime)));
    }
});
test('raw sanity cap permits 256 targets and privacy still sees names beyond it', () => {
    const mimes = ['text/plain', ...Array.from({ length: 255 }, (_, i) => `application/x-${i}`)];
    const diff = new PollDiff();
    assert.equal(diff.preflight(mimes), null);
    assert.equal(diff.preflight([...mimes, 'application/x-over']), null);
    assert.deepEqual(diff.preflight([...mimes, PASSWORD_HINT_MIME]), { kind: 'Sensitive', reason: 'password-hint' });
    const strict = new PollDiff({ strict: true });
    assert.deepEqual(strict.preflight([...mimes.slice(1), 'image/png', 'image/jpeg']), { kind: 'Sensitive', reason: 'strict' });
});
test('real Calc targets request Office pictures with the GNOME identity used by copySource', async () => {
    const ids = ['org.libreoffice', 'libreoffice-calc', 'soffice.bin'];
    const source = copySource({ ids, appId: 'org.libreoffice' }, { ids: [], appId: null }, { ids: [], appId: null });
    assert.deepEqual(source, { ids, appId: 'org.libreoffice' });
    for (const [program, expected] of [['org.libreoffice', true], ['libreoffice-calc', true], ['soffice.bin', true], ['soffice', false]]) {
        const diff = new PollDiff();
        diff.officePictureSplit = [program];
        const decision = diff.decide({ offers: offersFor(calcTargets).map((offer) => offer.mime === 'image/png'
                ? { mime: offer.mime, bytes: new Uint8Array([1, 2]) } : offer), focusedAppId: source.ids, nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        assert.equal(decision.officePictures === true, expected);
        assert.equal(decision.offers.some((offer) => offer.mime === 'image/png' && offer.bytes), expected);
        const frames = [];
        await emitCaptureReport(createIdGen(), async (frame) => { frames.push(frame); }, decision.offers, decision.truncated, source.appId, decision.truncatedOffers, source.ids, decision.officePictures);
        const params = frames.at(-1).params;
        assert.equal(params.event.source_app, 'org.libreoffice');
        assert.deepEqual(params.event.source_apps, ids);
        assert.equal(params.payloads.find((o) => o.mime === 'text/plain')?.inline_b64, 'Q2FsYyBjZWxs');
        assert.equal(params.payloads.find((o) => o.mime === 'image/png')?.inline_b64, expected ? 'AQI=' : undefined);
        assert.ok(params.event.offers.some((offer) => officeDocumentOffer(offer.mime)));
    }
});
test('Calc fixture loads relative to both source and compiled test modules', () => {
    const root = extensionPackageRoot(import.meta.url);
    for (const name of ['mime-targets', 'capture']) {
        const sourceModule = new URL(`tests/${name}.test.ts`, root);
        const compiledModule = new URL(`dist/tests/${name}.test.js`, root);
        assert.deepEqual(readCalcTargets(sourceModule.href), calcTargets);
        assert.deepEqual(readCalcTargets(compiledModule.href), calcTargets);
    }
});
