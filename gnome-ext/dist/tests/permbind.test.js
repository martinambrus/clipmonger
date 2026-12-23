import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parsePermanents, bindPlan, grabFlags } from '../src/permbind.js';
test('parsePermanents keeps permanents with a parseable hotkey', () => {
    assert.deepEqual(parsePermanents({ permanents: [
            { id: 'a', name: 'Sig', hotkey: 'ctrl+alt+1' },
            { id: 'b', name: 'No key', hotkey: null },
            { id: 'c', name: 'Bad', hotkey: 'ctrl+' },
        ] }), [{ id: 'a', accel: '<Control><Alt>1' }]);
    assert.deepEqual(parsePermanents(null), []);
});
test('parsePermanents binds extra hotkeys (paste as plain text) with the permanents', () => {
    assert.deepEqual(parsePermanents({
        permanents: [{ id: 'a', hotkey: 'ctrl+alt+1' }],
        extra_hotkeys: [{ id: 'plain', hotkey: 'ctrl+alt+v' }],
    }), [{ id: 'a', accel: '<Control><Alt>1' }, { id: 'plain', accel: '<Control><Alt>v' }]);
    assert.deepEqual(parsePermanents({ permanents: [], extra_hotkeys: 'junk' }), []);
});
test('bindPlan grabs new, releases removed and rebinds changed chords', () => {
    const bound = { a: '<Control><Alt>1', b: '<Control><Alt>2' };
    const plan = bindPlan(bound, [{ id: 'a', accel: '<Control><Alt>1' }, { id: 'b', accel: '<Control><Alt>3' }, { id: 'c', accel: '<Control><Alt>4' }]);
    assert.deepEqual(plan.release, ['b']);
    assert.deepEqual(plan.grab, [{ id: 'b', accel: '<Control><Alt>3' }, { id: 'c', accel: '<Control><Alt>4' }]);
    assert.deepEqual(bindPlan(bound, []).release, ['a', 'b']);
    assert.deepEqual(bindPlan({}, []).grab, []);
});
test('a held chord fires once: the grab ignores autorepeat', () => {
    assert.equal(grabFlags({ NONE: 0, IGNORE_AUTOREPEAT: 16 }), 16);
    assert.equal(grabFlags({ NONE: 0 }), 0);
});
