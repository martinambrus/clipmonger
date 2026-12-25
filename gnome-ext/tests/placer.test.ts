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
function programHarness(mode = 'program', second: Box = { x: 1000, y: 0, width: 1000, height: 800 }) {
  const areas: Box[] = [{ x: 0, y: 0, width: 1000, height: 800 }, second];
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
  /** The popup opens; returns where it was put, and its size when it was resized. */
  const open = (size: [number, number] = [200, 100]) => {
    let at: number[] = [0, 0];
    const popup = Object.assign(emitter(), {
      get_title: () => 'Clipmonger', get_compositor_private: () => ({ ...emitter() }), activate: () => {},
      get_frame_rect: () => ({ x: 0, y: 0, width: size[0], height: size[1] }),
      get_monitor: () => 0,
      get_work_area_for_monitor: (i: number) => areas[i],
      move_frame: (_: boolean, x: number, y: number) => { at = [x, y]; },
      move_resize_frame: (_: boolean, ...to: number[]) => { at = to; },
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

test('a popup taller than the monitor of the window is cut to it', () => {
  const h = programHarness('program', { x: 1000, y: 30, width: 1000, height: 500 });
  h.placer.enable();
  h.focusOn(h.target(WINDOW));
  assert.deepEqual(h.open([200, 700]), [1300, 30, 200, 500]);
  h.focusOn(null);
  assert.deepEqual(h.open([200, 700]), [400, 50], 'without a window the pointer\'s monitor has room');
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

/** Settings with the stored popup spot; `keys` is what the compiled schema has. */
function fakeSettings(spot: number[], keys = ['popup-position']) {
  const writes: number[][] = [];
  const known = (key: string) => {
    if (!keys.includes(key)) throw new Error(`unknown key ${key}: GSettings aborts the Shell`);
  };
  return {
    writes,
    settings_schema: { has_key: (key: string) => keys.includes(key) },
    get_value: (key: string) => { known(key); return { deepUnpack: () => [...spot] }; },
    set_value: (key: string, value: { value: number[] }) => { known(key); spot = value.value; writes.push(value.value); },
  };
}

/** A `last` placer on two monitors, the pointer on the left one, and the popup in it. */
function lastHarness(spot: number[], keys?: string[], mode = 'last', title = 'clipmonger') {
  const areas: Box[] = [{ x: 0, y: 0, width: 1000, height: 800 }, { x: 1000, y: 0, width: 1000, height: 800 }];
  const handlers = new Map<number, { signal: string; fn: (...a: unknown[]) => void }>();
  const sources = new Set<number>();
  let nextId = 1;
  const emitter = () => ({
    connect: (signal: string, fn: (...a: unknown[]) => void) => { const id = nextId++; handlers.set(id, { signal, fn }); return id; },
    disconnect: (id: number) => { handlers.delete(id); },
  });
  const emit = (signal: string, ...args: unknown[]) => {
    for (const h of [...handlers.values()]) if (h.signal === signal) h.fn(...args);
  };
  let created: (display: unknown, win: unknown) => void = () => {};
  const display = Object.assign(emitter(), {
    get_current_monitor: () => 0, get_focus_window: () => null, get_n_monitors: () => areas.length,
  });
  const connect = display.connect;
  display.connect = (signal, fn) => { if (signal === 'window-created') created = fn; return connect(signal, fn); };
  const Meta = { WindowType: { NORMAL: 0, DESKTOP: 1, DOCK: 2 }, GrabOp: { MOVING: 1, RESIZING_E: 4097, KEYBOARD_MOVING: 257 } };
  const mocks: Record<string, unknown> = {
    ...placement, POPUP_TITLE: 'clipmonger', Meta, isWaylandSession: () => true,
    GLib: { PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false,
      timeout_add: () => { const id = nextId++; sources.add(id); return id; },
      source_remove: (id: number) => { sources.delete(id); },
      Variant: class { constructor(public type: string, public value: number[]) { assert.equal(type, 'ai'); } } },
  };
  const source = readFileSync(new URL('../../src/placer.ts', import.meta.url), 'utf8');
  const code = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText
    .replace(/^import .*;\n/gm, '').replace(/export /g, '');
  const Placer = new Function(...Object.keys(mocks), `${code}; return PopupPlacer;`)(...Object.values(mocks));
  (globalThis as any).global = { display, get_pointer: () => [10, 10, 0], get_current_time: () => 0 };
  const settings = fakeSettings(spot, keys);
  const placer = new Placer();
  placer.placement = mode;
  placer.settings = settings;
  placer.enable();

  const frame = { x: 0, y: 0, width: 200, height: 100 };
  const popup = Object.assign(emitter(), {
    get_title: () => title, get_compositor_private: () => ({ ...emitter() }), activate: () => {},
    get_frame_rect: () => ({ ...frame }),
    get_monitor: () => (frame.x >= 1000 ? 1 : 0),
    get_work_area_for_monitor: (i: number) => areas[i],
    move_frame: (_: boolean, x: number, y: number) => { Object.assign(frame, { x, y }); },
    move_resize_frame: (_: boolean, x: number, y: number, width: number, height: number) => { Object.assign(frame, { x, y, width, height }); },
  });
  const show = () => created(null, popup);
  const moveTo = (x: number, y: number) => { Object.assign(frame, { x, y }); emit('position-changed'); };
  const grab = (op: number, to: [number, number], win: unknown = popup) => {
    emit('grab-op-begin', display, win, op);
    moveTo(...to);
    emit('grab-op-end', display, win, op);
  };
  return { placer, popup, frame, settings, show, moveTo, grab, emit, display, handlers, sources };
}

const at = (h: ReturnType<typeof lastHarness>) => [h.frame.x, h.frame.y];

test('last popup opens at the saved spot, in the nearest work area', () => {
  for (const [spot, expected] of [
    [[1300, 100], [1300, 100]],
    [[1950, 750], [1800, 700]],
    [[5000, 100], [1800, 100]],
    [[-700, -500], [0, 0]],
    [[], [400, 350]],
  ]) {
    const h = lastHarness(spot);
    h.show();
    assert.deepEqual(at(h), expected, JSON.stringify(spot));
  }
});

test('a settings object without the key is the centre and is not written', () => {
  const h = lastHarness([1300, 100], []);
  h.show();
  assert.deepEqual(at(h), [400, 350]);
  h.grab(1, [20, 30]);
  assert.deepEqual(h.settings.writes, []);
});

test('the end of a move grab of the popup stores where it is, in every mode', () => {
  for (const mode of ['last', 'center']) {
    for (const op of [1, 1 | 1024]) {
      const h = lastHarness([], undefined, mode);
      h.show();
      h.grab(op, [20, 30]);
      assert.deepEqual(h.settings.writes, [[20, 30]], `${mode} ${op}`);
    }
  }
});

test('a grab that is not a move of the popup stores nothing', () => {
  const h = lastHarness([]);
  h.show();
  h.grab(1, at(h) as [number, number]);
  h.grab(4097, [20, 30]);
  h.grab(257, [40, 50]);
  const other = { x: 0, y: 0, width: 1, height: 1 };
  const editor = { get_title: () => 'editor', get_frame_rect: () => ({ ...other }) };
  h.emit('grab-op-begin', h.display, editor, 1);
  other.x = 60;
  h.emit('grab-op-end', h.display, editor, 1);
  assert.deepEqual(h.settings.writes, []);
});

test('a drag is not undone by the placement that is still settling', () => {
  const h = lastHarness([1300, 100]);
  h.show();
  h.grab(1, [20, 30]);
  h.emit('size-changed');
  assert.deepEqual(at(h), [20, 30]);
});

test('a last popup that grows is trimmed on its own monitor', () => {
  const h = lastHarness([1300, 600]);
  const areas = [{ x: 0, y: 0, width: 1000, height: 700 }, { x: 1000, y: 0, width: 1000, height: 800 }];
  h.popup.get_work_area_for_monitor = (i: number) => areas[i];
  h.show();
  h.grab(1, [1300, 600]);
  h.frame.height = 500;
  h.emit('size-changed');
  assert.equal(h.frame.height, 320);
});

test('disable stops following grabs', () => {
  const h = lastHarness([]);
  h.show();
  h.placer.disable();
  assert.equal(h.handlers.size, 0);
  assert.equal(h.sources.size, 0);
});
