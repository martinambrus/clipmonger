import test from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { PollDiff } from '../src/polddiff.js';
import { createIdGen } from '../src/codec.js';
register('./shell-loader.js', import.meta.url);
let ownerChanged = null;
let mimeRead = () => ['text/plain'];
let text = 'synthetic first clipboard';
let hookFails = false;
globalThis.__captureShell = {
    St: { ClipboardType: { CLIPBOARD: 1 }, Clipboard: { get_default: () => ({
                get_mimetypes: () => mimeRead(),
                get_text: (_type, done) => done(null, text),
            }) } },
    Meta: { SelectionType: { SELECTION_CLIPBOARD: 1 } },
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_CONTINUE: true, SOURCE_REMOVE: false,
        timeout_add: () => 1, source_remove: () => { } },
};
globalThis.global = { display: { get_selection: () => ({
            connect: (_signal, changed) => {
                if (hookFails)
                    throw new Error('no owner signal');
                ownerChanged = () => changed(null, 1);
                return 1;
            }, disconnect: () => { },
        }) } };
const { CaptureRelay } = await import('../src/capture.js');
function fixture(failedHook = false) {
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
    const relay = new CaptureRelay(ipc, new PollDiff());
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
