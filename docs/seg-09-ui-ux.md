# UI/UX — popup, config (maximalist), bar, tray, keys (crate `app-ui`)

Stack: egui 0.37, egui-winit and an owned winit runner with CPU rasterization
and softbuffer presentation (ADR-005). Popup and Settings share the app model
and have separate egui contexts. IPC work stays off the event loop.
The eframe/glow and separate Win32 fallback paths are retired.

## 1. Native windows and lifecycle

The runner creates a frameless popup and a decorated, resizable Settings
window. Windows and X11 use physical monitor/cursor geometry for Cursor and
Center placement. Wayland delegates placement to the compositor and remembers
Settings size only. On GNOME the extension places the popup (window title
`clipmonger`) at the pointer or the work-area centre per `popup.placement`,
re-applying it while Mutter places and the UI sizes the window during its first
1.5 s (`gnome-ext/src/placer.ts`). Settings normal geometry persists on close and exit;
font zoom does not change its native size.

The popup sizes itself at every show: the height its unfiltered clip list
needs, at most 90% of the destination monitor's usable height; the width of
`popup.preview_width` characters, at most 30% of its usable width; at least
320x160 points. Usable area is the work area on Windows and the monitor
elsewhere. While open it only grows (placed again inside the usable area); a
DPI or zoom change places and sizes it again.

The Windows popup is a transient tool window: it accepts search keyboard focus
without a taskbar or Alt-Tab entry. Its native policy survives repeated show/hide
and style changes. Settings remains an ordinary taskbar/Alt-Tab window. A
popup opened from the tray takes the foreground so search receives keys and
focus loss dismisses it.

Known limitation: Alt-Tab from the focused popup dismisses it and lands on the
most recent ordinary window (B), not the one before it (A). Windows reserves
Alt-Tab for the shell, so the popup cannot intercept or redirect the switch.

Known limitation: a popup opened by `clipmonger-cli show-popup` while an elevated
window is in front appears without focus. Windows lets a non-elevated process
take the foreground only with the input that triggered it; the hotkey has it, a
CLI call does not. The popup stays open until clicked or dismissed.

Logic runs while hidden or minimized; painting is limited to drawable windows.
Hidden texture updates survive until the next draw. Minimized startup stays
hidden. Windows and X11 retain the popup; Wayland recreates it for a show and
applies an available activation token. X11 carries the input timestamp.

Popup layouts (0.6.0, `popup.layout`): `sets` (default, after ArsClip) lists
pinned clips first, then the history in clip sets of `popup.clips_per_set`
(15, 5–45) with exactly one set open, then each permanent group as a
collapsible section, at most one open. Up/Down walk rows and headers,
Enter opens a header, PageUp/PageDown open the previous/next set, Alt+N opens
group N. The history comes from a pinned-first compact scan
(`pinned_first`, first step reports `unpinned_total` for the headers) and
loads until the open set is full. A search shows its matches in sets.
`tabs` keeps the earlier tabs and pages. The clip context menu adds
**Make permanent…** (`permanent.from_clip`: the clip's plain text into a
group, created if missing).

A hotkey push replaces target and gesture, except while the open popup holds
the keyboard focus on the history list: then each push moves the selection
down one row, and with a chord that has modifiers, releasing them all pastes
the selected clip (Alt-Tab style; a quick tap whose held modifiers the popup
never saw only moves). Pushes closer than 90 ms apart are a held key's
auto-repeat and are ignored. A request opens a hidden popup with
the pushed target (CLI only) and no gesture; an already-open request raises it
with the current open context.
Hiding clears context. Paste captures context before hiding; failure can reopen
with an error and empty context. See ADR-004 and ADR-005.

Native focus, placement, DPI, remote-display and compositor behavior remain
subject to T-905 through T-908; compilation is not manual acceptance.

## 2. Popup (F-201–208)

Layout top→bottom: search field (F-204, focused by default, live filter)
→ permanent-group tabs (F-301) → clip list (no separate "Current Clipboard"
item since 2026-11-04; the newest row is the current clip)
(newest first; F-205 previews: image thumbnails via `image`, file rows
with icons (VERIFY icon source per OS), pinned shortcuts, headers) →
status line (count, caps warnings, e.g. "monitoring paused").
v2: plugins holding `ui.contribute` (ADR-001) may add items in a dedicated
popup section (exact placement frozen at the v2 design-reopen gate).
Behavior: a row reacts across its full width (hover highlight, one click
pastes it); a shortened preview shows its full text in a tooltip; image rows
show only the thumbnail, and hovering one shows the image enlarged (up to
256 px) in a tooltip; right-click item menu
(edit/duplicate/pin/delete); Enter pastes selected; Esc dismisses;
Delete key = soft-delete (v1 storage; recovery UI v2 — finding 37);
dismiss-on-focus-loss (configurable); placement per F-207
(cursor/caret/center/program-center; v1 = cursor + center).
Empty/error/offline states MUST all be designed (store unreachable =
offline banner, never a hang). Preview renders images/HTML/RTF +
truncation + item stats (review H-09).

