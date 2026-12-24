import './native-checksum.js';
import { test, type TestContext } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import * as plan from '../src/pasteplan.js';

// Run the actual Shell glue with a private clipboard and keyboard, never a
// session clipboard. GI imports are supplied by the harness.
function harness(previous: string | null = 'previous selection', ids = ['kitty'], failure?: 'connect' | 'write' | 'unsupported') {
  const writes: Array<{ selection: number; text: string }> = [];
  const keys: number[][] = [];
  let primary = previous;
  let owner: object | null = previous === null ? null : {};
  let handler: ((s: unknown, type: number, owner: object | null) => void) | null = null;
  const selection = {
    connect: (_: string, callback: typeof handler) => { handler = callback; return 1; },
    disconnect: () => { handler = null; },
    get_mimetypes: () => owner ? ['text/plain'] : [],
    unset_owner: (_: number, expected: object) => { if (owner === expected) owner = null; },
  };
  const clipboard = {
    set_text: (sel: number, text: string) => {
      if (sel === 1 && failure === 'write') throw new Error('PRIMARY write failed');
      writes.push({ selection: sel, text });
      if (sel === 1) { primary = text; owner = {}; handler?.(selection, 1, owner); }
    },
    set_content: (sel: number, _mime: string, bytes: Uint8Array) => clipboard.set_text(sel, new TextDecoder().decode(bytes)),
    get_text: (_: number, done: (c: unknown, text: string | null) => void) => done(clipboard, primary),
  };
  const notices: string[] = [];
  const mocks: Record<string, unknown> = {
    ...plan, St: { Clipboard: { get_default: () => clipboard }, ClipboardType: { CLIPBOARD: 0, PRIMARY: failure === 'unsupported' ? undefined : 1 } },
    Meta: { SelectionType: { SELECTION_PRIMARY: 1 } },
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false, Bytes: { new: (b: Uint8Array) => b },
      timeout_add: (_: number, _ms: number, callback: () => void) => { queueMicrotask(callback); return 1; }, source_remove: () => {} },
    Clutter: { ModifierType: { CONTROL_MASK: 1, MOD1_MASK: 2, SHIFT_MASK: 4, SUPER_MASK: 8, MOD4_MASK: 16 } }, notify: (_: string, body: string) => { notices.push(body); }, POPUP_TITLE: 'Clipmonger', windowAppIds: () => ids, text: (id: string) => id,
    base64Decode: (b: string) => new Uint8Array(Buffer.from(b, 'base64')),
  };
  const source = readFileSync(new URL('../../src/paste.ts', import.meta.url), 'utf8');
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
    .replace(/^import .*;\n/gm, '').replace(/export /g, '');
  const Assist = new Function(...Object.keys(mocks), `${code}; return PasteAssist;`)(...Object.values(mocks));
  const assist = new Assist();
  assist.pressKeys = (k: number[]) => { keys.push(k); };
  (globalThis as any).global = { display: { get_selection: () => { if (failure === 'connect') throw new Error('PRIMARY unavailable'); return selection; }, get_focus_window: () => ({ get_stable_sequence: () => 7, get_title: () => 'xterm' }) }, get_pointer: () => [0, 0, 0] };
  assist.targetFocused();
  const select = (text: string) => { primary = text; owner = {}; handler?.(selection, 1, owner); };
  return { assist, Assist, writes, keys, select, hasOwner: () => owner !== null,
    glib: mocks.GLib as any, clipboard, selection, connected: () => handler !== null, notices };
}

test('Shift+Insert publishes PRIMARY before injection and restores previous selection', async () => {
  const { assist, writes, keys } = harness();
  const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'cGlja2VkIGNsaXA=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] });
  assert.equal(result.injected, true);
  assert.deepEqual(keys, [[0xffe1, 0xff63]]);
  assert.deepEqual(writes.filter(w => w.selection === 1), [{ selection: 1, text: 'picked clip' }, { selection: 1, text: 'previous selection' }]);
});

test('Ctrl+V and clipboard-only assist never touch PRIMARY', async () => {
  for (const method of ['ctrl+v', 'none']) {
    const { assist, writes } = harness();
    await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: method }] });
    assert.deepEqual(writes.filter(w => w.selection === 1), []);
  }
});


test('PRIMARY restore respects identical later selections and releases an empty previous selection', async () => {
  const request = { id: 1, mime: 'text/plain', data_b64: 'cGlja2VkIGNsaXA=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] };
  const user = harness();
  user.assist.pressKeys = () => user.select('picked clip');
  await user.assist.assist(request);
  assert.deepEqual(user.writes.filter(w => w.selection === 1), [{ selection: 1, text: 'picked clip' }]);
  const empty = harness(null);
  await empty.assist.assist(request);
  assert.equal(empty.hasOwner(), false);
});

test('PRIMARY follows the restore setting and rolls back a failed chord', async () => {
  const request = { id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] };
  const kept = harness();
  await kept.assist.assist({ ...request, restore_primary: false });
  assert.deepEqual(kept.writes.filter(w => w.selection === 1), [{ selection: 1, text: 'hi' }]);
  const failed = harness();
  failed.assist.pressKeys = () => { throw new Error('injection refused'); };
  assert.equal((await failed.assist.assist(request)).injected, false);
  assert.deepEqual(failed.writes.filter(w => w.selection === 1), [{ selection: 1, text: 'hi' }, { selection: 1, text: 'previous selection' }]);
});


