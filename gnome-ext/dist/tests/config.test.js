import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chordToAccel, accelToChord, isDenylisted, withinCap, mergeConfig, copySource, DEFAULT_MAX_BYTES, formatLimit, hasPrivacyConfig } from '../src/config.js';
test('chord -> accel conversion', () => {
    assert.equal(chordToAccel('ctrl+alt+v'), '<Control><Alt>v');
    assert.equal(chordToAccel('Control+Shift+k'), '<Control><Shift>k');
    assert.equal(chordToAccel('super+v'), '<Super>v');
    assert.equal(chordToAccel('meta+space'), '<Super>space');
    assert.equal(chordToAccel('ctrl+F5'), '<Control>F5');
    assert.equal(chordToAccel('v'), 'v');
});
test('invalid chords rejected', () => {
    for (const bad of ['', 'ctrl+', '+v', 'ctrl+banana+x', 'hyper+v', 'ctrl+ctrl+v', 'ctrl']) {
        assert.equal(chordToAccel(bad), null, bad);
    }
});
test('accel -> chord roundtrip', () => {
    assert.equal(accelToChord('<Control><Alt>v'), 'ctrl+alt+v');
    assert.equal(accelToChord(chordToAccel('shift+super+a')), 'shift+super+a');
});
test('denylist match: exact, .desktop suffix, case-insensitive', () => {
    assert.equal(isDenylisted('keepassxc', ['KeePassXC']), true);
    assert.equal(isDenylisted('org.gnome.Secrets.desktop', ['org.gnome.secrets']), true);
    assert.equal(isDenylisted('firefox', ['keepassxc']), false);
    assert.equal(isDenylisted(null, ['keepassxc']), false);
    // GNOME Xorg live gap: the denylist names the executable, the extension
    // sees the GTK app id; any identity of the window matches.
    assert.equal(isDenylisted(['org.gnome.TextEditor', 'gnome-text-editor'], ['gnome-text-editor']), true);
    assert.equal(isDenylisted(['org.gnome.TextEditor', 'gnome-text-editor'], ['org.gnome.TextEditor.desktop']), true);
    assert.equal(isDenylisted(['org.gnome.TextEditor', 'gnome-text-editor'], ['firefox']), false);
    assert.equal(isDenylisted([], ['firefox']), false);
});
test('size cap boundary: ==max ok, max+1 skip', () => {
    assert.equal(withinCap(100, 100), true);
    assert.equal(withinCap(101, 100), false);
    assert.equal(withinCap(0, 100), true);
});
test('config merge: defaults on empty, partial overrides keep other defaults', () => {
    const def = mergeConfig({});
    assert.equal(def.monitor.max_bytes, DEFAULT_MAX_BYTES);
    assert.equal(def.monitor.poll_ms, 500);
    assert.equal(def.popup.hotkey, 'ctrl+alt+h');
    const merged = mergeConfig({ config: { monitor: { max_bytes: 42 }, privacy: { denylist: ['a'] } } });
    assert.equal(merged.monitor.max_bytes, 42);
    assert.deepEqual(merged.privacy.denylist, ['a']);
    assert.equal(merged.popup.hotkey, 'ctrl+alt+h');
    assert.equal(mergeConfig(null).monitor.poll_ms, 500);
    assert.equal(def.popup.placement, 'cursor');
    assert.equal(mergeConfig({ config: { popup: { placement: 'center' } } }).popup.placement, 'center');
    assert.equal(mergeConfig({ config: { popup: { placement: 'caret' } } }).popup.placement, 'cursor');
    assert.equal(mergeConfig({ config: { popup: { placement: 'program' } } }).popup.placement, 'program');
    assert.equal(mergeConfig({ config: { popup: { placement: 'last' } } }).popup.placement, 'last');
    assert.equal(mergeConfig({ config: {} }).ui.notices, true);
    assert.equal(mergeConfig({ config: { ui: { native_notices: false } } }).ui.notices, false);
    assert.equal(mergeConfig({ monitor: { max_bytes: -5 } }).monitor.max_bytes, DEFAULT_MAX_BYTES);
});
test('a copy noticed after the focus moved to the popup keeps its source', () => {
    // Live gap (GNOME 46 Xorg): Ctrl+C in Text Editor, then the popup opens;
    // the poll noticing the change can come several polls later.
    const editor = { ids: ['org.gnome.TextEditor', 'gnome-text-editor'], appId: 'org.gnome.TextEditor' };
    const popup = { ids: ['clipmonger'], appId: null, popup: true };
    const source = copySource(popup, popup, editor);
    assert.equal(isDenylisted(source.ids, ['gnome-text-editor']), true, 'the denylist still sees the editor');
    assert.equal(source.appId, 'org.gnome.TextEditor', 'the source is the editor, not the popup');
    const terminal = { ids: ['org.gnome.Terminal'], appId: 'org.gnome.Terminal' };
    assert.equal(copySource(terminal, terminal, terminal).appId, 'org.gnome.Terminal');
    assert.deepEqual(copySource(terminal, editor, editor).ids, ['org.gnome.Terminal', 'org.gnome.TextEditor', 'gnome-text-editor'], 'a switch right after a copy: both windows count');
});
test('office matching uses the same identities as exclusions', () => {
    assert.equal(isDenylisted('powerpnt', ['powerpnt.exe']), false);
    assert.equal(isDenylisted(['other', 'POWERPNT.desktop'], ['powerpnt']), true);
    assert.deepEqual(mergeConfig({ monitor: { office_picture_split: ['soffice'] } }).monitor.office_picture_split, ['soffice']);
});
test('round2 format classes match the daemon including X11 aliases and trimming', () => {
    const limits = { text: 1, html: 2, rtf: 3, image: 4, files: 5 };
    for (const [mime, expected] of [
        ['text/plain', 1], ['UTF8_STRING', 1], ['STRING', 1], ['TEXT', 1],
        ['text/html', 2], ['text/rtf', 3], ['application/rtf', 3], ['image/png', 4], ['text/uri-list', 5],
        ['image/jpeg', 0], ['text/unknown', 0], ['Text/Plain', 0],
    ]) {
        for (const name of [mime, ` \t${mime} \t`, `${mime} ;charset=utf-8`, ` ${mime} ;charset=utf-8`])
            assert.equal(formatLimit(name, limits), expected, name);
    }
    for (const limit of [0, -1])
        assert.equal(formatLimit('STRING', { text: limit }), 0);
});
test('round2 item6 hasPrivacyConfig accepts the daemon nested reply and rejects invalid privacy', () => {
    const privacy = { denylist: ['private-editor'], strict: false };
    assert.equal(hasPrivacyConfig({ config: { privacy }, load_problems: [] }), true);
    assert.equal(hasPrivacyConfig({ privacy }), true);
    for (const reply of [null, [], {}, { config: {} }, { config: { privacy: null } },
        { config: { privacy: { denylist: [42] } } }, { config: { privacy: { denylist: [], strict: 'false' } } },
        { privacy, config: { privacy: { denylist: null } } }])
        assert.equal(hasPrivacyConfig(reply), false, JSON.stringify(reply));
});
test('capture stays closed on a reply with a malformed monitor section', () => {
    const privacy = { denylist: [], strict: false };
    for (const reply of [{ privacy, monitor: 'off' }, { privacy, monitor: null }, { config: { privacy, monitor: [] } }])
        assert.equal(hasPrivacyConfig(reply), false, JSON.stringify(reply));
    assert.equal(hasPrivacyConfig({ privacy, monitor: {} }), true);
});
test('capture stays closed on an exclusion list that cannot be read', () => {
    const privacy = { denylist: [], strict: false };
    for (const reply of [{ privacy, monitor: { ignores: 'keepassxc' } }, { privacy, monitor: { ignores: ['a', 1] } },
        { privacy, monitor: { ignores: null }, ignores: 7 }, { privacy, ignores: {} }])
        assert.equal(hasPrivacyConfig(reply), false, JSON.stringify(reply));
    assert.equal(hasPrivacyConfig({ privacy, monitor: { ignores: ['keepassxc'] } }), true);
});
test('max_bytes and poll_ms must be positive safe integers', () => {
    for (const bad of [0.5, 1.5, 2 ** 53, 0, -1, '500', Infinity]) {
        const { monitor } = mergeConfig({ monitor: { max_bytes: bad, poll_ms: bad } });
        assert.deepEqual([monitor.max_bytes, monitor.poll_ms], [DEFAULT_MAX_BYTES, 500], String(bad));
    }
});
test('every trailing .desktop is ignored, as the daemon ignores it', () => {
    assert.equal(isDenylisted('foo.desktop.desktop', ['foo']), true);
    assert.equal(isDenylisted('foo', ['Foo.desktop.desktop']), true);
});
