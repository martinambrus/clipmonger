# Ideas from other clipboard managers (input for the v2 design-reopen gate)

Researched 2026-12-12 after v1 (0.5.0). Six managers were compared with
Clipmonger feature by feature: ArsClip 5.47a, Ditto, CopyQ 18.0, Klipper
(Plasma, current master), GPaste 51.3 and Maccy. Their source code was read
for behaviour only; no code was copied or ported (D-008 for ArsClip; CopyQ,
Ditto and Klipper are GPL, GPaste BSD, Maccy MIT). Evidence is the file and
line or the issue/bug number in each project, as the research notes cite it.

"Seen in" counts how many of the six do it: the more, the better tested the
idea is. "Plan" says whether our v2/v3 plan already has it.

## Where Clipmonger is already ahead

- OS privacy markers are always honoured (Ditto makes it a setting; ArsClip
  has none).
- Every capture is written to SQLite at once, with integrity check, compact,
  backup and restore. Klipper has no integrity check or backup; ArsClip lost
  history at exit or reboot more than once (changelog 2.1.2, 5.46, 5.47).
- Office copies paste back as text (fixed 2026-12-12, R-54). Klipper still has
  this bug open (KDE bug 524503); Ditto needs a hand-filled per-app list.
  We also never ask the app for the office bitmap when text is present,
  which avoids the freeze Calc shows on large ranges (KDE bug 527045).
- Paste into elevated windows on Windows, and auto-paste on every major
  Wayland desktop. Terminal-aware paste (Ctrl+Shift+V) on Linux.

## A. Small wins, not in the plan

