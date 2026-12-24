import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import * as placement from '../src/placement.js';

// Run the actual Shell glue with private windows and a timer list.
function harness() {
  const timers = new Map<number, () => unknown>();
  const connected = new Set<string>();
  let nextId = 1;
  let created: ((display: unknown, win: unknown) => void) | null = null;
  const emitter = (name: string) => {
    const handlers = new Map<number, { signal: string; fn: () => void }>();
    return {
      connect: (signal: string, fn: () => void) => { const id = nextId++; handlers.set(id, { signal, fn }); connected.add(`${name}:${id}`); return id; },
      disconnect: (id: number) => { assert.ok(handlers.delete(id), `${name}: unknown handler`); connected.delete(`${name}:${id}`); },
      emit: (signal: string) => { for (const h of [...handlers.values()]) if (h.signal === signal) h.fn(); },
    };
  };
  const window = (title: string) => {
    const actor = emitter(`${title}-actor`);
    const win = Object.assign(emitter(title), {
      get_title: () => title, get_compositor_private: () => actor, activate: () => {},
      get_frame_rect: () => ({ x: 0, y: 0, width: 100, height: 100 }),
      get_work_area_for_monitor: () => ({ x: 0, y: 0, width: 1000, height: 800 }),
      move_frame: () => {}, move_resize_frame: () => {},
    });
    created!(null, win);
    return win;
  };
  const mocks: Record<string, unknown> = {
    ...placement, POPUP_TITLE: 'Clipmonger', Meta: {}, isWaylandSession: () => true,
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false,
      timeout_add: (_: number, _ms: number, fn: () => unknown) => { const id = nextId++; timers.set(id, fn); return id; },
      source_remove: (id: number) => { assert.ok(timers.delete(id), 'unknown source'); } },
  };
  const source = readFileSync(new URL('../../src/placer.ts', import.meta.url), 'utf8');
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
    .replace(/^import .*;\n/gm, '').replace(/export /g, '');
  const Placer = new Function(...Object.keys(mocks), `${code}; return PopupPlacer;`)(...Object.values(mocks));
  const display = Object.assign(emitter('display'), { get_current_monitor: () => 0 });
  const connect = display.connect;
  display.connect = ((signal: string, fn: any) => { created = fn; return connect(signal, fn); }) as typeof connect;
  (globalThis as any).global = { display, get_pointer: () => [10, 10, 0], get_current_time: () => 0 };
  const placer = new Placer();
  placer.enable();
  return { placer, window, timers, connected };
}

test('disable leaves no window signal connected and no settle timer', () => {
  const { placer, window, timers, connected } = harness();
  window('Clipmonger');
  window(''); // still waiting for its title
  assert.equal(timers.size, 1);
  placer.disable();
  assert.deepEqual([...connected], []);
  assert.equal(timers.size, 0);
});

test('disable does not touch the actor of a window that is already gone', () => {
  const { placer, window, connected } = harness();
  const win = window('Clipmonger');
  win.emit('unmanaged');
  const left = [...connected];
  placer.disable();
  assert.deepEqual(left.filter(name => !name.startsWith('Clipmonger-actor:') && !name.startsWith('display:')), []);
  assert.deepEqual([...connected], left.filter(name => name.startsWith('Clipmonger-actor:')));
});
