import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import * as binding from '../src/permbind.js';
// The actual Shell glue over a display that refuses the accelerators in `taken`.
function harness(taken) {
    let next = 1;
    const display = { grab_accelerator: (accel) => (taken.has(accel) ? 0 : next++), ungrab_accelerator: () => { } };
    globalThis.global = { display };
    const mocks = {
        ...binding, Meta: { KeyBindingFlags: { NONE: 0 }, external_binding_name_for_action: String },
        Shell: { ActionMode: { NORMAL: 1, OVERVIEW: 2 } }, wm: { allowKeybinding: () => { } },
        isWaylandSession: () => true, permanentExecRequest: () => ({}),
    };
    const source = readFileSync(new URL('../../src/permhotkeys.ts', import.meta.url), 'utf8');
    const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
        .replace(/^import .*;\n/gm, '').replace(/export /g, '');
    const Hotkeys = new Function(...Object.keys(mocks), `${code}; return PermanentHotkeys;`)(...Object.values(mocks));
    return new Hotkeys({}, {});
}
test('a taken per-clip hotkey is logged once, and again after it was free or changed', (t) => {
    const log = t.mock.method(console, 'log', () => { });
    const taken = new Set(['<Control>a', '<Control>b']);
    const hotkeys = harness(taken);
    const a = [{ id: '1', accel: '<Control>a' }];
    hotkeys.sync(a);
    hotkeys.sync(a);
    assert.equal(log.mock.callCount(), 1);
    hotkeys.sync([{ id: '1', accel: '<Control>b' }]);
    assert.equal(log.mock.callCount(), 2, 'another chord');
    hotkeys.sync([]);
    hotkeys.sync(a);
    assert.equal(log.mock.callCount(), 3, 'set again');
    taken.delete('<Control>a');
    hotkeys.sync(a);
    taken.add('<Control>a');
    hotkeys.sync([]);
    hotkeys.sync(a);
    assert.equal(log.mock.callCount(), 4, 'taken anew');
});
