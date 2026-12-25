import './native-checksum.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import * as plan from '../src/pasteplan.js';
import * as macro from '../src/keys.js';
// Run the actual Shell glue with a private clipboard and keyboard, never a
// session clipboard. GI imports are supplied by the harness.
function harness(previous = 'previous selection', ids = ['kitty'], failure) {
    const writes = [];
    const keys = [];
    let primary = previous;
    let owner = previous === null ? null : {};
    let handler = null;
    const selection = {
        connect: (_, callback) => { handler = callback; return 1; },
        disconnect: () => { handler = null; },
        get_mimetypes: () => owner ? ['text/plain'] : [],
        unset_owner: (_, expected) => { if (owner === expected)
            owner = null; },
    };
    const clipboard = {
        set_text: (sel, text) => {
            if (sel === 1 && failure === 'write')
                throw new Error('PRIMARY write failed');
            writes.push({ selection: sel, text });
            if (sel === 1) {
                primary = text;
                owner = {};
                handler?.(selection, 1, owner);
            }
        },
        set_content: (sel, _mime, bytes) => clipboard.set_text(sel, new TextDecoder().decode(bytes)),
        get_text: (_, done) => done(clipboard, primary),
    };
    const notices = [];
    const mocks = {
        ...plan, ...macro, St: { Clipboard: { get_default: () => clipboard }, ClipboardType: { CLIPBOARD: 0, PRIMARY: failure === 'unsupported' ? undefined : 1 } },
        Meta: { SelectionType: { SELECTION_PRIMARY: 1 } },
        GLib: { get_monotonic_time: () => Date.now() * 1000, PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false, Bytes: { new: (b) => b },
            timeout_add: (_, _ms, callback) => { queueMicrotask(callback); return 1; }, source_remove: () => { } },
        Clutter: { ModifierType: { CONTROL_MASK: 1, MOD1_MASK: 2, SHIFT_MASK: 4, SUPER_MASK: 8, MOD4_MASK: 16 } }, notify: (_, body) => { notices.push(body); }, POPUP_TITLE: 'Clipmonger', windowAppIds: () => ids, text: (id) => id,
        base64Decode: (b) => new Uint8Array(Buffer.from(b, 'base64')),
    };
    const source = readFileSync(new URL('../../src/paste.ts', import.meta.url), 'utf8');
    const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
        .replace(/^import .*;\n/gm, '').replace(/export /g, '');
    const Assist = new Function(...Object.keys(mocks), `${code}; return PasteAssist;`)(...Object.values(mocks));
    const assist = new Assist();
    assist.pressKeys = (k) => { keys.push(k); };
    globalThis.global = { display: { get_selection: () => { if (failure === 'connect')
                throw new Error('PRIMARY unavailable'); return selection; }, get_focus_window: () => ({ get_stable_sequence: () => 7, get_title: () => 'xterm' }) }, get_pointer: () => [0, 0, 0] };
    assist.targetFocused();
    const select = (text) => { primary = text; owner = {}; handler?.(selection, 1, owner); };
    return { assist, Assist, writes, keys, select, hasOwner: () => owner !== null,
        glib: mocks.GLib, clipboard, selection, connected: () => handler !== null, notices };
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
    for (const failure of ['unsupported', 'connect', 'write']) {
        for (const ids of [['kitty'], ['editor']]) {
            const { assist, keys } = harness('previous selection', ids, failure);
            const result = await assist.assist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] });
            assert.equal(result.injected, true);
            assert.deepEqual(keys, [plan.pasteKeys(ids[0] === 'kitty' ? 'ctrl+shift+v' : 'ctrl+v')]);
        }
    }
});
// A window the user works in (sequence 7) and the popup, on a clock the test moves.
function popupHarness(ids) {
    const windows = {
        app: { get_stable_sequence: () => 7, get_title: () => 'work' },
        popup: { get_stable_sequence: () => 8, get_title: () => 'Clipmonger' },
    };
    const h = harness('previous selection', ids);
    let focused = windows.app;
    let focusChanged = () => { };
    Object.assign(globalThis.global.display, {
        get_focus_window: () => focused,
        connect: (_, callback) => { focusChanged = callback; return 2; },
    });
    h.assist.enable();
    const focus = (name) => { focused = windows[name]; focusChanged(); };
    return { ...h, focus };
}
const minutes = (n) => n * 60 * 1000;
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
function closedLongAgo(t) {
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
    const warn = t.mock.method(console, 'warn', () => { });
    const { assist, Assist } = harness('previous selection', ['editor'], 'unsupported');
    // A screen unlock makes a new PasteAssist from the same loaded module.
    const next = new Assist();
    next.pressKeys = () => { };
    next.targetFocused();
    const request = { id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'shift+insert' }] };
    await assist.assist(request);
    await next.assist(request);
    assert.equal(warn.mock.callCount(), 1);
});
function clearing(holds) {
    const h = harness();
    const marked = [];
    const capture = {
        holds: (token) => token === holds,
        clipboardToken: () => 'epoch:2',
        emptyClipboard: (write) => write(),
        markSelfWrite: (offers) => marked.push(offers),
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
function manualTimers(h) {
    const timers = new Map();
    let next = 1;
    Object.assign(h.glib, {
        timeout_add: (_, ms, fn) => { const id = next++; timers.set(id, { ms, fn }); return id; },
        source_remove: (id) => { assert.ok(timers.delete(id), 'unknown source'); },
    });
    const settle = () => new Promise((resolve) => setImmediate(resolve));
    const fire = async () => {
        await settle();
        const [id, timer] = [...timers][0];
        timers.delete(id);
        timer.fn();
        await settle();
    };
    return { timers, settle, fire };
}
const textRequest = (chord) => ({ id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord }] });
// Each stage is a place where a paste can be waiting when the screen locks.
const stages = [
    { name: 'the focus to settle', chord: 'ctrl+v', fired: 1, arrange: () => {
            Object.assign(globalThis.global.display, { get_focus_window: () => ({ get_stable_sequence: () => 8, get_title: () => 'Clipmonger' }) });
        } },
    { name: 'the pause before the key', chord: 'ctrl+v', fired: 0, arrange: () => { } },
    { name: 'held modifiers', chord: 'ctrl+v', fired: 2, arrange: () => {
            globalThis.global.get_pointer = () => [0, 0, 1];
        } },
    { name: 'the old PRIMARY text', chord: 'shift+insert', fired: 1, arrange: (h) => { h.clipboard.get_text = () => { }; } },
    { name: 'the pause before Shift+Insert', chord: 'shift+insert', fired: 1, arrange: () => { } },
];
for (const stage of stages) {
    test(`disable while a paste waits for ${stage.name} sends no key and writes nothing more`, async () => {
        const h = harness();
        const { timers, settle, fire } = manualTimers(h);
        stage.arrange(h);
        const running = h.assist.assist(textRequest(stage.chord));
        for (let i = 0; i < stage.fired; i++)
            await fire();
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
    let arrive = () => { };
    const running = h.assist.assist({ id: 1, mime: 'text/plain', chunks: 1, size: 2, inject: true }, () => new Promise((resolve) => { arrive = resolve; }));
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
        const display = globalThis.global.display;
        if (wait === 'held modifiers')
            globalThis.global.get_pointer = () => [0, 0, 1];
        const running = h.assist.assist(textRequest('ctrl+v'));
        if (wait === 'held modifiers')
            await fire(); // the pause before the key
        await settle();
        display.get_focus_window = () => ({ get_stable_sequence: () => 9, get_title: () => 'other' });
        globalThis.global.get_pointer = () => [0, 0, 0];
        await fire();
        assert.equal((await running).injected, false, wait);
        assert.deepEqual(h.keys, [], wait);
        assert.deepEqual(h.notices, ['gext.copied_press_ctrl_v'], wait);
    }
});
test('the paste hints follow the system notifications setting', async () => {
    const none = { id: 1, mime: 'text/plain', data_b64: 'aGk=', inject: true, methods: [{ app: '*', chord: 'none' }] };
    for (const [notices, expected] of [[true, ['paste.manual']], [false, []]]) {
        const h = harness();
        h.assist.notices = notices;
        await h.assist.assist(none);
        assert.deepEqual(h.notices, expected);
        const moved = harness();
        moved.assist.notices = notices;
        const { settle, fire } = manualTimers(moved);
        const running = moved.assist.assist(textRequest('ctrl+v'));
        await settle();
        globalThis.global.display.get_focus_window = () => ({ get_stable_sequence: () => 9, get_title: () => 'other' });
        await fire();
        assert.equal((await running).injected, false);
        assert.deepEqual(moved.notices, notices ? ['gext.copied_press_ctrl_v'] : []);
    }
});
// A macro session over the real Shell glue: the window 7 the user works in.
async function macroSession(ids = ['editor']) {
    const h = popupHarness(ids);
    h.focus('popup');
    h.focus('app');
    const begun = await h.assist.assist({ id: 1, op: 'begin' });
    assert.deepEqual([begun.ok, begun.target, begun.programs, begun.paste_methods], [true, 7, ids, 1]);
    return h;
}
const clip = { op: 'paste', target: 7, mime: 'text/plain', data_b64: 'aGk=' };
test('macro ops send keys and pastes into the session window', async () => {
    const { assist, keys, writes } = await macroSession();
    const sent = await assist.assist({ id: 2, op: 'keys', target: 7, strokes: [{ key: 'a', mods: ['ctrl'] }, { key: 'Tab' }] });
    assert.deepEqual([sent.ok, sent.sent], [true, 2]);
    const chord = await assist.assist({ id: 3, op: 'paste', target: 7 });
    assert.deepEqual([chord.ok, chord.sent], [true, 1]);
    for (const id of [4, 5]) {
        const pasted = await assist.assist({ id, ...clip });
        assert.deepEqual([pasted.ok, pasted.injected, pasted.sent], [true, true, 1]);
    }
    assert.deepEqual(keys, [[0xffe3, 0x61], [0xff09], [0xffe3, 0x76], [0xffe3, 0x76], [0xffe3, 0x76]]);
    assert.deepEqual(writes, [{ selection: 0, text: 'hi' }, { selection: 0, text: 'hi' }]);
    assert.equal((await assist.assist({ id: 6, op: 'end', target: 7 })).ok, true);
    assert.equal((await assist.assist({ id: 7, ...clip })).reason, 'unknown_session');
});
test('a macro paste leaves the popup target to the next paste', async () => {
    const { assist, keys, focus } = await macroSession();
    focus('popup');
    focus('app');
    await assist.assist({ id: 2, ...clip });
    const later = await assist.assist({ id: 3, mime: 'text/plain', data_b64: 'aGk=', inject: true });
    assert.equal(later.injected, true);
    assert.equal(keys.length, 2);
});
test('a macro paste stopped while its data is fetched writes and presses nothing', async () => {
    for (const how of ['stop', 'focus', 'disable']) {
        const { assist, keys, writes, focus } = await macroSession();
        const done = await assist.assist({ id: 2, op: 'paste', target: 7, mime: 'text/plain', size: 2, chunks: 1 }, async () => {
            if (how === 'stop')
                await assist.assist({ id: 3, op: 'stop', target: 7 });
            else if (how === 'focus')
                focus('popup');
            else
                assist.disable();
            return 'aGk=';
        });
        assert.deepEqual([done.ok, done.reason], [false, how === 'focus' ? 'focus' : 'stopped'], how);
        assert.deepEqual([keys, writes], [[], []], how);
    }
});
test('a macro paste is not pressed after a stop during the settle wait', async () => {
    for (const chord of ['ctrl+v', 'shift+insert']) {
        const { assist, keys } = await macroSession();
        const pending = assist.assist({ id: 2, ...clip, methods: [{ app: '*', chord }] });
        await assist.assist({ id: 3, op: 'stop', target: 7 });
        const done = await pending;
        assert.deepEqual([done.ok, done.reason, keys], [false, 'stopped', []], chord);
    }
});
test('a macro paste follows the paste method of the session window', async () => {
    const off = await macroSession();
    for (const request of [{ op: 'paste', target: 7 }, clip]) {
        const done = await off.assist.assist({ id: 2, ...request, methods: [{ app: '*', chord: 'none' }] });
        assert.deepEqual([done.ok, done.reason], [false, 'paste_off']);
    }
    assert.deepEqual(off.keys, []);
    const terminal = await macroSession(['kitty']);
    await terminal.assist.assist({ id: 2, op: 'paste', target: 7, methods: [{ app: '*', chord: 'shift+insert' }] });
    assert.deepEqual(terminal.keys, [plan.pasteKeys('ctrl+shift+v')]);
});
test('a macro paste that cannot be pressed leaves the telling to the daemon', async () => {
    const { assist, keys, notices } = await macroSession();
    globalThis.global.get_pointer = () => [0, 0, 4];
    const done = await assist.assist({ id: 2, ...clip });
    assert.deepEqual([done.ok, done.reason, keys, notices], [false, 'not_pasted', [], []]);
});
test('disable ends a macro that waits for held modifiers and leaves no timer', async () => {
    const h = await macroSession();
    const { timers, settle } = manualTimers(h);
    globalThis.global.get_pointer = () => [0, 0, 4];
    const running = h.assist.assist({ id: 2, op: 'keys', target: 7, strokes: [{ key: 'Tab' }] });
    await settle();
    assert.equal(timers.size, 1);
    h.assist.disable();
    assert.equal(timers.size, 0);
    assert.equal((await running).reason, 'stopped');
    assert.deepEqual(h.keys, []);
});
