import { test } from 'node:test';
import assert from 'node:assert/strict';
import { atSpot, overWindow, placePopup, popupHeight } from '../src/placement.js';
const area = { x: 0, y: 27, width: 1920, height: 1053 };
test('cursor popup stops at the bottom of the work area', () => {
    assert.equal(popupHeight('cursor', [400, 300], area, 1053), 780);
    assert.equal(popupHeight('cursor', [400, 300], area, 200), 200);
    assert.equal(popupHeight('center', [400, 300], area, 1000), 1000);
    assert.equal(popupHeight('center', [400, 300], area, 1200), 1053);
});
test('cursor popup near the bottom keeps a usable height', () => {
    assert.equal(popupHeight('cursor', [400, 1000], area, 1053), 422);
});
test('cursor placement opens at the pointer', () => {
    assert.deepEqual(placePopup('cursor', [400, 300], area, [480, 360]), [400, 300]);
});
test('cursor placement clamps inside the work area', () => {
    assert.deepEqual(placePopup('cursor', [1900, 1070], area, [480, 360]), [1440, 720]);
    assert.deepEqual(placePopup('cursor', [5, 5], area, [480, 360]), [5, 27]);
});
test('second monitor work area keeps its offset', () => {
    const right = { x: 1920, y: 0, width: 2560, height: 1440 };
    assert.deepEqual(placePopup('cursor', [4470, 100], right, [480, 360]), [4000, 100]);
});
test('center placement and an oversized popup', () => {
    assert.deepEqual(placePopup('center', [10, 10], area, [480, 360]), [720, 373]);
    assert.deepEqual(placePopup('center', [10, 10], area, [2000, 1200]), [0, 27]);
    assert.deepEqual(placePopup('cursor', [800, 600], area, [2000, 1200]), [0, 27]);
});
test('program placement centres over the window inside its work area', () => {
    assert.deepEqual(overWindow({ x: 100, y: 100, width: 800, height: 600 }, area, [480, 360]), [260, 220]);
    assert.deepEqual(overWindow({ x: 1600, y: 900, width: 600, height: 400 }, area, [480, 360]), [1440, 720]);
    assert.deepEqual(overWindow({ x: -450, y: -300, width: 600, height: 400 }, area, [480, 360]), [0, 27]);
    const left = { x: -2560, y: 0, width: 2560, height: 1440 };
    assert.deepEqual(overWindow({ x: -2000, y: 200, width: 500, height: 400 }, left, [480, 360]), [-1990, 220]);
    assert.deepEqual(overWindow({ x: 100, y: 100, width: 800, height: 600 }, area, [2000, 1200]), [0, 27]);
});
test('a window outside the work area is no anchor', () => {
    assert.equal(overWindow({ x: 3000, y: 100, width: 600, height: 400 }, area, [480, 360]), null);
    assert.equal(overWindow({ x: 100, y: 2000, width: 600, height: 400 }, area, [480, 360]), null);
    assert.equal(overWindow({ x: 100, y: 100, width: 0, height: 0 }, area, [480, 360]), null);
});
test('program placement without a window is the centre', () => {
    assert.deepEqual(placePopup('program', [10, 10], area, [480, 360]), [720, 373]);
});
test('last placement clamps the spot into the nearest work area', () => {
    const left = { x: -2560, y: -360, width: 2560, height: 1440 };
    const areas = [area, left];
    assert.deepEqual(atSpot([-2000, 0], areas, [480, 360]), [-2000, 0]);
    assert.deepEqual(atSpot([1900, 1070], areas, [480, 360]), [1440, 720]);
    assert.deepEqual(atSpot([-9000, -9000], areas, [480, 360]), [-2560, -360]);
    assert.deepEqual(atSpot([100, 5000], areas, [480, 360]), [100, 720]);
    assert.equal(atSpot([100, 5000], [], [480, 360]), null);
    assert.deepEqual(placePopup('last', [10, 10], area, [480, 360]), [720, 373]);
});
