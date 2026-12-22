import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';

type Handler = (...args: unknown[]) => unknown;
class Widget {
  handlers = new Map<string, Handler[]>();
  connect(signal: string, handler: Handler): void {
    this.handlers.set(signal, [...(this.handlers.get(signal) ?? []), handler]);
  }
  emit(signal: string): unknown[] { return (this.handlers.get(signal) ?? []).map((handler) => handler(this)); }
}

// Run the actual preferences window against widgets and settings in memory.
function harness() {
  const stored: Record<string, any> = { 'profile-dir': '/old', denylist: ['keepassxc', 'secrets'] };
  const writes: Array<[string, unknown]> = [];
  const rows: EntryRow[] = [];
  class EntryRow extends Widget {
    text = '';
    focus: Widget[] = [];
    constructor() { super(); rows.push(this); }
    set_text(text: string): void { this.text = text; this.emit('changed'); }
    get_text(): string { return this.text; }
    add_controller(controller: Widget): void { this.focus.push(controller); }
    leave(): void { for (const controller of this.focus) controller.emit('leave'); }
  }
  class Group { add(): void {} }
  class Preferences {
    getSettings() {
      const set = (key: string, value: unknown) => { stored[key] = value; writes.push([key, value]); };
      return { get_string: (key: string) => stored[key], get_strv: (key: string) => stored[key], set_string: set, set_strv: set };
    }
  }
  const mocks = {
    Gtk: { EventControllerFocus: Widget }, Adw: { PreferencesPage: Group, PreferencesGroup: Group, EntryRow },
    ExtensionPreferences: Preferences,
  };
  const source = readFileSync(new URL('../../src/prefs.ts', import.meta.url), 'utf8');
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
    .replace(/^import .*;\n/gm, '').replace(/export default /g, '');
  const Prefs = new Function(...Object.keys(mocks), `${code}; return ClipmongerPreferences;`)(...Object.values(mocks));
  const window = Object.assign(new Widget(), { add: () => {} });
  new Prefs().fillPreferencesWindow(window);
  const [profile, denylist] = rows;
  return { profile, denylist, window, stored, writes };
}

const commits: Array<[string, (h: ReturnType<typeof harness>) => void]> = [
  ['Enter', (h) => { h.profile.emit('entry-activated'); h.denylist.emit('entry-activated'); }],
  ['focus leaving the row', (h) => { h.profile.leave(); h.denylist.leave(); }],
  ['closing the window', (h) => { assert.deepEqual(h.window.emit('close-request'), [false], 'the window still closes'); }],
];

test('typing in the preferences writes nothing', () => {
  const h = harness();
  h.profile.set_text('/ne');
  h.denylist.set_text('keepassx, secrets');
  assert.deepEqual(h.writes, []);
});

for (const [name, commit] of commits) {
  test(`preferences are written on ${name}, and only when changed`, () => {
    const h = harness();
    h.profile.set_text('/new');
    h.denylist.set_text(' keepassxc ,, editor ');
    assert.deepEqual(h.writes, [], 'nothing before the commit');
    commit(h);
    assert.deepEqual(h.writes, [['profile-dir', '/new'], ['denylist', ['keepassxc', 'editor']]]);
    commit(h);
    assert.equal(h.writes.length, 2);
  });
}

test('a preference changed elsewhere survives closing an untouched window', () => {
  const h = harness();
  h.stored['profile-dir'] = '/elsewhere';
  h.stored.denylist = ['elsewhere'];
  h.window.emit('close-request');
  h.profile.leave();
  h.denylist.leave();
  assert.deepEqual(h.writes, []);
});

// Preferences run in their own process, which has none of Shell's modules.
test('the preferences import only what their process can load', () => {
  const source = readFileSync(new URL('../../src/prefs.ts', import.meta.url), 'utf8');
  const imports = [...source.matchAll(/^import .* from '([^']+)';$/gm)].map((match) => match[1]);
  assert.deepEqual(imports, ['gi://Gtk?version=4.0', 'gi://Adw?version=1',
    'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js']);
});
