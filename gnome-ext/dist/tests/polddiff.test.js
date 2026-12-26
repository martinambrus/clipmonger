import './native-checksum.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { PollDiff } from '../src/polddiff.js';
const enc = (s) => new TextEncoder().encode(s);
const text = (s) => [{ mime: 'text/plain', bytes: enc(s) }];
for (const marker of [false, true]) {
    for (const visible of [false, true]) {
        for (const dropped of [false, true]) {
            for (const split of [false, true]) {
                test(`Office picture policy: marker=${marker}, visible=${visible}, dropped=${dropped}, split=${split}`, () => {
                    const diff = new PollDiff({ formatLimits: { text: dropped ? 1 : 1024 } });
                    diff.officePictureSplit = split ? ['libreoffice-calc'] : [];
                    const offers = text(visible ? 'cell text' : ' \u0000\u200b\ufeff');
                    if (marker)
                        offers.push({ mime: 'application/x-openoffice-objectdescriptor-xml', sizeHint: 0 });
                    assert.deepEqual(diff.officePicturePolicy(offers, ['libreoffice-calc']), {
                        include: marker && visible && !dropped && split,
                        discard: marker && (dropped || (visible && !split)),
                    });
                });
            }
        }
    }
}
test('Office splitting reports no picture payload when text exceeds its format limit', () => {
    const diff = new PollDiff({ formatLimits: { text: 1 } });
    diff.officePictureSplit = ['libreoffice-calc'];
    const decision = diff.decide({ offers: [
            ...text('cell text'),
            { mime: 'image/png', bytes: new Uint8Array([1, 2]) },
            { mime: 'application/x-openoffice-objectdescriptor-xml', sizeHint: 0 },
        ], focusedAppId: ['libreoffice-calc'], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.equal(decision.officePictures, undefined);
    assert.deepEqual(decision.truncated, []);
    assert.deepEqual(decision.offers.filter((offer) => offer.bytes), []);
    // Dropped formats retain size metadata so the daemon can explain the skip.
    const picture = decision.offers.find((offer) => offer.mime === 'image/png');
    assert.ok(picture);
    assert.equal(picture.bytes_hint, 2);
    assert.equal(picture.bytes, undefined);
    assert.equal(picture.hash, '');
});
test('text change emits exactly once; no-change ticks emit nothing', () => {
    const d = new PollDiff();
    const decision = d.decide({ offers: text('hello'), nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.equal(d.decide({ offers: text('hello'), nowMs: 250 }).kind, 'Report');
    d.commitReport(decision);
    assert.deepEqual(d.decide({ offers: text('hello'), nowMs: 500 }), { kind: 'Ignore', reason: 'no-change' });
    assert.equal(d.decide({ offers: text('world'), nowMs: 1000 }).kind, 'Report');
});
test('image-only change (same offers, hash differs) emits', () => {
    const d = new PollDiff();
    const img = (b) => [{ mime: 'image/png', bytes: new Uint8Array(b) }];
    const decision = d.decide({ offers: img([1, 2, 3]), nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    d.commitReport(decision);
    assert.equal(d.decide({ offers: img([1, 2, 3]), nowMs: 500 }).kind, 'Ignore');
    assert.equal(d.decide({ offers: img([9, 9]), nowMs: 1000 }).kind, 'Report');
});
test('file-only (uri-list) change emits', () => {
    const d = new PollDiff();
    const files = (s) => [{ mime: 'text/uri-list', bytes: enc(s) }];
    assert.equal(d.decide({ offers: files('file:///a.txt\r\n'), nowMs: 0 }).kind, 'Report');
    assert.equal(d.decide({ offers: files('file:///b.txt\r\n'), nowMs: 500 }).kind, 'Report');
});
test('denylist app -> Ignore, zero payloads reported', () => {
    const d = new PollDiff({ denylist: ['keepassxc', 'org.gnome.Secrets.desktop'] });
    assert.deepEqual(d.decide({ offers: text('secret'), focusedAppId: 'KeePassXC.desktop', nowMs: 0 }), { kind: 'Ignore', reason: 'denylist' });
    assert.deepEqual(d.decide({ offers: text('secret'), focusedAppId: 'org.gnome.secrets', nowMs: 0 }), { kind: 'Ignore', reason: 'denylist' });
});
test('password hint suppresses before payload report', () => {
    const d = new PollDiff();
    const offers = [
        { mime: 'x-kde-passwordManagerHint', bytes: enc('secret') },
        { mime: 'text/plain', bytes: enc('hunter2') },
    ];
    assert.deepEqual(d.decide({ offers, nowMs: 0 }), { kind: 'Sensitive', reason: 'password-hint' });
    const viaParam = new PollDiff();
    assert.equal(viaParam.decide({ offers: [{ mime: 'x-kde-passwordManagerHint' }, ...text('x')], hintValue: 'secret', nowMs: 0 }).kind, 'Sensitive');
});
test('oversize format skipped, others reported with truncated list', () => {
    const d = new PollDiff({ maxBytes: 4 });
    const decision = d.decide({ offers: [...text('ok'), { mime: 'image/png', bytes: new Uint8Array(10) }], nowMs: 0 });
    assert.equal(decision.kind, 'Report');
    if (decision.kind === 'Report') {
        assert.deepEqual(decision.offers.map((o) => o.mime), ['text/plain']);
        assert.deepEqual(decision.truncated, ['image/png']);
    }
    const allBig = new PollDiff({ maxBytes: 1 });
    const allBigDecision = allBig.decide({ offers: text('toolong'), nowMs: 0 });
    assert.equal(allBigDecision.kind, 'Report');
    if (allBigDecision.kind === 'Report')
        assert.deepEqual(allBigDecision.truncated, ['text/plain']);
});
for (const ownerGeneration of [undefined, 1]) {
    for (const sizeUnknown of [false, true]) {
        test(`all format-limited images preserve owner diff policy: owner=${ownerGeneration}, unknown=${sizeUnknown}`, () => {
            const diff = new PollDiff({ maxBytes: 100, formatLimits: { image: 3 } });
            const decide = (owner, sizeHint = 4) => diff.decide({
                offers: [{ mime: 'image/png', sizeHint, sizeUnknown }], ownerGeneration: owner, nowMs: 0,
            });
            const first = decide(ownerGeneration);
            assert.ok(first.kind === 'Report');
            assert.deepEqual(first.truncated, []);
            assert.deepEqual(first.offers, [{ mime: 'image/png', bytes_hint: 4, hash: '' }]);
            diff.commitReport(first);
            assert.deepEqual(decide(ownerGeneration), { kind: 'Ignore', reason: 'no-change' });
            const nextOwner = ownerGeneration === undefined ? undefined : ownerGeneration + 1;
            const next = decide(nextOwner, 5);
            {
                assert.ok(next.kind === 'Report');
                assert.notEqual(next.fingerprint, first.fingerprint);
                diff.commitReport(next);
                assert.deepEqual(decide(nextOwner, 5), { kind: 'Ignore', reason: 'no-change' });
            }
        });
    }
}
for (const ownerGeneration of [undefined, 1]) {
    for (const sizeUnknown of [false, true]) {
        test(`oversize size changes preserve diff policy: owner=${ownerGeneration}, unknown=${sizeUnknown}`, () => {
            const diff = new PollDiff({ maxBytes: 10 });
            const decide = (sizeHint) => diff.decide({
                offers: [{ mime: 'image/png', sizeHint, sizeUnknown }], ownerGeneration, nowMs: 0,
            });
            const first = decide(11);
            assert.ok(first.kind === 'Report');
            diff.commitReport(first);
            diff.maxBytes = 20;
            const next = decide(21);
            if (sizeUnknown && ownerGeneration !== undefined) {
                assert.deepEqual(next, { kind: 'Ignore', reason: 'no-change' });
            }
            else {
                assert.ok(next.kind === 'Report');
                assert.notEqual(next.fingerprint, first.fingerprint);
            }
        });
    }
}
test('self-write suppressed within TTL (one-shot), real copy after TTL kept', () => {
    const d = new PollDiff();
    d.markSelfWrite(text('pasted'), 1000);
    assert.deepEqual(d.decide({ offers: text('pasted'), nowMs: 2000 }), { kind: 'Ignore', reason: 'self-write' });
    const d2 = new PollDiff();
    d2.markSelfWrite(text('pasted'), 0);
    assert.equal(d2.decide({ offers: text('pasted'), nowMs: 6001 }).kind, 'Report');
});
for (const expired of [false, true]) {
    test(`t65 item4 same content copied after our write is reported, expired=${expired}`, () => {
        const d = new PollDiff();
        const first = d.decide({ offers: text('synthetic prior copy'), nowMs: 0 });
        assert.equal(first.kind, 'Report');
        if (first.kind === 'Report')
            d.commitReport(first);
        d.markSelfWrite(text('synthetic paste'), 1);
        assert.equal(d.decide({ offers: text('synthetic paste'), nowMs: 2 }).kind, 'Ignore');
        const next = d.decide({ offers: text('synthetic prior copy'), nowMs: expired ? 6000 : 3 });
        assert.equal(next.kind, 'Report', 'the earlier stored fingerprint must not shadow a later copy');
    });
}
test('t65 item4 polling echoes stay suppressed only until their TTL', () => {
    const d = new PollDiff();
    d.markSelfWrite(text('synthetic paste'), 1);
    assert.equal(d.decide({ offers: text('synthetic paste'), nowMs: 2 }).kind, 'Ignore');
    assert.equal(d.decide({ offers: text('synthetic paste'), nowMs: 3 }).kind, 'Ignore', 'a second echo is still our write');
    assert.equal(d.decide({ offers: text('synthetic paste'), nowMs: 6000 }).kind, 'Report', 'the self fingerprint expires');
});
test('t65 item4 a different polling copy retires the unused self-write marker', () => {
    const d = new PollDiff();
    d.markSelfWrite(text('synthetic paste'), 1);
    const first = d.decide({ offers: text('synthetic different copy'), nowMs: 2 });
    assert.equal(first.kind, 'Report');
    if (first.kind === 'Report')
        d.commitReport(first);
    assert.equal(d.decide({ offers: text('synthetic paste'), nowMs: 3 }).kind, 'Report', 'the paste content was copied again');
});
test('owning tick decides while guard flag is set (pollOnce flow)', () => {
    // Mirrors capture.ts pollOnce: guard set -> read offers -> decide -> clear.
    // The guard must only stop overlapping ticks, never the owning tick.
    const d = new PollDiff();
    d.setReading(true);
    try {
        assert.equal(d.decide({ offers: text('test 222'), nowMs: 0 }).kind, 'Report');
    }
    finally {
        d.setReading(false);
    }
});
test('a supplied hash keys the fingerprint: cached large payloads are not re-hashed', async () => {
    const { fingerprintOffer } = await import('../src/polddiff.js');
    const big = new Uint8Array(8 * 1024 * 1024);
    const started = Date.now();
    const fp = fingerprintOffer({ mime: 'image/png', bytes: big, hash: 'cafe' });
    assert.equal(fp, 'image/png:8388608:cafe');
    assert.ok(Date.now() - started < 50, 'no hashing when the hash is known');
});
test('office split fingerprints text when an oversized picture has the same size', () => {
    const diff = new PollDiff({ maxBytes: 32 });
    diff.officePictureSplit = ['soffice'];
    const copy = (text, nowMs) => diff.decide({
        offers: [
            { mime: 'text/plain', bytes: new TextEncoder().encode(text) },
            { mime: 'image/png', sizeHint: 100 },
            { mime: 'application/x-openoffice-embed-source-xml', sizeHint: 0 },
        ], focusedAppId: ['soffice'], nowMs,
    });
    assert.equal(copy('first', 0).kind, 'Report');
    assert.equal(copy('other', 1).kind, 'Report');
});
for (const count of [32, 33, 35]) {
    test(`t22 item1 cap ${count} formats without losing text and pictures`, () => {
        const names = [...Array.from({ length: count - 2 }, (_, n) => `application/x-${n}`), 'image/png', 'text/plain'];
        const diff = new PollDiff({ formats: names });
        const expected = count <= 32 ? names : ['text/plain', 'image/png', ...names.slice(0, 30)];
        assert.deepEqual(diff.captureMimes(names), expected);
        assert.equal(diff.preflight(names), null);
        assert.equal(diff.decide({ offers: names.map(mime => ({ mime, sizeHint: 1 })), nowMs: 0 }).kind, 'Report');
    });
}
test('t22 item1 raw advertisements are capped before selection', () => {
    const names = [...Array.from({ length: 256 }, (_, n) => `application/x-${n}`), 'text/plain'];
    const diff = new PollDiff();
    assert.deepEqual(diff.captureMimes(names), []);
    assert.equal(diff.preflight(names), null);
    assert.equal(diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 1 }, ...names.map(mime => ({ mime, sizeHint: 1 }))], nowMs: 0 }).kind, 'Report');
});
test('t22 item2 wanted names use exact matching with the UTF-8 twin only', () => {
    const diff = new PollDiff({ formats: ['text/plain'] });
    for (const mime of ['text/plain', 'text/plain;charset=utf-8', 'UTF8_STRING'])
        assert.equal(diff.wants(mime), true, mime);
    for (const mime of ['text/plain;foo=bar', 'text/plain;charset=iso-8859-1', 'text/plain;charset=UTF-8'])
        assert.equal(diff.wants(mime), false, mime);
    assert.equal(new PollDiff({ formats: ['text/plain;charset=utf-8'] }).wants('text/plain'), true);
    const explicit = new PollDiff({ formats: ['text/plain;foo=bar'] });
    assert.equal(explicit.wants('text/plain;foo=bar'), true);
    assert.equal(explicit.wants('text/plain'), false);
});
test('t22 item4 strict privacy refuses an image beside an unconfigured overlong text name', () => {
    const diff = new PollDiff({ strict: true });
    const offers = [{ mime: 'image/png', sizeHint: 2 }, { mime: 'text/plain;name=' + 'x'.repeat(128), sizeHint: 2 }];
    assert.deepEqual(diff.preflight(offers.map(offer => offer.mime)), { kind: 'Sensitive', reason: 'strict' });
    assert.deepEqual(diff.decide({ offers, nowMs: 0 }), { kind: 'Sensitive', reason: 'strict' });
});
test('t22 item6a oversized self writes compare against bounded echoes', () => {
    const diff = new PollDiff({ maxBytes: 3 });
    diff.markSelfWrite([...text('pasted text'), { mime: 'text/html', bytes: enc('<b>pasted text</b>') }], 0);
    assert.deepEqual(diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 4, sizeUnknown: true },
            { mime: 'text/html', sizeUnknown: true }], ownerGeneration: 1, nowMs: 1 }), { kind: 'Ignore', reason: 'self-write' });
});
test('t22 item6b skipped offers keep unknown size metadata in the stub', () => {
    const diff = new PollDiff({ maxBytes: 3 });
    const decision = diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 8 }, { mime: 'image/png', sizeUnknown: true }], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.offers, [{ mime: 'image/png', bytes_hint: null, hash: '', bytes: undefined }]);
});
test('t22 item6c format-dropped probe bounds prove the limit was exceeded', () => {
    const diff = new PollDiff({ formatLimits: { image: 3 } });
    const decision = diff.decide({ offers: [{ mime: 'image/png', sizeHint: 4, sizeUnknown: true }], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.equal(decision.offers[0].bytes_hint, 4);
});
for (const ownerGeneration of [undefined, 1]) {
    test(`t22 item6d/f format drops differ by size or new owner ${ownerGeneration}`, () => {
        const diff = new PollDiff({ formatLimits: { image: 3 } });
        const decision = diff.decide({ offers: [{ mime: 'image/png', sizeHint: 4 }], ownerGeneration, nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        diff.commitReport(decision);
        assert.equal(diff.decide({ offers: [{ mime: 'image/png', sizeHint: ownerGeneration ? 4 : 5 }],
            ownerGeneration: ownerGeneration ? 2 : undefined, nowMs: 1 }).kind, 'Report');
    });
    test(`t22 item6e lowering max_bytes does not report a stored copy ${ownerGeneration}`, () => {
        const diff = new PollDiff({ maxBytes: 100 });
        const decision = diff.decide({ offers: text('stored text'), ownerGeneration, nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        diff.commitReport(decision);
        diff.maxBytes = 3;
        for (let poll = 0; poll < 2; poll++)
            assert.deepEqual(diff.decide({
                offers: [{ mime: 'text/plain', sizeHint: 4, sizeUnknown: true }], ownerGeneration, nowMs: 1,
            }), { kind: 'Ignore', reason: 'no-change' });
    });
}
test('t22 item6e a stored payload remains stored when another format was dropped', () => {
    const diff = new PollDiff({ maxBytes: 100, formatLimits: { text: 2 } });
    const first = diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 3, sizeUnknown: true },
            { mime: 'image/png', bytes: new Uint8Array(8) }], ownerGeneration: 1, nowMs: 0 });
    assert.ok(first.kind === 'Report');
    diff.commitReport(first);
    diff.maxBytes = 3;
    assert.deepEqual(diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 3, sizeUnknown: true },
            { mime: 'image/png', sizeHint: 4, sizeUnknown: true }], ownerGeneration: 1, nowMs: 1 }), { kind: 'Ignore', reason: 'no-change' });
});
for (const droppedText of [false, true]) {
    for (const ownerGeneration of [undefined, 1]) {
        test(`round3 lowering and restoring max_bytes never re-reports stored content: droppedText=${droppedText}, owner=${ownerGeneration}`, () => {
            const diff = new PollDiff({ maxBytes: 100, formatLimits: droppedText ? { text: 2 } : {} });
            const textOffer = droppedText ? { mime: 'text/plain', sizeHint: 3, sizeUnknown: true }
                : { mime: 'text/plain', bytes: enc('hi') };
            const offers = [textOffer, { mime: 'image/png', bytes: new Uint8Array(8) }];
            const first = diff.decide({ offers, ownerGeneration, nowMs: 0 });
            assert.ok(first.kind === 'Report');
            assert.ok(first.offers.find(offer => offer.mime === 'image/png')?.bytes);
            assert.equal(first.offers.find(offer => offer.mime === 'text/plain')?.bytes !== undefined, !droppedText);
            diff.commitReport(first);
            for (let cycle = 0; cycle < 2; cycle++) {
                diff.maxBytes = 3;
                for (let poll = 0; poll < 2; poll++)
                    assert.deepEqual(diff.decide({
                        offers: [textOffer, { mime: 'image/png', sizeHint: 4, sizeUnknown: true }], ownerGeneration, nowMs: 1,
                    }), { kind: 'Ignore', reason: 'no-change' });
                diff.maxBytes = 100;
                for (let poll = 0; poll < 2; poll++)
                    assert.deepEqual(diff.decide({ offers, ownerGeneration, nowMs: 2 }), { kind: 'Ignore', reason: 'no-change' }, 'restoring the limit cannot restore a deleted history entry');
            }
            if (ownerGeneration !== undefined)
                assert.equal(diff.decide({ offers, ownerGeneration: 2, nowMs: 3 }).kind, droppedText ? 'Report' : 'Ignore', 'a new owner must still distinguish copies with genuinely dropped formats');
            assert.equal(diff.decide({ offers: [textOffer, { mime: 'image/png', bytes: new Uint8Array(8).fill(1) }],
                ownerGeneration, nowMs: 4 }).kind, 'Report', 'different content must still be captured');
        });
    }
}
for (const crowded of [false, true]) {
    test(`fix3 daemon grouping preserves group order, crowded=${crowded}`, () => {
        const names = ['text/html', 'image/jpeg', 'application/x-first', 'text/plain;format=flowed',
            'image/png', 'text/plain', ...Array.from({ length: crowded ? 30 : 0 }, (_, i) => `application/x-${i}`), 'text/rtf'];
        const diff = new PollDiff({ formats: names });
        assert.deepEqual(diff.captureMimes(names), crowded
            ? ['text/plain;format=flowed', 'text/plain', 'image/jpeg', 'image/png',
                ...names.filter(n => !n.startsWith('image/') && !n.startsWith('text/plain')).slice(0, 28)] : names);
    });
}
test('fix4 ordinary Office pictures do not make a recopy differ by owner', () => {
    const diff = new PollDiff();
    const offers = [...text('Office text'), { mime: 'text/html', bytes: enc('<b>Office text</b>') },
        { mime: 'image/png', bytes: new Uint8Array([1, 2]) },
        { mime: 'application/x-openoffice-objectdescriptor-xml', sizeHint: 0 }];
    const first = diff.decide({ offers, ownerGeneration: 1, nowMs: 0 });
    assert.ok(first.kind === 'Report');
    diff.commitReport(first);
    assert.ok(!first.fingerprint.includes('|owner:'));
    assert.deepEqual(diff.decide({ offers, ownerGeneration: 2, nowMs: 1 }), { kind: 'Ignore', reason: 'no-change' });
});
test('fix10 oversized self-write hash mismatch wins over matching size bounds', () => {
    const diff = new PollDiff({ maxBytes: 3 });
    diff.markSelfWrite(text('paste'), 0);
    const hash = new PollDiff().decide({ offers: text('other'), nowMs: 0 });
    assert.ok(hash.kind === 'Report');
    const other = diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 4, sizeUnknown: true,
                hash: hash.offers[0].hash }], ownerGeneration: 1, nowMs: 1 });
    assert.ok(other.kind === 'Report');
    assert.deepEqual(other.truncated, ['text/plain']);
    assert.deepEqual(diff.decide({ offers: [{ mime: 'text/plain', sizeHint: 4, sizeUnknown: true }],
        ownerGeneration: 2, nowMs: 2 }), { kind: 'Ignore', reason: 'self-write' });
});
const spacedTextMime = 'text/plain ; format=flowed';
test('round4 spaced plain text format limits skip and drop rich text', () => {
    const diff = new PollDiff({ formats: [spacedTextMime, 'text/html', 'text/rtf'], formatLimits: { text: 2 } });
    const offers = [{ mime: spacedTextMime, bytes: enc('long text') }];
    assert.equal(diff.skipRead('text/html', offers), true);
    assert.equal(diff.skipRead('text/rtf', offers), true);
    const decision = diff.decide({ offers: [...offers, { mime: 'text/html', bytes: enc('<b>long text</b>') },
            { mime: 'text/rtf', bytes: enc('{long text}') }], nowMs: 0 });
    assert.ok(decision.kind === 'Report');
    assert.deepEqual(decision.offers.filter(offer => offer.bytes).map(offer => offer.mime), []);
});
test('round4 spaced plain text whole-copy limits skip companions', () => {
    const diff = new PollDiff({ formats: [spacedTextMime, 'image/png'], maxBytes: 2 });
    assert.equal(diff.skipRead('image/png', [{ mime: spacedTextMime, bytes: enc('long text') }]), true);
});
test('round4 spaced plain text participates in Office picture policy', () => {
    const diff = new PollDiff({ formats: [spacedTextMime, 'image/png'] });
    const offers = [{ mime: spacedTextMime, bytes: enc('visible text') },
        { mime: 'image/png', bytes: new Uint8Array([1, 2]) },
        { mime: 'application/x-openoffice-objectdescriptor-xml', sizeHint: 0 }];
    assert.equal(diff.hasOfficeText(offers), true);
    assert.deepEqual(diff.officePicturePolicy(offers, null), { include: false, discard: true });
});
for (const droppedText of [false, true]) {
    for (const ownerGeneration of [undefined, 1]) {
        test(`round4 stepwise max_bytes restoration preserves stored copies: droppedText=${droppedText}, owner=${ownerGeneration}`, () => {
            const diff = new PollDiff({ maxBytes: 100, formatLimits: droppedText ? { text: 2 } : {} });
            const textOffer = droppedText ? { mime: 'text/plain', sizeHint: 3, sizeUnknown: true }
                : { mime: 'text/plain', bytes: enc('hi') };
            const image = new Uint8Array(8).fill(1);
            const offers = [textOffer, { mime: 'image/png', bytes: image }];
            const first = diff.decide({ offers, ownerGeneration, nowMs: 0 });
            assert.ok(first.kind === 'Report');
            assert.ok(first.offers.find(offer => offer.mime === 'image/png')?.bytes);
            diff.commitReport(first);
            for (let cycle = 0; cycle < 2; cycle++) {
                for (const maxBytes of [3, 5, 100]) {
                    diff.maxBytes = maxBytes;
                    for (let poll = 0; poll < 2; poll++)
                        assert.deepEqual(diff.decide({
                            offers: maxBytes < image.length ? [textOffer, { mime: 'image/png', sizeHint: maxBytes + 1, sizeUnknown: true }] : offers,
                            ownerGeneration, nowMs: 1,
                        }), { kind: 'Ignore', reason: 'no-change' }, `unchanged copy at max_bytes=${maxBytes}`);
                }
            }
            assert.equal(diff.decide({ offers: [textOffer, { mime: 'image/png', bytes: image.map(byte => byte + 1) }],
                ownerGeneration, nowMs: 2 }).kind, 'Report', 'different bytes must still be captured');
            if (ownerGeneration !== undefined)
                assert.equal(diff.decide({ offers, ownerGeneration: 2, nowMs: 3 }).kind, droppedText ? 'Report' : 'Ignore', 'new owners still distinguish genuinely dropped formats');
        });
    }
}
for (const ownerGeneration of [undefined, 1]) {
    test(`round5 stepwise format-limit restoration preserves stored copies: owner=${ownerGeneration}`, () => {
        const diff = new PollDiff({ maxBytes: 100 });
        const image = new Uint8Array(8).fill(1);
        const offers = [...text('hi'), { mime: 'image/png', bytes: image }];
        const first = diff.decide({ offers, ownerGeneration, nowMs: 0 });
        assert.ok(first.kind === 'Report');
        assert.ok(first.offers.find(offer => offer.mime === 'image/png')?.bytes);
        diff.commitReport(first);
        for (let cycle = 0; cycle < 2; cycle++) {
            for (const limit of [4, 6, undefined]) {
                diff.formatLimits = limit === undefined ? {} : { image: limit };
                for (let poll = 0; poll < 2; poll++)
                    assert.deepEqual(diff.decide({
                        offers: limit === undefined ? offers : [...text('hi'), { mime: 'image/png', sizeHint: limit + 1, sizeUnknown: true }],
                        ownerGeneration, nowMs: 1,
                    }), { kind: 'Ignore', reason: 'no-change' }, `unchanged copy at image limit ${limit}`);
            }
        }
        assert.equal(diff.decide({ offers: [...text('hi'), { mime: 'image/png', bytes: image.map(byte => byte + 1) }],
            ownerGeneration, nowMs: 2 }).kind, 'Report', 'new image bytes must still be captured');
        if (ownerGeneration !== undefined) {
            diff.formatLimits = { image: 6 };
            assert.equal(diff.decide({ offers: [...text('hi'), { mime: 'image/png', sizeHint: 7, sizeUnknown: true }],
                ownerGeneration: 2, nowMs: 3 }).kind, 'Report', 'a new owner must still distinguish a limited copy');
        }
    });
}
for (const mime of ['text/html ; charset=utf-8', 'text/rtf ; charset=utf-8', 'application/rtf ; charset=utf-8']) {
    test(`round5 spaced rich text is skipped when plain text exceeds its format limit: ${mime}`, () => {
        const diff = new PollDiff({ formats: ['text/plain', mime], formatLimits: { text: 2 } });
        assert.equal(diff.skipRead(mime, text('long text')), true);
    });
    test(`round5 spaced rich text bytes are dropped when plain text exceeds its format limit: ${mime}`, () => {
        const diff = new PollDiff({ formats: ['text/plain', mime], formatLimits: { text: 2 } });
        const decision = diff.decide({ offers: [...text('long text'), { mime, bytes: enc('rich text') }], nowMs: 0 });
        assert.ok(decision.kind === 'Report');
        assert.deepEqual(decision.offers.filter(offer => offer.bytes), []);
        assert.ok(decision.offers.some(offer => offer.mime === mime), 'dropped companions retain metadata');
    });
}
for (const row of [8, 9, 10]) {
    for (const ownerSignal of [false, true]) {
        test(`round6 item2 same-length text survives a limit-change poll: row=${row}, signal=${ownerSignal}`, () => {
            const diff = new PollDiff({ maxBytes: 100 });
            const image = new Uint8Array(8).fill(1);
            let ownerGeneration = ownerSignal ? 1 : undefined;
            const first = diff.decide({ offers: [...text('hi'), { mime: 'image/png', bytes: image }], ownerGeneration, nowMs: 0 });
            assert.ok(first.kind === 'Report');
            diff.commitReport(first);
            let reports = 0;
            for (const limit of row === 8 ? [4] : [4, 6]) {
                const changedText = row !== 10 || limit === 6;
                if (ownerSignal && changedText)
                    ownerGeneration = 2;
                diff.formatLimits = { image: limit };
                const offers = [...text(changedText ? 'yo' : 'hi'), { mime: 'image/png', sizeHint: limit + 1, sizeUnknown: true }];
                const decision = diff.decide({ offers, ownerGeneration, nowMs: limit });
                assert.equal(decision.kind, changedText && reports === 0 ? 'Report' : 'Ignore');
                if (decision.kind === 'Report') {
                    reports++;
                    assert.deepEqual(decision.offers.find(offer => offer.mime === 'text/plain')?.bytes, enc('yo'));
                    diff.commitReport(decision);
                }
                assert.deepEqual(diff.decide({ offers, ownerGeneration, nowMs: limit + 1 }), { kind: 'Ignore', reason: 'no-change' });
            }
            assert.equal(reports, 1, 'report the new same-length text exactly once');
        });
    }
}
for (const family of ['text', 'html', 'rtf', 'image', 'files']) {
    for (const removeZero of [false, true]) {
        for (const ownerGeneration of [undefined, 1]) {
            test(`round6 item4 zero and missing limits have the same effect: family=${family}, remove=${removeZero}, owner=${ownerGeneration}`, () => {
                const droppedMime = family === 'image' ? 'text/plain' : 'image/png';
                const retainedOffer = family === 'image' ? { mime: 'image/png', bytes: new Uint8Array(8).fill(1) } : text('hi')[0];
                const stableLimits = family === 'image' ? { text: 4 } : { image: 4 };
                const beforeLimits = removeZero ? { ...stableLimits, [family]: 0 } : stableLimits;
                const afterLimits = removeZero ? stableLimits : { ...stableLimits, [family]: 0 };
                const observe = (changeZero) => {
                    const diff = new PollDiff({ maxBytes: 100, formatLimits: beforeLimits });
                    const first = diff.decide({ offers: [retainedOffer, { mime: droppedMime, sizeHint: 8 }], ownerGeneration, nowMs: 0 });
                    assert.ok(first.kind === 'Report');
                    diff.commitReport(first);
                    if (changeZero)
                        diff.formatLimits = afterLimits;
                    // A bounded observation can replace an exact size even at a stable
                    // limit; toggling another unlimited class must preserve that behavior.
                    const input = { offers: [retainedOffer, { mime: droppedMime, sizeHint: 5, sizeUnknown: true }], ownerGeneration, nowMs: 1 };
                    const decision = diff.decide(input);
                    if (decision.kind === 'Report') {
                        diff.commitReport(decision);
                        assert.deepEqual(diff.decide(input), { kind: 'Ignore', reason: 'no-change' });
                    }
                    return decision;
                };
                const control = observe(false);
                assert.equal(control.kind, 'Report');
                assert.deepEqual(observe(true), control, 'zero/missing must behave exactly like an unchanged effective limit');
            });
        }
    }
}
test('t28 A recopy reports identical content only from another owner generation', () => {
    const diff = new PollDiff();
    const first = diff.decide({ offers: text('same'), ownerGeneration: 1, nowMs: 0 });
    assert.ok(first.kind === 'Report');
    diff.commitReport(first);
    const unchanged = { kind: 'Ignore', reason: 'no-change' };
    assert.deepEqual(diff.decide({ offers: text('same'), ownerGeneration: 1, recopy: true, nowMs: 1 }), unchanged);
    assert.deepEqual(diff.decide({ offers: text('same'), recopy: true, nowMs: 2 }), unchanged);
    assert.deepEqual(diff.decide({ offers: text('same'), ownerGeneration: 2, nowMs: 3 }), unchanged);
    assert.equal(diff.decide({ offers: text('same'), ownerGeneration: 2, recopy: true, nowMs: 4 }).kind, 'Report');
});