| # | Idea | Seen in | Why | Effort |
|---|---|---|---|---|
| A1 | **Pressing the popup hotkey again moves down the list**; releasing the modifier pastes (Alt-Tab style) | ArsClip, Ditto, Maccy; Klipper has next/previous hotkeys | Fastest keyboard flow; four of six have it | S |
| A2 | **Ignore next copy** (tray item, CLI, hotkey) | Maccy; most-asked in Ditto (#634) | Copy one secret without pausing and resuming | S |
| A3 | **Regex list of content never to capture** (tokens, card numbers, OTPs), optionally per app | Maccy, Ditto (regex + process, 15 slots), CopyQ (rules) | Privacy beyond the OS markers | S |
| A4 | **Hide the popup from screenshots and screen sharing** (Windows display affinity, macOS window sharing type), never inside RDP sessions. A setting, **off by default** (user decision 2026-12-12): the popup must work and be visible over RDP, and recording product videos needs it on screen | CopyQ (on by default on Windows) | Clip contents do not leak in video calls, for users who opt in | S |
| A5 | **Clear history** action that also empties the live clipboard (and any password on it); deleting the top entry puts the next one back | Klipper (bug 516403) | We have no clear-history action in the UI | S |
| A6 | **Paste current clipboard as plain text** hotkey, no popup | ArsClip, Ditto (plain-text variants of every paste) | Very common need; early slice of v2 paste modes | S |
| A7 | **Image dedupe on decoded pixels**, not PNG bytes | Klipper, GPaste (#262: screenshot and RDP tools flooding history) | Same picture from two apps or encoders counts once; our hash uses the stored PNG bytes (D-F4) | S |
| A8 | **Say why a copy was not stored** (app ignored, too large, paused, Scroll Lock, privacy marker), and show "sensitive data on clipboard, not stored" with a Clear button | ArsClip (cue), Klipper (banner) | Fewer "my copy is missing" reports | S |
| A9 | **Drop whitespace-only copies**; show leading/trailing spaces, tabs and newlines as visible marks | ArsClip; Maccy | Cleaner history; visible whitespace | S |
| A10 | **QR code of a clip** | Klipper, Ditto | Move a link or text to a phone without sync | S |
| A11 | **Colour swatch** for hex/RGB clips | Maccy, Ditto, GPaste | Designers | S |
| A12 | **Richer CLI**: add/write a clip from stdin, copy without paste, read config | CopyQ | Scripting and compositor keybinds on Wayland | S |
| A13 | **Per-format size limits** (for example drop HTML, cap images); separate cap for images so they cannot push text out | CopyQ, ArsClip | Smaller store, predictable retention | S |

### Status of the small wins (2026-12-12)

A1 to A8 were approved and built for 0.6.0 (CHANGELOG, Unreleased). A9 to
A13 go to the v2 design check with sections B and C. Parts of A2, A5 and A8
were left out and also go to the v2 design check:

| Item | Shipped | Deferred to the v2 design check |
|---|---|---|
| A1 | Hotkey again moves down; releasing the modifiers pastes; auto-repeat ignored (90 ms gap) | — |
| A2 | Tray item and `clipmonger-cli ignore-next`; popup status shows it armed | A global hotkey of its own (the CLI can be bound to a desktop shortcut meanwhile) |
| A3 | `privacy.ignore_patterns`, regexes over text payloads, counted as privacy skips | Per-app patterns |
| A4 | `popup.hide_from_capture`, off by default, skipped in Windows remote sessions; Windows and macOS only | — |
| A5 | Settings › Databases **Clear history…** and `clipmonger-cli clear-history --yes`; pinned and permanent clips kept | Emptying the live clipboard on clear (needs a clipboard write path in every backend); putting the next entry back on the clipboard when the top entry is deleted |
| A6 | `popup.plain_paste_hotkey` pastes the newest clip as plain text (a file list as paths), bound with the permanent chords on every backend; refused while the latest copy was not stored | Pasting the live clipboard when it differs from the newest clip |
| A7 | Canonical pixel hash for PNG; v1 rows still dedupe through the legacy hash | — |
| A8 | Popup status line names the reason for ten minutes: private, pattern, strict, short, app, ignore next | App-denylist skips from the Windows, X11 and macOS monitors (they filter before the daemon sees the copy, so only the GNOME extension reports them); the "sensitive data on clipboard, Clear" banner |

## B. Details that should shape planned v2 work

- **Paste method per program** (F-206 / per-app rules): a user-editable table
  of program to method: Ctrl+V, Shift+Insert, Ctrl+Shift+V, type the text,
  or clipboard only. ArsClip (with cmd.exe preset to clipboard-only), Ditto
  (PasteStrings; issue #649 "just pastes v") and CopyQ (window regex) all
  have it. Today our terminal list (`SHIFT_PASTE_APPS`) is fixed in code.
  "Type the text" is the answer for RDP and VM consoles that ignore Ctrl+V
  (CopyQ #3444).
- **Per-app rules UI**: ArsClip shows the target program's options right in
  the popup (paste method, ignore HTML/RTF/files/pictures, disable monitoring).
  Maccy adds an allowlist switch ("ignore all apps except listed"). CopyQ's
  ordered rule list (match content regex, window title, format; then copy to
  group, ignore, or transform) is a tested model for the rule engine.
- **AutoSwitch** (F-304): ArsClip learns it without set-up: the first time a
  program opens the popup it is tied to the current group.
- **Multi-clip paste** (F-206): paste several selected clips joined by a
  separator, in either order (Ditto, ArsClip); a paste queue where each
  Ctrl+V pastes the next item, cancelled by any outside copy (Maccy, CopyQ);
  ArsClip's Form Mode (paste, Tab, reopen). Asked for in Maccy (#239) and
  CopyQ (#1447).
- **Text transforms** as paste actions: trim, case changes, remove line
  breaks, strip formatting (Ditto, ArsClip, GPaste). Cheap and popular.
- **Search**: fuzzy, regex and a "mixed" fallback (Maccy, Ditto); rank
  matches near the start first (ArsClip); include permanent clips and,
  optionally, removed ones (ArsClip). Ours is a plain substring match
  (`crates/app-ui/src/search.rs`).
- **Edit a clip**: alias/title, plain-text edit, open in an external editor,
  inspect and delete individual formats (Maccy, Ditto, CopyQ, GPaste).
- **Macros and plugins** (F-305..309, F-801):
  - CopyQ's event hooks (clipboard changed, own/secret/hidden change, items
    added/removed with veto, start/exit), scripts off the UI thread, and
    commands shared as plain text.
  - CopyQ plugin capabilities: render items, back a group's storage (sync,
    encryption), match in search, ship commands, own a settings page.
  - ArsClip: PROMPT/PROMPTOPTIONS (fill-in templates offering recent clips),
    split-and-loop paste, a timeout for scripts, and running commands that
    need no focus before the ones that do. One shared script engine broke
    nested calls.
  - Klipper: regex triggers with capture groups; output ignored, replacing
    the clip, or added as a new one; users want the clip on stdin.
- **Pins** (F-205): pinned items do not count toward caps and survive Clear
  (Klipper; users were surprised when Clear removed starred items, bug
  517647); a "never auto-delete" flag without making a permanent clip (Ditto,
  #360).
- **No-focus mode** (F-208): ArsClip switches to it automatically for an
  Explorer rename field; Maccy stopped taking focus because it closed
  password fields (#743).
- **Office picture + text**: see plan step 8 (ArsClip's two-entry split).
- **macOS polish**: template (monochrome) menu-bar icon (Maccy); explain in
  the Accessibility prompt that each new build needs the grant again (Maccy
  #159; same for our ad-hoc signing).
- **i18n** (F-803): Maccy runs translations through Weblate with one string
  table per settings page, in about 40 languages.

## C. Bigger features to consider (not in the plan)

| Idea | Seen in | Notes | Effort |
|---|---|---|---|
| **Encrypt the stored history** (password in the OS keyring; optional re-lock) | CopyQ (PBKDF2 key wraps a random data key, AES + HMAC per item), GPaste (encrypted file or SQLite) | Most-requested missing feature in Ditto (#171, #657, #325) | M-L |
| **Password items / secret permanent clips**: masked, never written to disk, removed from the clipboard after a timeout, re-offered with the secret hint | GPaste | Pairs with encryption | M |
| **Privacy modes**: clear the clipboard on screen lock (GPaste), memory-only history (Klipper, CopyQ per group), clear on quit (Maccy) | 4 of 6 | Small each once settings exist | S-M |
| **Put the newest clip back when the clipboard empties** because its app quit | Klipper (on by default), GPaste | Matters on X11 without a clipboard manager and on wlroots. Never for passwords; never leave a marker-only clipboard (KDE bug 512183) | M |
| **Drag a clip out of the popup**; thumbnails for copied files | Klipper | | M |
| **Search history from the desktop's own search** (GNOME overview provider) | GPaste | | M |
| **Text from images (OCR)** for searching screenshots | Maccy | Windows.Media.Ocr / optional tesseract | M |
| **Folder-backed snippet group**: a permanent group stored as plain files users can edit anywhere | CopyQ (itemsync) | Not the v3 sync; a simple, editable form of it | M |
| **Extra copy buffers** with their own copy/paste hotkeys | Ditto | Niche | M |

## D. Lessons for v3 sync

- Do not copy Ditto's network sharing: it listens on every interface by
  default with a default password ("LetMeIn"), has no MAC or replay
  protection, trusts self-reported peer names, logs the password on a decrypt
  failure, and appears to serve any file path a peer asks for. Use device
  pairing with per-device keys, authenticated encryption, off by default,
  and serve only what was explicitly shared.
- ArsClip keeps one database per machine in a shared folder and exchanges
  small per-instance files: matches our "never open a live SQLite from a
  synced folder" rule.
- CopyQ's folder sync: poll rather than watch, stale lock files, retry on
  cloud-client file locks, keep all I/O off the UI thread (#3629, #3697).

## E. Pitfalls others hit: check ours

| Area | Lesson | Source |
|---|---|---|
| Capture | Read each format only once per copy: some sources serve data once (wl-paste, Spectacle) | Klipper bug 497735 |
| Capture | Never read LibreOffice's link format: Writer adds DDE bookmarks and marks the document changed | Klipper bug 500903 (we skip `x-os/` formats) |
| Capture | Rendering formats on request can freeze the source app (Excel RTF, Calc bitmap of big ranges); time-limit reads | Ditto #15, KDE 527045, CopyQ |
| Capture | Clipboard locked by Office: retry, and learn a per-app delay | ArsClip |
| Capture | Drop entries that have no payload, only metadata (e.g. `chromium/x-*`) | Klipper bugs 510501, 512183 |
| Capture | Leave fast-changing metadata types out of duplicate checks | Maccy |
| Windows | "OpenClipboard failed" after hours; release handles reliably | Ditto #1033 |
| Windows | Wait for physically held modifiers (also the Win key) before sending Ctrl+V; send Insert as an extended key | ArsClip, CopyQ #3398 |
| Windows | The foreground window may not be a real target; pick one you can switch back to | CopyQ #2556 |
| Windows | Enter needed twice with key remappers (PowerToys) running; test with them | Ditto #769 |
| Windows | Screen-capture exclusion hides windows inside RDP; skip it there | CopyQ #3593 |
| GNOME ext | Cap and time-limit every read in the Shell; one read at a time; drop late replies | GPaste |
| GNOME ext | Do not take the selection inside the owner-changed handler; wait one main-loop turn | GPaste |
| GNOME ext | Labels with tabs sent Pango into an endless assertion loop that filled the disk: sanitise and shorten text before JS | GPaste #469 |
| GNOME ext | Daemon and extension version skew after an upgrade crashed the Shell; detect and offer a restart | GPaste |
| Portals | GlobalShortcuts breaks when the portal starts late or restarts; re-register when its owner changes; one bind at a time | CopyQ #3616/#3680, GPaste |
| GNOME 49 | X11 key grabs no longer reach XWayland apps when another window has focus: our X11 fallback path | CopyQ 18.0 |
| macOS | Option-only shortcuts blocked on macOS 15 betas, and character-typing combos blocked in password fields: default to Cmd/Ctrl combos | Maccy #813 |
| macOS | Ignore typing while an input-method candidate window is open | Maccy |
| All | Memory growth over days of uptime is the top open bug in two projects; our soak covers 24 h | Maccy #384, CopyQ #3247 |
| Clipboard bar | Always-on-top is lost after full-screen video; re-assert it | ArsClip |