## 3. Triggers (F-202)

v1: global hotkey + tray click. v2: hold-right-click, screen edge/corner,
floating trigger button. Per-OS feasibility gates (VERIFY): Windows low-
level mouse hook; X11 pointer grab/keyboard grab; Wayland = compositor
binding or GNOME-extension event ONLY (no global grabs exist). UI
forewarns the system approval dialog where binding is OS-mediated
(review C-04/H-07).

> Amended by ADR-004 (D-026, 2026-10-30): the daemon owns the popup hotkey
> on every OS and pushes `ui.show_popup`; the UI subscribes once per
> profile (`<profile>/ui.lock`). A press opens the popup for the window it
> was pressed in (on Windows a press while the popup is in front hides
> it); a `popup.open` request (CLI, second launch) while it is open only
> raises it and keeps the target; the tray opens it without a target.

## 4. Config window (F-601/602, D-014 MAXIMALIST)

Tabs: History | Permanent Clips/Macros | Databases | About/Help (+ Plugins
in v2 per ADR-001, + Sync in v3; a tab present-but-disabled until its
feature lands is FORBIDDEN — no dead UI).
v1 Databases tab shows local diagnostics (path/size/schema/health,
compact, backup/restore, open-folder — finding 38); attach/shared
controls arrive in v3. The v2 Plugins tab lists installed plugins with
install-from-folder/import, enable/disable/remove, and per-plugin
permission display (F-802). D-014 means implemented-features-only (finding 39).
RULE: every seg-03 §6 config key and every F-item behavior has a control
here (implemented features only — finding 39); the ONLY file-only
surface is env overrides. Inventory (v1 excerpt;
full matrix in code, one row per key):
History: depth, dedupe window, retention (count/bytes/age), formats,
max bytes, min length, ignore/denylist editor, monitoring toggle+hotkey.
Popup: trigger chords, placement, preview width, dismiss rules, key map
editor (§8), pins/headers toggles. Permanents: group manager, clip
editor (v1 basic; macro UI in v2), per-clip hotkeys. Tray: icon set,
menu toggles. Startup: autostart toggle (+ elevation note on Windows).
Privacy: strict mode, denylist, audit viewer. General (v2 addition):
locale selector (`ui.locale`, ADR-002; hidden while English-only v1).
Advanced: poll intervals,
timeouts, IPC/bit toggles, profile folder + config file openers,
backup-to-ZIP / restore, "reset to defaults" (with confirm).
Import/export covers implemented keys only (D-014).
Chrome: dirty-tracking Apply/Revert, inline validation errors, a
filter-as-you-type box over ALL settings (mandatory for sprawl),
caps matrix (About), log viewer (About). Diagnostics → Who-pasted
shows remote-control input evidence (review H-04; v3 with remote ctrl).

## 5. Permanent editor (F-309, v2)

List (drag-reorder where egui allows, else up/down) + editor: name,
group, hotkey capture, kind switch (Paste/Macro/System), body area with
`[VAR]` insert menu + keystroke palette, JS pane with API reference +
bundled examples, test-run button (dry-run expansion shown, no side
effects), `[RUN]` policy indicator.

## 6. Clipboard bar (F-603, v2)

Optional strip: last N clips as chips, click-to-paste, pause + open-popup
buttons, opacity slider. Dock edges per config; multi-monitor aware.

## 7. Tray menu (all OSs, same items — SOLE tray definition, review M-06)

Show popup / ─ / Pause monitoring (check) / Pause 1h / Ignore next copy
(0.6.0: the daemon drops the next copy that would be stored, then
captures as usual; `monitor.set {skip_next}`) / ─ / Permanent
group → (submenu, v2) / Open config / ─ / About / Quit.
Icon states: normal / paused / attention (elevation needed, sync error,
backend degraded). Tooltip = one-line caps summary.

## 8. Keyboard map (F-203)

