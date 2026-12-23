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
  const mocks: Record<string, unknown> = {
    ...plan, St: { Clipboard: { get_default: () => clipboard }, ClipboardType: { CLIPBOARD: 0, PRIMARY: failure === 'unsupported' ? undefined : 1 } },
    Meta: { SelectionType: { SELECTION_PRIMARY: 1 } },
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false, Bytes: { new: (b: Uint8Array) => b },
      timeout_add: (_: number, _ms: number, callback: () => void) => { queueMicrotask(callback); return 1; }, source_remove: () => {} },
    Clutter: { ModifierType: { CONTROL_MASK: 1, MOD1_MASK: 2, SHIFT_MASK: 4, SUPER_MASK: 8, MOD4_MASK: 16 } }, notify: () => {}, POPUP_TITLE: 'Clipmonger', windowAppIds: () => ids,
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
  return { assist, Assist, writes, keys, select, hasOwner: () => owner !== null };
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
