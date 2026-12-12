import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { withMethodCapability, parseAssist, isTextMime, assistStep, resolvePasteMethod, pasteKeys, pasteWantsFiles, copiedFiles, joinChunks, injectSettleMs, SMALL_TEXT_BYTES, FOCUS_WAIT_MS, PRESS_TARGET_MAX_AGE_MS, MAX_ASSIST_CHUNKS } from '../src/pasteplan.js';
test('parseAssist validates the daemon request', () => {
    assert.deepEqual(parseAssist({ id: 3, mime: 'text/plain', data_b64: 'aGk=', inject: true }), { id: 3, mime: 'text/plain', data_b64: 'aGk=', inject: true });
    assert.equal(parseAssist({ id: 3, mime: 'text/plain', data_b64: 'aGk=' })?.inject, false);
    assert.equal(parseAssist({ id: '3', mime: 'text/plain', data_b64: '' }), null);
    assert.equal(parseAssist({ id: 3, mime: '', data_b64: '' }), null);
    assert.equal(parseAssist(null), null);
});
test('text mimes are written as text', () => {
    assert.equal(isTextMime('text/plain;charset=utf-8'), true);
    assert.equal(isTextMime('UTF8_STRING'), true);
    assert.equal(isTextMime('image/png'), false);
});
test('assistStep injects only into the press target, else toasts or waits', () => {
    const base = { inject: true, pressTarget: 7, pressAgeMs: 1000, focused: 7, popupFocused: false, waitedMs: 0 };
    assert.equal(assistStep(base), 'inject');
    assert.equal(assistStep({ ...base, focused: 8 }), 'toast', 'another window: never paste there');
    assert.equal(assistStep({ ...base, popupFocused: true }), 'wait', 'popup still closing');
    assert.equal(assistStep({ ...base, focused: null }), 'wait');
    assert.equal(assistStep({ ...base, popupFocused: true, waitedMs: FOCUS_WAIT_MS }), 'toast');
    assert.equal(assistStep({ ...base, pressTarget: null }), 'toast', 'no window before the popup: no target');
    assert.equal(assistStep({ ...base, pressAgeMs: PRESS_TARGET_MAX_AGE_MS + 1 }), 'toast');
    assert.equal(assistStep({ ...base, inject: false }), 'toast');
});
test('daemon-provided terminal rules select the chord and none sends no keyvals', () => {
    const rules = [{ app: 'org.gnome.Terminal', chord: 'ctrl+shift+v' }, { app: '*', chord: 'ctrl+v' }];
    assert.equal(resolvePasteMethod(rules, ['org.gnome.Terminal.desktop']), 'ctrl+shift+v');
    assert.deepEqual(pasteKeys('shift+insert'), [0xffe1, 0xff63]);
    assert.deepEqual(pasteKeys('ctrl+shift+v'), [0xffe3, 0xffe1, 0x76]);
    assert.deepEqual(pasteKeys('none'), []);
});
test('a clip too large for one frame is announced with its size and chunk count', () => {
    assert.deepEqual(parseAssist({ id: 4, mime: 'image/png', size: 700000, chunks: 3, inject: true }), { id: 4, mime: 'image/png', size: 700000, chunks: 3, inject: true });
    assert.equal(parseAssist({ id: 4, mime: 'image/png', size: 0, chunks: 1 }), null);
    assert.equal(parseAssist({ id: 4, mime: 'image/png', size: 10, chunks: 0 }), null);
    assert.equal(parseAssist({ id: 4, mime: 'image/png', size: 10, chunks: MAX_ASSIST_CHUNKS + 1 }), null);
    assert.equal(parseAssist({ id: 4, mime: 'image/png' }), null, 'neither inline data nor chunks');
});
test('pulled chunks join only when they add up to the announced size', () => {
    const parts = [new Uint8Array([1, 2]), new Uint8Array([3])];
    assert.deepEqual(joinChunks(parts, 3), new Uint8Array([1, 2, 3]));
    assert.equal(joinChunks(parts, 4), null);
    assert.equal(joinChunks([], 1), null);
});
test('short text pastes quickly; images and large clips wait for the app', () => {
    assert.equal(injectSettleMs('text/plain;charset=utf-8', 12), 60);
    assert.equal(injectSettleMs('text/plain', SMALL_TEXT_BYTES - 1), 60);
    assert.equal(injectSettleMs('text/plain', SMALL_TEXT_BYTES), 200);
    assert.equal(injectSettleMs('image/png', 10), 200);
    assert.equal(injectSettleMs('text/html', 10), 200);
});
test('a file list rides along with the text payload', () => {
    assert.equal(parseAssist({ id: 4, mime: 'text/plain', data_b64: 'L2E=', inject: true, files_b64: 'ZmlsZTovLy9h' })?.files_b64, 'ZmlsZTovLy9h');
    assert.equal(parseAssist({ id: 4, mime: 'text/plain', data_b64: 'L2E=', files_b64: '' })?.files_b64, undefined);
    assert.equal(parseAssist({ id: 4, mime: 'text/plain', data_b64: 'L2E=', files_b64: 7 })?.files_b64, undefined);
});
test('file managers get the files, other windows the text', () => {
    assert.equal(pasteWantsFiles(['org.gnome.Nautilus', 'nautilus']), true);
    assert.equal(pasteWantsFiles(['nemo.desktop']), true);
    assert.equal(pasteWantsFiles(['Thunar']), true);
    assert.equal(pasteWantsFiles(['org.gnome.TextEditor', 'gnome-text-editor']), false);
    assert.equal(pasteWantsFiles([]), false);
});
test('a uri-list becomes GNOME\'s copied-files list', () => {
    assert.equal(copiedFiles('file:///a/b.png\r\nfile:///a/c%20d.pdf\r\n'), 'copy\nfile:///a/b.png\nfile:///a/c%20d.pdf');
    assert.equal(copiedFiles('# comment\nfile:///x\n'), 'copy\nfile:///x');
    assert.equal(copiedFiles('\r\n'), null);
});
test('clipboard-only assist cannot inject, wait for focus or request a toast', () => {
    const request = parseAssist({ id: 8, mime: 'text/plain', data_b64: 'aGk=', inject: true, clipboard_only: true });
    assert.equal(request?.inject, false);
    const copy = { inject: true, clipboardOnly: true, pressTarget: 7, pressAgeMs: 0, focused: 7, popupFocused: true, waitedMs: 0 };
    assert.equal(assistStep(copy), 'done');
});
test('daemon method rules choose any identity, preserve order and support none', () => {
    const rules = [{ app: 'kitty', chord: 'shift+insert' }, { app: '*', chord: 'none' }];
    assert.equal(resolvePasteMethod(rules, ['binary', 'KITTY.desktop']), 'shift+insert');
    assert.equal(resolvePasteMethod(rules, ['browser']), 'none');
    assert.equal(resolvePasteMethod([], ['browser']), 'ctrl+v');
});
test('method table parses safely and empty program rows never match missing identities', () => {
    const methods = [{ app: '', chord: 'none' }, { app: '*', chord: 'shift+insert' }];
    assert.equal(resolvePasteMethod(methods, ['']), 'shift+insert');
    assert.deepEqual(parseAssist({ id: 1, mime: 'text/plain', data_b64: '', methods })?.methods, methods);
    assert.equal(parseAssist({ id: 1, mime: 'text/plain', data_b64: '', methods: [{ app: 'x', chord: 7 }] }), null);
    assert.equal(resolvePasteMethod([{ app: '*', chord: 'invalid' }], ['x']), 'ctrl+v');
});
test('an older daemon without methods retains terminal defaults', () => {
    assert.equal(resolvePasteMethod(undefined, ['Kitty.desktop']), 'ctrl+shift+v');
    assert.equal(resolvePasteMethod(undefined, ['firefox']), 'ctrl+v');
    assert.equal(resolvePasteMethod([], ['kitty']), 'ctrl+v');
});
test('method-aware paste replies confirm their capability including none', () => {
    assert.deepEqual(withMethodCapability({ id: 4, ok: true, injected: false, clipboard_only: true }), { id: 4, ok: true, injected: false, clipboard_only: true, paste_methods: 1 });
});
test('PRIMARY restore policy survives paste request validation', () => {
    for (const restore of [true, false]) {
        assert.equal(parseAssist({ id: 1, mime: 'text/plain', data_b64: 'aGk=', restore_primary: restore })?.restore_primary, restore);
    }
});
test('unsupported explicit typing retains the terminal clipboard shortcut', () => {
    const rules = [{ app: '*', chord: 'type' }];
    assert.equal(resolvePasteMethod(rules, ['kitty']), 'ctrl+shift+v');
    assert.equal(resolvePasteMethod(rules, ['editor']), 'ctrl+v');
});
test('legacy terminal list equals the platform terminal policy', () => {
    const ts = readFileSync(new URL('../../src/pasteplan.ts', import.meta.url), 'utf8');
    const rust = readFileSync(new URL('../../../crates/platform/src/paste_policy.rs', import.meta.url), 'utf8');
    const names = (block) => [...block.matchAll(/"([^"\n]+)"/g)].map((match) => match[1]).sort();
    assert.deepEqual(names(ts.split('const LEGACY_TERMINALS = new Set([')[1].split(']);')[0]), names(rust.split('const SHIFT_PASTE_APPS:')[1].split('= &[')[1].split('];')[0]));
});
