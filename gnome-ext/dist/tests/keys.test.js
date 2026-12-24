import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MacroKeys, keyval, MAX_STROKES, MODIFIER_WAIT_MS, SEND_LIMIT_MS, SESSION_IDLE_MS } from '../src/keys.js';
function fake() {
    const state = {
        now: 0, window: { id: 7, title: 'work', ids: ['editor'], shell: false },
        held: false, target: null, sleepMs: 0, fail: false,
        events: [], down: new Set(),
        /** Runs inside each sleep: what happens while an op waits. */
        during: null,
    };
    const host = {
        now: () => state.now,
        sleep: async (ms) => { state.now += state.sleepMs || ms; await state.during?.(); },
        focused: () => state.window,
        focusedId: () => state.window?.id ?? null,
        modifiersHeld: () => state.held,
        press: (keyvals) => {
            for (const key of keyvals) {
                state.down.add(key);
                state.events.push(`+${key.toString(16)}`);
            }
            for (const key of [...keyvals].reverse()) {
                state.down.delete(key);
                state.events.push(`-${key.toString(16)}`);
            }
            if (state.fail)
                throw new Error('keyboard gone');
        },
        takeTarget: () => { const target = state.target; state.target = null; return target; },
        paste: async (params) => ({ id: params.id, ok: true, injected: true }),
    };
    const macro = new MacroKeys(host);
    let id = 0;
    const op = (name, more = {}) => macro.handle({ id: ++id, op: name, target: 7, ...more });
    const strokes = (n) => Array.from({ length: n }, () => ({ key: 'a' }));
    const keys = (n) => op('keys', { strokes: strokes(n) });
    const pressed = () => state.events.filter((e) => e.startsWith('+')).length;
    return { state, macro, op, keys, pressed };
}
async function begun() {
    const h = fake();
    assert.equal((await h.op('begin')).ok, true);
    return h;
}
test('begin replies the window it types into', async () => {
    const { op } = fake();
    assert.deepEqual(await op('begin'), { id: 1, ok: true, injected: false, target: 7, programs: ['editor'] });
});
test('begin takes the popup target and waits for the focus to come back to it', async () => {
    const h = fake();
    h.state.target = { id: 7 };
    const work = h.state.window;
    h.state.window = { id: 8, title: 'clipmonger', ids: ['com.martinambrus.clipmonger'], shell: false };
    h.state.during = () => { h.state.window = work; };
    assert.equal((await h.op('begin', { picked: true })).target, 7);
    assert.equal(h.state.target, null);
    h.state.target = { id: 9 };
    assert.equal((await h.op('begin', { picked: true })).reason, 'focus');
    assert.equal((await h.keys(1)).reason, 'unknown_session');
});
test('a begin that was not picked leaves the target of a dismissed popup alone', async () => {
    const h = fake();
    h.state.target = { id: 9 };
    assert.equal((await h.op('begin')).target, 7);
    assert.deepEqual(h.state.target, { id: 9 });
});
test('begin refuses Clipmonger, panels, the desktop and no window', async () => {
    const windows = [
        [null, 'no_window'],
        [{ id: 7, title: 'clipmonger', ids: [], shell: false }, 'refused_window'],
        [{ id: 7, title: 'Settings', ids: ['com.martinambrus.clipmonger'], shell: false }, 'refused_window'],
        [{ id: 7, title: '', ids: [], shell: true }, 'refused_window'],
    ];
    for (const [window, reason] of windows) {
        const h = fake();
        h.state.window = window;
        const done = await h.op('begin');
        assert.deepEqual([done.ok, done.reason], [false, reason]);
        assert.equal((await h.keys(1)).reason, 'unknown_session');
    }
});
test('keys presses each stroke with its modifiers around the key', async () => {
    const { op, state } = await begun();
    const done = await op('keys', { strokes: [{ key: 'Tab', mods: ['super', 'ctrl'] }, { key: 'Digit1' }] });
    assert.deepEqual([done.ok, done.injected, done.sent], [true, true, 2]);
    assert.deepEqual(state.events, ['+ffe3', '+ffeb', '+ff09', '-ff09', '-ffeb', '-ffe3', '+31', '-31']);
});
test('every canonical key name has a keyval', () => {
    const names = ['Space', 'Tab', 'Enter', 'Escape', 'Backspace', 'Delete', 'Insert', 'Home', 'End', 'Comma', 'Period', 'Slash',
        'Semicolon', 'Quote', 'Backquote', 'Backslash', 'Minus', 'Equal', 'BracketLeft', 'BracketRight', 'PageUp', 'PageDown',
        'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'a', 'z', 'Digit0', 'Digit9', 'F1', 'F12'];
    for (const name of names)
        assert.notEqual(keyval(name), null, name);
    assert.equal(keyval('F12'), 0xffc9);
    for (const name of ['A', 'F13', 'Menu', 'toString', ''])
        assert.equal(keyval(name), null, name);
});
test('a stroke that cannot be sent refuses the whole op', async () => {
    const { op, pressed } = await begun();
    for (const [strokes, reason] of [
        [[{ key: 'a' }, { key: 'F13' }], 'bad_key'], [[{ key: 'a' }, { key: 'b', mods: ['hyper'] }], 'malformed'],
        [[null], 'malformed'], ['a', 'malformed'],
    ]) {
        const done = await op('keys', { strokes });
        assert.deepEqual([done.ok, done.reason, done.sent], [false, reason, 0]);
    }
    assert.equal(pressed(), 0);
});
test('more than the cap is refused whole', async () => {
    const h = await begun();
    assert.equal((await h.keys(MAX_STROKES + 1)).reason, 'too_many');
    assert.equal(h.pressed(), 0);
    assert.equal((await h.keys(MAX_STROKES)).sent, MAX_STROKES);
});
test('a focus change halfway stops the keys', async () => {
    const h = await begun();
    h.state.during = () => { if (h.pressed() === 2)
        h.state.window = { id: 9, title: 'other', ids: [], shell: false }; };
    const done = await h.keys(5);
    assert.deepEqual([done.ok, done.injected, done.reason, done.sent], [false, true, 'focus', 2]);
    assert.equal(h.pressed(), 2);
    assert.equal(h.state.down.size, 0);
});
test('stop, end, a new begin and disable interrupt running keys with all keys released', async () => {
    for (const how of ['stop', 'end', 'begin', 'disable']) {
        const h = await begun();
        h.state.during = () => {
            if (h.pressed() !== 2)
                return;
            h.state.during = null;
            return how === 'disable' ? h.macro.disable() : h.op(how);
        };
        const done = await h.keys(5);
        assert.deepEqual([done.ok, done.reason, done.sent], [false, 'stopped', 2], how);
        assert.equal(h.pressed(), 2, how);
        assert.equal(h.state.down.size, 0, how);
    }
});
test('a disabled session takes no more ops', async () => {
    const h = await begun();
    h.macro.disable();
    assert.equal((await h.keys(1)).ok, false);
    assert.equal((await h.op('begin')).ok, false);
    assert.equal(h.pressed(), 0);
});
test('disable while begin waits for the focus starts no session', async () => {
    const h = fake();
    h.state.window = null;
    h.state.during = () => h.macro.disable();
    assert.equal((await h.op('begin')).reason, 'stopped');
});
test('only one op types at a time, and stop keeps the session', async () => {
    const h = await begun();
    let other;
    h.state.during = async () => {
        h.state.during = null;
        other = (await h.keys(1)).reason;
        await h.op('stop');
    };
    assert.equal((await h.keys(3)).reason, 'stopped');
    assert.equal(other, 'busy');
    assert.equal((await h.keys(1)).ok, true);
});
test('held modifiers are waited for, then refused, and stop ends the wait', async () => {
    const h = await begun();
    h.state.held = true;
    h.state.during = () => { h.state.held = false; };
    assert.equal((await h.keys(1)).sent, 1);
    h.state.held = true;
    h.state.during = null;
    const started = h.state.now;
    assert.equal((await h.keys(1)).reason, 'modifiers');
    assert.equal(h.state.now - started, MODIFIER_WAIT_MS);
    h.state.during = () => h.op('stop');
    assert.equal((await h.keys(1)).reason, 'stopped');
    assert.equal(h.pressed(), 1);
});
test('the time limit stops the sequence', async () => {
    const h = await begun();
    h.state.sleepMs = SEND_LIMIT_MS / 4;
    const done = await h.keys(20);
    assert.deepEqual([done.reason, done.sent], ['timeout', 4]);
});
test('a failed press reports how many strokes went out', async () => {
    const h = await begun();
    h.state.during = () => { h.state.fail = true; };
    const done = await h.keys(3);
    assert.deepEqual([done.ok, done.reason, done.sent, done.error], [false, 'failed', 1, 'keyboard gone']);
});
test('ops for an unknown session and unknown ops are refused', async () => {
    const h = await begun();
    for (const name of ['keys', 'paste', 'stop', 'end']) {
        assert.equal((await h.op(name, { target: 9, strokes: [{ key: 'a' }] })).reason, 'unknown_session', name);
    }
    assert.equal((await h.op('copy')).reason, 'malformed');
    assert.equal((await h.macro.handle({ op: 'begin' })).reason, 'malformed');
    assert.equal(h.pressed(), 0);
});
test('a session ends after two minutes without an op', async () => {
    const h = await begun();
    h.state.now += SESSION_IDLE_MS;
    assert.equal((await h.keys(1)).ok, true);
    h.state.now += SESSION_IDLE_MS + 1;
    assert.equal((await h.keys(1)).reason, 'unknown_session');
});
