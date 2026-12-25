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
  const display = Object.assign(emitter('display'), { get_current_monitor: () => 0, get_focus_window: () => null });
  const connect = display.connect;
  display.connect = ((signal: string, fn: any) => { if (signal === 'window-created') created = fn; return connect(signal, fn); }) as typeof connect;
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

type Box = { x: number; y: number; width: number; height: number };

/** A placer on two monitors, the pointer on the left one. */
function programHarness(mode = 'program') {
  const areas: Box[] = [{ x: 0, y: 0, width: 1000, height: 800 }, { x: 1000, y: 0, width: 1000, height: 800 }];
  const handlers = new Map<number, { signal: string; fn: (...a: unknown[]) => void }>();
  let nextId = 1;
  const emitter = () => ({
    connect: (signal: string, fn: (...a: unknown[]) => void) => { const id = nextId++; handlers.set(id, { signal, fn }); return id; },
    disconnect: (id: number) => { handlers.delete(id); },
  });
  let focus: unknown = null;
  let created: (display: unknown, win: unknown) => void = () => {};
  const display = Object.assign(emitter(), { get_current_monitor: () => 0, get_focus_window: () => focus });
  const connect = display.connect;
  display.connect = (signal, fn) => { if (signal === 'window-created') created = fn; return connect(signal, fn); };
  const Meta = { WindowType: { NORMAL: 0, DESKTOP: 1, DOCK: 2 } };
  const mocks: Record<string, unknown> = {
    ...placement, POPUP_TITLE: 'Clipmonger', Meta, isWaylandSession: () => true,
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false, timeout_add: () => nextId++, source_remove: () => {} },
  };
  const source = readFileSync(new URL('../../src/placer.ts', import.meta.url), 'utf8');
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
    .replace(/^import .*;\n/gm, '').replace(/export /g, '');
  const Placer = new Function(...Object.keys(mocks), `${code}; return PopupPlacer;`)(...Object.values(mocks));
  (globalThis as any).global = { display, get_pointer: () => [10, 10, 0], get_current_time: () => 0 };

  const target = (rect: Box, extra: Partial<{ title: string; minimized: boolean; type: number; monitor: number }> = {}) => {
    const state = { gone: false, minimized: extra.minimized ?? false };
    return Object.assign(state, {
      get_title: () => extra.title ?? 'editor', get_frame_rect: () => rect,
      get_monitor: () => extra.monitor ?? (rect.x >= 1000 ? 1 : 0),
      get_window_type: () => extra.type ?? Meta.WindowType.NORMAL,
      get_compositor_private: () => (state.gone ? null : {}),
    });
  };
  const focusOn = (win: unknown) => {
    focus = win;
    for (const h of [...handlers.values()]) if (h.signal === 'notify::focus-window') h.fn(display, null);
  };
  /** The popup opens; returns where it was put. */
  const open = () => {
    let at: [number, number] = [0, 0];
    const popup = Object.assign(emitter(), {
      get_title: () => 'Clipmonger', get_compositor_private: () => ({ ...emitter() }), activate: () => {},
      get_frame_rect: () => ({ x: 0, y: 0, width: 200, height: 100 }),
      get_monitor: () => 0,
      get_work_area_for_monitor: (i: number) => areas[i],
      move_frame: (_: boolean, x: number, y: number) => { at = [x, y]; },
      move_resize_frame: (_: boolean, x: number, y: number) => { at = [x, y]; },
    });
    created(null, popup);
    return at;
  };
  const placer = new Placer();
  placer.placement = mode;
  return { placer, target, focusOn, open, handlers };
}

const CENTRE = [400, 350];
const WINDOW = { x: 1100, y: 100, width: 600, height: 400 };

test('program popup opens over the focused window on its monitor', () => {
  const h = programHarness();
  h.placer.enable();
  h.focusOn(h.target(WINDOW));
  assert.deepEqual(h.open(), [1300, 250]);
});

test('the window focused before the extension started counts', () => {
  const h = programHarness();
  h.focusOn(h.target(WINDOW));
  h.placer.enable();
  assert.deepEqual(h.open(), [1300, 250]);
});

test('our popup taking the focus does not become the window', () => {
  const h = programHarness();
  h.placer.enable();
  h.focusOn(h.target(WINDOW));
  h.focusOn(h.target({ x: 0, y: 0, width: 200, height: 100 }, { title: 'Clipmonger' }));
  assert.deepEqual(h.open(), [1300, 250]);
});

test('no window is the centre', () => {
  const h = programHarness();
  h.placer.enable();
  assert.deepEqual(h.open(), CENTRE);
  h.focusOn(h.target(WINDOW));
  h.focusOn(null);
  assert.deepEqual(h.open(), CENTRE);
});

test('a minimised, gone, desktop, dock or monitorless window is the centre', () => {
  const h = programHarness();
  h.placer.enable();
  for (const extra of [{ minimized: true }, { type: 1 }, { type: 2 }, { monitor: -1 }]) {
    h.focusOn(h.target(WINDOW, extra));
    assert.deepEqual(h.open(), CENTRE, JSON.stringify(extra));
  }
  const gone = h.target(WINDOW);
  h.focusOn(gone);
  gone.gone = true;
  assert.deepEqual(h.open(), CENTRE);
});

test('other modes ignore the window', () => {
  const h = programHarness('center');
  h.placer.enable();
  h.focusOn(h.target(WINDOW));
  assert.deepEqual(h.open(), CENTRE);
});

test('disable stops following the focus', () => {
  const h = programHarness();
  h.placer.enable();
  h.placer.disable();
  assert.equal(h.handlers.size, 0);
});
