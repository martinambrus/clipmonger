const clamp = (value, low, high) => Math.min(Math.max(value, low), high);
/** Height share of the work area a popup opened near the bottom edge keeps
 * (mirrors CURSOR_MIN_HEIGHT_SHARE in crates/app-ui/src/placement.rs). */
const CURSOR_MIN_HEIGHT_SHARE = 0.4;
/** Height of a popup asking for `height`: never more than `area`, and at the
 * pointer it stops at the bottom of it unless that leaves too little room to
 * be useful. */
export function popupHeight(mode, pointer, area, height) {
    if (mode !== 'cursor')
        return Math.min(height, area.height);
    const room = area.y + area.height - pointer[1];
    return Math.min(height, Math.max(room, Math.ceil(area.height * CURSOR_MIN_HEIGHT_SHARE)));
}
/** Top-left of a `size` popup centered over `window`, kept inside `area`; null
 * when the window is not on it (mirrors `over_window` and `anchor_monitor`). */
export function overWindow(window, area, size) {
    const shared = (a, aLength, b, bLength) => Math.min(a + aLength, b + bLength) - Math.max(a, b);
    if (shared(window.x, window.width, area.x, area.width) <= 0
        || shared(window.y, window.height, area.y, area.height) <= 0)
        return null;
    const along = (from, length, popup, low, room) => clamp(from + Math.floor((length - popup) / 2), low, low + Math.max(room - popup, 0));
    return [
        along(window.x, window.width, size[0], area.x, area.width),
        along(window.y, window.height, size[1], area.y, area.height),
    ];
}
/** The area containing `spot`, else the nearest one. */
export function nearestArea(spot, areas) {
    const away = (area) => Math.hypot(spot[0] - clamp(spot[0], area.x, area.x + area.width), spot[1] - clamp(spot[1], area.y, area.y + area.height));
    return [...areas].sort((a, b) => away(a) - away(b))[0] ?? null;
}
/** Top-left for a `size` popup at `spot`, kept inside the area nearest to it;
 * null without any area (mirrors the `Spot` anchor in placement.rs). */
export function atSpot(spot, areas, size) {
    const nearest = nearestArea(spot, areas);
    return nearest ? placePopup('cursor', spot, nearest, size) : null;
}
/** Top-left for a `size` popup: at the pointer (clamped inside `area`) or
 * centered in `area`, which is also `program` without a window and `last`
 * without a spot. */
export function placePopup(mode, pointer, area, size) {
    const [w, h] = size;
    if (mode !== 'cursor') {
        return [
            w >= area.width ? area.x : area.x + Math.floor((area.width - w) / 2),
            h >= area.height ? area.y : area.y + Math.floor((area.height - h) / 2),
        ];
    }
    const maxX = area.x + Math.max(area.width - w, 0);
    const maxY = area.y + Math.max(area.height - h, 0);
    return [clamp(pointer[0], area.x, maxX), clamp(pointer[1], area.y, maxY)];
}
