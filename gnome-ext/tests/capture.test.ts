import test from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { readFileSync } from 'node:fs';
import { PollDiff } from '../src/polddiff.js';
import { createIdGen, type Envelope } from '../src/codec.js';
import type { IpcClient } from '../src/ipc.js';

register('./shell-loader.js', import.meta.url);
let ownerChanged: (() => void) | null = null;
let mimeRead: () => string[] | Promise<string[]> = () => ['text/plain'];
let text = 'synthetic first clipboard';
let hookFails = false;
let contentReads: string[] = [];
let textReads = 0;
(globalThis as any).__captureShell = {
  St: { ClipboardType: { CLIPBOARD: 1 }, Clipboard: { get_default: () => ({
    get_mimetypes: () => mimeRead(),
    get_text: (_type: number, done: (_c: unknown, value: string) => void) => { textReads++; done(null, text); },
    get_content: (_type: number, mime: string, done: (_c: unknown, value: unknown) => void) => {
      contentReads.push(mime); done(null, { get_data: () => new Uint8Array([1, 2]) });
    },
  }) } },
  Meta: { SelectionType: { SELECTION_CLIPBOARD: 1 } },
  GLib: { PRIORITY_DEFAULT: 0, SOURCE_CONTINUE: true, SOURCE_REMOVE: false,
    timeout_add: () => 1, source_remove: () => {} },
};
(globalThis as any).global = { display: { get_selection: () => ({
  connect: (_signal: string, changed: (_s: unknown, type: number) => void) => {
    if (hookFails) throw new Error('no owner signal');
    ownerChanged = () => changed(null, 1);
    return 1;
  }, disconnect: () => {},
}) } };
const { CaptureRelay } = await import('../src/capture.js');

function fixture(failedHook = false, diff = new PollDiff()) {
  contentReads = [];
  textReads = 0;
  ownerChanged = null;
  hookFails = failedHook;
  mimeRead = () => ['text/plain'];
  text = 'synthetic first clipboard';
  const frames: Envelope[] = [];
  let reject = false;
  const ipc = { nextId: createIdGen(), relay: { capturePaused: false, recordSuccess() {}, recordFailure() {} },
    request: async (frame: Envelope) => { frames.push(frame); if (reject) throw new Error('offline'); },
  };
  const relay = new CaptureRelay(ipc as unknown as IpcClient, diff);
  relay.start();
  return { frames, relay, fail: () => { reject = true; }, recover: () => { reject = false; },
    poll: () => (relay as unknown as { pollOnce(): Promise<void> }).pollOnce() };
}
function flags(frames: Envelope[]): boolean[] {
  return frames.filter(f => f.method === 'capture.report').map(f => (f.params as { event: { initial: boolean } }).event.initial);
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
    if (during) mimeRead = async () => { ownerChanged!(); return ['text/plain']; };
    else ownerChanged!();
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
  mimeRead = () => readFileSync(new URL('../../tests/fixtures/calc-targets.txt', import.meta.url), 'utf8')
    .trimEnd().split('\n').slice(1);
  await f.poll();
  assert.equal(textReads, 1);
  assert.deepEqual(contentReads, ['text/rtf', 'text/html', 'image/png']);
  const report = f.frames.find((frame) => frame.method === 'capture.report');
  assert.ok(report);
  const params = report.params as any;
  assert.equal(params.payloads['text/plain'], 'c3ludGhldGljIGZpcnN0IGNsaXBib2FyZA==');
  assert.ok(params.event.offers.some((offer: any) => offer.mime.includes('embed-source')));
  assert.ok(params.event.offers.every((offer: any) => offer.mime.length <= 128 && offer.mime.includes('/')));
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
  assert.ok((report.params as any).event.offers.length <= 32);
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
  assert.equal((report.params as any).event.sensitive, true);
  assert.deepEqual((report.params as any).event.offers, []);
  f.relay.stop();
});