test('PRIMARY connection and write failures use the target clipboard shortcut', async () => {
  for (const failure of ['unsupported', 'connect', 'write'] as const) {
    for (const ids of [['kitty'], ['editor']]) {
      const { assist, keys } = harness('previous selection', ids, failure);
      const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] });
      assert.equal(result.injected, true);
      assert.deepEqual(keys, [plan.pasteKeys(ids[0] === 'kitty' ? 'ctrl+shift+v' : 'ctrl+v')]);
    }
  }
});

// A window the user works in (sequence 7) and the popup, on a clock the test moves.
function popupHarness(ids: string[]) {
  const windows = {
    app: { get_stable_sequence: () => 7, get_title: () => 'work' },
    popup: { get_stable_sequence: () => 8, get_title: () => 'Clipmonger' },
  };
  const h = harness('previous selection', ids);
  let focused = windows.app;
  let focusChanged = () => {};
  Object.assign((globalThis as any).global.display, {
    get_focus_window: () => focused,
    connect: (_: string, callback: () => void) => { focusChanged = callback; return 2; },
  });
  h.assist.enable();
  const focus = (name: keyof typeof windows) => { focused = windows[name]; focusChanged(); };
  return { ...h, focus };
}

const minutes = (n: number) => n * 60 * 1000;

test('a popup opened after long work in one window still pastes into it', async (t) => {
  t.mock.timers.enable({ apis: ['Date'] });
  const { assist, keys, focus } = popupHarness(['editor']);
  t.mock.timers.tick(minutes(11));
  focus('popup');
  focus('app');
  const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true });
  assert.equal(result.injected, true);
  assert.deepEqual(keys, [plan.pasteKeys('ctrl+v')]);
});

function closedLongAgo(t: TestContext) {
  t.mock.timers.enable({ apis: ['Date'] });
  const h = popupHarness(['nautilus']);
  h.focus('popup');
  h.focus('app');
  t.mock.timers.tick(minutes(11));
  return h;
}

test('the target of a popup closed long ago does not choose the copied files', async (t) => {
  const { assist, writes } = closedLongAgo(t);
  const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true,
    files_b64: Buffer.from('file:///tmp/a\r\n').toString('base64') });
  assert.deepEqual(writes, [{ selection: 0, text: 'hi' }]);
  assert.equal(result.injected, false);
});

test('the target of a popup closed long ago does not choose the paste method', async (t) => {
  const { assist } = closedLongAgo(t);
  const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true,
    methods: [{ app: 'nautilus', chord: 'none' }] });
  assert.equal(result.clipboard_only, undefined);
});

test('a missing PRIMARY selection is warned about once per Shell process', async (t) => {
  const warn = t.mock.method(console, 'warn', () => {});
  const { assist, Assist } = harness('previous selection', ['editor'], 'unsupported');
  // A screen unlock makes a new PasteAssist from the same loaded module.
  const next = new Assist();
  next.pressKeys = () => {};
  next.targetFocused();
  const request = { id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] };
  await assist.assist(request);
  await next.assist(request);
  assert.equal(warn.mock.callCount(), 1);
});

function clearing(holds: string) {
  const h = harness();
  const marked: unknown[] = [];
  const capture = {
    holds: (token: string) => token === holds,
    clipboardToken: () => 'epoch:2',
    emptyClipboard: (write: () => void) => write(),
    markSelfWrite: (offers: unknown) => marked.push(offers),
  };
  return { ...h, assist: new h.Assist(capture), marked };
}

test('clear_if empties only the content its token names', () => {
  const { assist, writes } = clearing('epoch:1');
  assert.deepEqual(assist.replaceIf({ id: 3, token: 'other:1' }), { id: 3, result: 'changed' });
  assert.deepEqual(writes, []);
  assert.deepEqual(assist.replaceIf({ id: 4, token: 'epoch:1' }), { id: 4, result: 'done', token: 'epoch:2' });
  assert.deepEqual(writes, [{ selection: 0, text: '' }]);
});

test('clear_if can put another clip there as our own write', () => {
  const { assist, writes, marked } = clearing('epoch:1');
  const done = assist.replaceIf({ id: 5, token: 'epoch:1', mime: 'text/plain', data_b64: 'bmV4dA==' });
  assert.equal(done.result, 'done');
  assert.deepEqual(writes, [{ selection: 0, text: 'next' }]);
  assert.equal(marked.length, 1);
});

test('clear_if refuses a malformed request', () => {
  const { assist, writes } = clearing('epoch:1');
  assert.equal(assist.replaceIf({ id: 6 }).result, 'failed');
  assert.deepEqual(writes, []);
});