Defaults (customizable, conflicts warned): Up/Down/Home/End/PgUp/PgDn
navigate; type = search; Enter paste; Esc dismiss; Ctrl+Enter paste into
(v2 modes); Delete remove; Ctrl+E edit; Ctrl+P pin; Alt+1..9 group tabs;
F5 refresh. Capture widget for rebinds; OS-reserved chords rejected with
reason (per-OS reserved lists = VERIFY at implementation).

## 9. Theming + fonts

egui Visuals provides dark/light themes and font scaling. Platform follow-OS
detection is an application responsibility and requires native verification.
Error text uses a light red on dark and a dark red on light visuals (at
least 4.5:1 against the panel; egui's pure red is below that on both).
Bundled and system font notices must accompany releases. Accent color and
high-contrast expansion retain their planned scope.

## 10. Accessibility

Hard requirement: 100% keyboard operable (every mouse action has a key).
Screen-reader integration for the owned runner remains unverified. Do not
infer it from egui or the retired eframe path; record actual native results
before claiming support. Focus-visible styling everywhere.

## 11. i18n design (English-only v1; translations from v2 — ADR-002/D-023)

- String ids (FROZEN v1): ALL user strings via a `strings` module under
  STABLE ids; zero inline literals in views (enforced by T-910). Ids never
  change meaning (rename = new id + ADR note). ICU-style placeholders;
  no sentence concatenation.
- Catalogs (v2): one versioned file per locale (BCP-47), pinned to a
  string-id-set version; format decided at v2 implementation (VERIFY
  against M-11 criteria; requirements: CLDR plurals, RTL-safe layout,
  per-key fallback). English ships in-tree.
- Fallback chain: `ui.locale` → `ui.fallback_locale` → `en`. Missing key
  renders English + bumps a coverage counter (never blank, never crash).
  OS locale seeds `ui.locale` at first run; date/number formatting follows
  the OS locale (mechanism VERIFY at v2).
- Community flow: catalog PRs carry translator, id-set version, coverage %;
  CI checks id-set match + placeholder consistency. No catalog ever blocks
  a release. Expected first: Slovak (`sk`), user-supplied, best-effort.
- Plugin strings (ADR-001): namespaced `<plugin-id>.<key>`, shipped by the
  plugin, same fallback chain.

## 12. UI↔daemon contract

Everything over IPC (seg-02 §9): no direct store/backend access from
views. Destructive ops (delete/purge) require server-confirmed roundtrip
(no optimistic UI). Views handle loading/empty/error/offline; event
subscription drives refresh (no blind polling except 30 s caps check).

## 13. Segment tests (T-9xx)

- T-901 `[unit]` search-filter + settings-filter vectors.
- T-902 `[unit]` keymap parse/conflict/reserved-chord matrix.
- T-903 `[unit]` placement math (multi-monitor rects, cursor/caret/center).
- T-904 `[integration]` UI-behind-fakes: scripted IPC server → view
  states incl. offline/destructive-confirm flows (headless; VERIFY egui
  headless harness — else pure-logic split + rendering to manual-qa).
- T-905 `[manual-qa]` per-OS window matrix: frameless/ontop/focus/
  dismiss/placement on Win11, X11, Wayland×2 compositors, GNOME+ext.
  QA-LEAD signoff.
- T-906 `[manual-qa]` maximalist inventory walk: EVERY control touched
  per release (checklist generated from the §4 matrix). QA-LEAD signoff.
- T-907 `[manual-qa]` keyboard-only full pass (no mouse attached).
- T-908 `[integration]` popup focus interplay (target preserved across
  open/select/dismiss; focus-switch mid-popup → stale-target error, never
  a mis-paste; pairs with seg-02 T-208).
- T-909 `[unit]` settings-coverage: every config key in seg-03 §6
  renders as a control in §4 (review H-05).
- T-910 `[unit]` strings-module conformance: views contain zero inline
  literals; every string id has English text (v1 rule, ADR-002).
- T-911 `[unit]` (v2) locale fallback + plural vectors + catalog
  conformance (id-set match, placeholder consistency; Slovak catalog
  included when shipped).

## 14. Verification tasks

1. `WindowLevel`/TOP enum path + per-OS on-top reliability.
2. OS-theme-follow path (or manual-only v1, documented).
3. egui headless test harness (or logic/render split).
4. File-row icon sources per OS.
5. OS-reserved chord lists (Win/X11/Wayland/GNOME/macOS).
6. F-208 No-Focus feasibility per OS (v2 input).
7. Hold-right-click/edge feasibility per OS (v2 input).