// Timers that only run when the test says so.
function manualTimers(h: ReturnType<typeof harness>) {
  const timers = new Map<number, { ms: number; fn: () => unknown }>();
  let next = 1;
  Object.assign(h.glib, {
    timeout_add: (_: number, ms: number, fn: () => unknown) => { const id = next++; timers.set(id, { ms, fn }); return id; },
    source_remove: (id: number) => { assert.ok(timers.delete(id), 'unknown source'); },
  });
  const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
  const fire = async () => {
    await settle();
    const [id, timer] = [...timers][0];
    timers.delete(id);
    timer.fn();
    await settle();
  };
  return { timers, settle, fire };
}

const textRequest = (chord: string) => ({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord }] });

// Each stage is a place where a paste can be waiting when the screen locks.
const stages: Array<{ name: string; chord: string; arrange: (h: ReturnType<typeof harness>) => void; fired: number }> = [
  { name: 'the focus to settle', chord: 'ctrl+v', fired: 1, arrange: () => {
    Object.assign((globalThis as any).global.display, { get_focus_window: () => ({ get_stable_sequence: () => 8, get_title: () => 'Clipmonger' }) });
  } },
  { name: 'the pause before the key', chord: 'ctrl+v', fired: 0, arrange: () => {} },
  { name: 'held modifiers', chord: 'ctrl+v', fired: 2, arrange: () => {
    (globalThis as any).global.get_pointer = () => [0, 0, 1];
  } },
  { name: 'the old PRIMARY text', chord: 'shift+insert', fired: 1, arrange: (h) => { h.clipboard.get_text = () => {}; } },
  { name: 'the pause before Shift+Insert', chord: 'shift+insert', fired: 1, arrange: () => {} },
];

for (const stage of stages) {
  test(`disable while a paste waits for ${stage.name} sends no key and writes nothing more`, async () => {
    const h = harness();
    const { timers, settle, fire } = manualTimers(h);
    stage.arrange(h);
    const running = h.assist.assist(textRequest(stage.chord));
    for (let i = 0; i < stage.fired; i++) await fire();
    await settle();
    assert.ok(timers.size > 0, 'the paste is waiting');
    const written = h.writes.length;
    h.assist.disable();
    assert.equal(timers.size, 0);
    assert.equal(h.connected(), false);
    const result = await running;
    assert.equal(result.injected, false);
    assert.deepEqual(h.keys, []);
    assert.equal(h.writes.length, written);
    assert.deepEqual(h.notices, []);
    assert.equal(timers.size, 0);
  });
}

test('disable while PRIMARY waits to be restored leaves it and ends the wait', async () => {
  const h = harness();
  const { timers, settle, fire } = manualTimers(h);
  const running = h.assist.assist(textRequest('shift+insert'));
  await fire(); // the pause before the key
  await fire(); // the pause inside the PRIMARY paste
  assert.equal(h.keys.length, 1);
  assert.equal(timers.size, 1);
  const written = h.writes.length;
  h.assist.disable();
  await settle();
  assert.equal(timers.size, 0);
  assert.equal(h.connected(), false);
  assert.equal((await running).injected, true);
  assert.equal(h.writes.length, written);
});

test('a paste whose data arrives after disable writes nothing', async () => {
  const h = harness();
  let arrive: (data: string) => void = () => {};
  const running = h.assist.assist({ id: 1, mime: 'text/plain', chunks: 1, size: 2, inject: true },
    () => new Promise<string>((resolve) => { arrive = resolve; }));
  h.assist.disable();
  arrive('aGk=');
  assert.equal((await running).ok, false);
  assert.deepEqual(h.writes, []);
  assert.deepEqual(h.keys, []);
});

test('a paste asked of a disabled assist writes nothing', async () => {
  const { assist, writes, keys } = harness();
  assist.disable();
  assert.equal((await assist.assist(textRequest('ctrl+v'))).ok, false);
  assert.deepEqual(writes, []);
  assert.deepEqual(keys, []);
});

test('disable disposes the virtual keyboard at once', () => {
  const { assist } = harness();
  let disposed = 0;
  assist.keyboard = { run_dispose: () => { disposed++; } };
  assist.disable();
  assert.equal(disposed, 1);
  assert.equal(assist.keyboard, null);
});

test('a focus change while the paste waits sends no key into the other window', async () => {
  for (const wait of ['the pause before the key', 'held modifiers']) {
    const h = harness();
    const { settle, fire } = manualTimers(h);
    const display = (globalThis as any).global.display;
    if (wait === 'held modifiers') (globalThis as any).global.get_pointer = () => [0, 0, 1];
    const running = h.assist.assist(textRequest('ctrl+v'));
    if (wait === 'held modifiers') await fire(); // the pause before the key
    await settle();
    display.get_focus_window = () => ({ get_stable_sequence: () => 9, get_title: () => 'other' });
    (globalThis as any).global.get_pointer = () => [0, 0, 0];
    await fire();
    assert.equal((await running).injected, false, wait);
    assert.deepEqual(h.keys, [], wait);
    assert.deepEqual(h.notices, ['gext.copied_press_ctrl_v'], wait);
  }
});
