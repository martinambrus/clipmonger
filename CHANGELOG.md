# Changelog

All notable changes to Clipmonger. Semver per seg-12 §6; `1.0.0` is
reserved for the release that passes all seg-11 §5 gates.

## [Unreleased]

### Added

- Settings › History › **Office picture split programs**: a copy from a listed
  program that holds both a picture and visible text, such as cells from Excel
  or LibreOffice Calc, is stored as two entries: the picture first, the text
  newest. Empty (off) by default, and off in strict privacy mode. On GNOME it
  needs the extension supplied with this version. Other Wayland desktops do not
  say which program copied, so nothing is split there.
- Right-click a history clip and choose **Paste as** to paste it as plain
  text, trimmed, UPPERCASE, lowercase, Title Case, Sentence case, on one line,
  or without blank lines. The stored clip is not changed; it moves to the top
  of history as with a normal paste. Works for text and file lists, in both
  popup layouts.

- Popup search ranks leading matches first, then word-boundary matches, then
  interior matches, preserving recency within each tier and permanent-first
  ordering. Searches finish collecting before displaying their sorted rows.

- Empty substring and words searches retry history, file names and permanents
  with fuzzy matching by default (`popup.search_fuzzy_fallback`), with a popup
  status message identifying the fallback.

- Popup search offers substring (default), all words, fuzzy and smart-case
  regular expressions through Settings › Popup. History, file names and
  permanents use the same mode. Words, fuzzy and regex match the clip text and
  each file name separately, so `^` and `$` anchor to
  each part. Regex searches the first 1 MiB of each text and shows an
  invalid pattern's error on one line above the status.
- Choose how Clipmonger pastes into each program: Settings › Popup ›
  **Paste method per program** offers Ctrl+V, Shift+Insert, Ctrl+Shift+V,
  Type text and Clipboard only. A rule names a program by its executable
  name, window class or app id (case and a `.exe` or `.desktop` ending are
  ignored), or `*` for every program. A rule overrides **Popup paste
  delivery** for its program. See the paste modes guide for details.
  - **Clipboard only** leaves the clip on the clipboard, presses nothing and
    says "Copied — paste it yourself" (a notification on Linux, a tray
    balloon on Windows).
  - **Shift+Insert** also puts the clip in the Linux primary selection, so
    xterm and similar programs paste the clip rather than the last selected
    text. With **Restore clipboard after paste** on, the previous selection
    comes back too.
  - **Type text** types on Windows and macOS. Linux cannot type yet and
    presses the program's usual paste key instead.
  - On GNOME, rules need the extension from this version.

- Colour codes in popup history rows show a small swatch in both layouts,
  with a checkerboard for transparency and a normalised value on hover.
  Supports hex, RGB/RGBA and HSL/HSLA colour codes.

- Right-click a history clip and choose **Show QR code** to move its full
  text or file paths to a phone. The popup shows a QR code for up to 2953
  UTF-8 bytes; Escape or Close returns to the list without pasting.
- `clipmonger-cli config get [KEY]` prints all stored settings or one dotted
  key as JSON. Unknown keys exit with a clear error.
- `clipmonger-cli copy ID` and `copy-permanent ID` put a stored clip on the
  clipboard without pasting, changing focus or restoring the previous copy,
  and move it to the top of the history as a paste does. GNOME without
  data-control publishes one format, chosen as paste chooses it. Both
  commands report the published format in their JSON reply.
- `clipmonger-cli add [--mime MIME]` stores stdin in history through the
  normal capture rules, without changing the clipboard, and prints its id.
  It bounds stdin by both the capture size limit and the format class limit,
  refusing a class-limit excess without uploading its payload. A larger
  input with no tighter class limit is stored as a "too large" entry.
  It leaves a pending "Ignore next copy" for the next real copy.
- Settings › History: `history.max_images` gives picture-only clips a
  separate count cap, so they do not push text or mixed clips out of the
  item limit. Pinned pictures remain exempt. Zero (the default) keeps the
  existing shared item count; byte and age caps still apply to all clips.
  Pictures added from stdin count toward the picture cap as well.
  Lowering any history cap in Settings now trims the history at once.
  A failed trim logs one warning and keeps the new setting saved and live.
- Settings › History: per-format byte limits (`monitor.format_limits`) can
  drop bulky text, HTML, RTF, pictures or file lists while keeping the other
  formats of a copy. Enter `html=1048576, image=0`; zero or an omitted class
  has no own limit. Too-large text also drops its HTML and RTF copies,
  including the selection picture offered by Office apps. The popup explains
  when every format exceeded its limit, and a pending "Ignore next copy"
  stays armed for the next copy. An unknown class in a hand-edited config
  file is kept and ignored instead of resetting the other settings.
  Pasting or copying a stored clip whose formats now exceed those limits
  preserves the last capture status instead of reporting a refused copy.
- Settings › About and Help: **Send feedback…** opens a GitHub issue form
  with the version and system filled in. Nothing is sent until you submit
  it.
- Whitespace-only copies are no longer kept in history by default, including
  non-breaking and zero-width spaces and blank browser or Office rich text.
  Copies with a picture, an embedded object, an RTF field or a file list are
  still kept; malformed or uncertain HTML and excessively nested rich text
  are kept too.
  Settings › History can turn this off (`monitor.drop_blank`), and the popup
  says when the latest copy contained only spaces.
- A new default popup layout, after ArsClip: pinned clips on top, the
  history in clip sets of 15 (Clip set 1–15, 16–30, …) with one set open
  at a time, and the permanent groups below as sections that open one at a
  time. Page Up and Page Down move between sets. Settings › Popup switches
  back to the tabs and pages layout and sets the set size (5 to 45).
- Right-click a history clip and choose **Make permanent…** to copy its
  text into a permanent group, new or existing.
- Settings › Popup: a "Paste as plain text" hotkey (off until you set a
  chord) pastes the newest clip as plain text without opening the popup.
  A file list pastes as its paths, one per line. It pastes nothing when
  the latest copy was not stored, since the clipboard then holds something
  else. Works wherever per-clip hotkeys do, GNOME Wayland included.
- Pressing the popup hotkey again while the popup is open moves down the
  list; let go of the modifier keys to paste the selected clip, as with
  Alt-Tab. Holding the hotkey down does not race down the list.
- Settings › Privacy: "Never store copies matching" takes regular
  expressions, one per line. A copy whose text matches any of them is not
  kept in the history, for example `^\d{6}$` for six-digit one-time codes
  or a pattern for API tokens. `^` and `$` match the start and end of the
  whole copy. Also in the config file as `privacy.ignore_patterns`.
- "Ignore next copy" in the tray menu, and `clipmonger-cli ignore-next`:
  the next copy is not kept in the history, then copies are kept as usual
  again. Useful for copying a single password without pausing and
  resuming monitoring. The CLI command can be bound to a desktop keyboard
  shortcut.
- Settings › Databases: "Clear history…" deletes every clip in the
  history after you confirm. Pinned clips and permanent clips are kept.
  Also `clipmonger-cli clear-history --yes`.
- Windows and macOS: Settings › Popup can hide the popup from
  screenshots, screen recordings and screen sharing. Off by default, and
  never applied inside a Windows remote desktop session, where the popup
  would otherwise be invisible to the person using it.
- The popup's status line says why the last copy was not kept (marked
  private by the app, matched a never-store pattern, strict privacy, too
  short, an ignored app, or Ignore next copy) for ten minutes or until a
  copy is kept, and says when the next copy will be ignored.

### Changed

- Linux (X11): ignored apps and the privacy denylist also recognise a program
  that owns the clipboard through a helper window, such as LibreOffice, by its
  main window or its process name.

- Popup history and permanent search rows show leading and trailing spaces
  as `·`, tabs as `→`, and newlines as `↵`, in both the sets and tabs layouts.
  Picture rows with blank text show only the thumbnail. Trailing marks are
  omitted when a history preview may be capped. Marks are applied before
  shortening the label; clipboard contents and tooltip text stay intact.

- The same picture copied twice is now one history entry even when the
  two copies were saved differently, for example by two apps or a
  screenshot tool and a browser. Pictures are compared by their pixels
  instead of their file bytes. Pictures already in the history are still
  compared the old way.
- A copy is checked against the recent history without reading the
  recent clips back from disk, so copying stays fast with many large
  clips in the history.

### Fixed

- On Windows, macOS and the X11 clipboard, one oversized copy that the system
  announces more than once gets one **Too large** entry instead of several.
  Wayland, the X11 primary selection and the GNOME extension cannot tell such
  repeats apart yet.

- A clip you deleted while it was still on the clipboard no longer comes
  back when Clipmonger starts again, until removed clips are purged or history
  is cleared. Copying the same content again still saves it. Some clips saved
  by older versions can still come back.

- What is already on the clipboard when Clipmonger starts no longer shows as
  a newly skipped copy, raises the privacy skip count or uses up **Ignore
  next copy**, including private content from a password manager.

- GNOME Wayland: password hints are still observed while the daemon is
  unavailable, so a password manager exiting before reconnection cannot
  expose its copied text in history. Privacy markers wait for reconnection
  and preserve their startup flag; ordinary payload reads wait too. Each
  sensitive owner's text is read once after a successful answer, while failed
  reads keep retrying until delivery resumes.

- GNOME Wayland: capture logs when repeated failures pause it. Pauses from
  local errors retry after 30 seconds; connection failures still wait for
  a successful reconnect.

- GNOME Wayland: if the connection drops during clipboard reads, capture
  waits for a ready connection before building or consuming the report.

- GNOME Wayland: copies with several large formats send each payload once
  and use blob uploads when their combined report would exceed the IPC limit.

- GNOME Wayland: failed image and rich-format reads are retried instead of
  cached as empty. After three polls with failed reads, capture keeps the
  available formats. When clipboard owner signals are available, unread
  formats are cached with an unknown size, preventing repeated requests
  and a second clip from a later successful read. The extension logs whether
  the signal is available when capture starts.

- GNOME Wayland: retrying a sensitive copy preserves its remembered text when
  a later clipboard read fails or returns empty. Sensitive markers now carry
  the startup observation flag, including when delivery must be retried.

- GNOME Wayland: a failed clipboard text read is retried before storing the
  other formats, preventing partial copies followed by a second history entry.
  After three consecutive failed reads from the same owner, the available
  formats are captured so an unresponsive program cannot block capture.
  When clipboard owner signals are available, text reads then stop until the
  owner changes, also when the other formats match the previous copy. This
  prevents a second entry if the text becomes readable later. Text-only
  copies keep retrying until readable, since nothing else could be captured.
  A new owner gets fresh text reads even if it takes over during a pending
  format-list read.

- GNOME Wayland: copies made while Clipmonger is stopped or restarting are
  retried when it reconnects. Refused copies are not repeatedly submitted;
  a reconnect only retries copies whose delivery is still pending. Delivery
  gives up after the same copy fails on three connections. Local report
  errors skip that copy without pausing capture of later copies. Repeated
  failures while reading or deciding a copy pause capture until reconnection.
  A reconnect during clipboard reads no longer repeats a report that was
  delivered on the new connection. Ordinary payload reads and report building
  wait until the daemon connection is ready.

- Loading config.toml reports ignore patterns beyond the compile cap by their
  original list indices, and reports a pattern set that cannot compile together.

- A successful save clears whole-file and saved-section warnings, while the
  original backup name stays visible in Settings until restart. Sibling keys
  sharing a name prefix keep their own warnings.

- Settings explain safer privacy fallbacks and retained list entries, and
  unreadable files show a permissions hint without promising an unreadable copy.

- Backup refusal is checked with a writable profile and a write-only original,
  so the regression test proves preservation happens before an atomic save.

- Settings refuse linked config.toml files with instructions for editing the
  target or replacing the link, and preserve owner read-only files. Links stay
  outside the profile replacement boundary used by backup and restore.

- Bare strings in privacy lists are kept as single entries, and malformed
  privacy, popup and updates sections use the stricter privacy flags.

- An invalid value in config.toml now defaults only that setting, preserving
  other settings and unknown keys. Invalid privacy settings fall back to the
  stricter choice, and privacy lists keep their valid entries. Settings names
  rejected keys and clears each warning when fixed; unreadable files start with
  defaults. Before the first edit, the original bytes are preserved once in a
  private config.toml.broken timestamped file. Backup failures refuse the edit
  and log only their error class and code; removed files do not block edits.
  Settings saves replace the file atomically, and invalid incoming backup
  configurations are refused before restore installs anything.

- GNOME Wayland: copies from LibreOffice and programs offering many clipboard
  formats are captured even when some target names cannot be used. The GNOME
  extension skips unusable names and keeps privacy checks on the full list.

- Linux: with **Capture primary selection** on, newly selected text was not
  stored. It is now.

- Restarting Clipmonger no longer adds the current clipboard to history
  again when it is already there, however old the entry. On GNOME Wayland a
  restart could store it a second time through XWayland. New content found
  at start is still stored.
- X11: xterm and other Xt programs pasted nothing when Clipmonger held the
  clipboard, for example after picking a clip from the popup. Clipmonger
  now stamps its selection replies with the time of the request, which
  these programs require.
- GNOME Wayland: a copied spreadsheet cell or other Office text no longer keeps
  a picture of the selection unless Office picture splitting is enabled, and
  does not read that picture when it will be discarded. This needs the GNOME
  extension supplied with this version; reload it after updating.
- Two copies made within the same millisecond on Windows or macOS could replace
  each other in the history.
- GNOME Wayland: the popup now hides after losing focus even when another
  window covers it completely.
- A number or text copied from a LibreOffice or Microsoft Office document
  (for example a spreadsheet cell) and pasted from the popup into
  LibreOffice Calc came in as a picture of the cell. Office apps add a
  picture of the selection to each copy; Clipmonger now keeps only the
  text of such a copy, so it shows as text in the popup and pastes as text.
  A copied picture with no text is still kept as an image.
- GNOME Wayland: a copied file list pasted from the popup into a file
  manager (Files, Nemo, Caja, Thunar, PCManFM) now pastes the files. It used to
  paste nothing there, because only the paths' text reached the clipboard.
  Pasted into other windows it still gives the paths as text.
- macOS: a popup paste could fail with "paste target dead" although the
  target app was in front (seen on macOS 13, mostly on a second paste in a
  row). The daemon's app lookup sometimes misses a running app for a moment;
  it now checks that the process still exists and asks again on the main
  thread before giving up.

## [0.5.0] — 2026-11-15

### Added

- Hovering an image in the popup shows it enlarged in a tooltip.
- Settings, **Databases**: database size, write log and large-item sizes,
  free space, schema version, clip counts, **Check integrity**, **Compact**
  and **Open profile folder**. The same as `clipmonger-cli db-info [--check]`
  and `clipmonger-cli db-compact`.
- Update check: once a day Clipmonger asks GitHub for the latest release and
  says so at the bottom of the popup, with a **Download** button that opens
  the release page. Nothing is downloaded or installed. A notice explains it
  once, with **Turn off**; it uses the system `curl` or `wget` and stays
  silent offline.

### Changed

- One click on a popup row pastes it (it used to select it first).
- Windows: a paste into an administrator window may now come up to 5 minutes
  after the popup hotkey press (was 30 seconds), so browsing the popup first
  no longer makes it fail.
- The light popup has the Windows menu colour (#F0F0F0, as in ArsClip), so it
  stands apart from white windows; rows have space on both sides inside their highlight.
- History retention also runs every hour, so **History retention days**
  removes old entries while nothing new is copied.
- The Windows admin helper's pipe accepts only the signed-in user and SYSTEM.

### Fixed

- The popup could start in the dark theme (and default keys) when the
  daemon was still starting; it now loads the settings once the daemon is up.
- Linux X11: an idle daemon used about 1.6 % CPU (polling loops); it now
  waits for X events and idles at about 0.15 %.
- `clipmonger-cli list` failed ("response exceeds frame limit") once history
  held many large texts; the reply is now cut to fit (`"truncated": true`).
- Windows: when a task named `ClipmongerHelper` with another definition
  existed, enabling the admin helper failed at every start; the registrar
  now replaces it.
- Security: the bundled SQLite is updated (rusqlite 0.41, libsqlite3-sys 0.39)
  for CVE-2026-119375 (RUSTSEC-2026-0459): a database opened with a crafted
  `-wal` file of another page size could return stale memory. A crafted
  backup ZIP could carry such a pair.
- KDE Plasma 5 on Wayland: with the popup open the UI used 30-55 % CPU; it
  now idles near 0 %.
- KDE: a permanent clip created on the key of a deleted one (or after a
  chord change) never fired, because KDE kept the old shortcut holding the
  key. Clipmonger now removes its own stale shortcuts before binding.
- Linux: after `apt remove` or `dnf remove` the per-user Start on login entry
  stayed and pointed at the removed program; it now carries `TryExec`, so the
  desktop skips it once the program is gone.
- Windows: a restore did not refuse a backup file that was also hard-linked
  inside the profile; the same-file check now works on Windows too.
- Windows: Apps and Features shows Clipmonger's version and publisher.

## [0.4.0] — 2026-11-09

### Added

- Clipmonger has its own icon on Linux, Windows and macOS: launcher, programs,
  installer, windows, notifications, and a tray icon with normal, paused and
  degraded variants. Windows and macOS now show the state in the tray too.

### Changed

- Popup search now searches the whole history and every permanent clip and
  shows its own paginated results view, with the total match count.

### Fixed

- Wayland: the popup grows to fit its clips reliably. At the pointer it
  reaches the bottom of the screen; the GNOME extension must be reloaded
  (log out and back in) for this.

## [0.3.0] — 2026-11-08

macOS release: one universal app for Intel and Apple Silicon Macs on macOS
10.15 Catalina and newer, at feature parity with Windows and Linux.

### Added

- macOS backend: capture of text, HTML, RTF, images and file lists (with
  the nspasteboard.org concealed and transient markers honoured), global
  popup and permanent-clip hotkeys, paste into the app you were in (Cmd+V
  with guarded restore, or typed text), menu-bar icon, start on login
  (LaunchAgent), popup at the pointer within the screen's visible area.
- macOS packages: `Clipmonger.app` as a `.dmg` and a `.zip` (universal,
  signed ad hoc), with the licence texts and `RUST-NOTICES.txt`.
- `clipmonger-cli uninstall [--delete-history]` on macOS: stops Clipmonger,
  removes its login item and optionally the history.
- Accessibility status on macOS: without the permission, paste reports
  "Degraded" with the System Settings path, and Clipmonger notices a grant
  without a restart.
- GitHub Actions builds and tests on Intel and Apple Silicon (macOS 15 and
  26) and builds the universal app.

### Fixed

- Unix socket paths that would exceed the system limit fall back to a short
  path (long profile folders, macOS temporary folders).
- Store tests: a deadlock and timing flakes under load.

### Changed

- Settings on macOS hide the Scroll Lock and primary selection options,
  which do not exist there.

## [0.2.0] — 2026-11-07

Linux release: packages for every major distro and fixes from acceptance
runs on GNOME 46 to 51, KDE Plasma 5.27 and 6, Xfce, Cinnamon, Sway,
Hyprland and COSMIC.

### Added

- Linux packages: `.deb` and `.rpm` (programs in `/opt/clipmonger`, menu
  entries, the GNOME Shell extension system-wide) and a per-user installer
  for any distro (`install.sh`, curl or wget one-liner, checks
  `SHA256SUMS`, installs into `~/.local`, `--uninstall`).
- Release binaries are built in a Debian 12 container: they run on glibc
  2.35 and newer instead of needing the build host's glibc.
- KDE Plasma Wayland: auto-paste through KWin fake input, popup and
  permanent-clip hotkeys through the GlobalShortcuts portal (also on
  Plasma 5.27).
- Sway and Hyprland: auto-paste through the virtual keyboard; Settings
  shows the commands to bind the popup, each permanent clip and the login
  start.
- COSMIC: auto-paste with toplevel focus tracking (COSMIC Terminal gets
  Ctrl+Shift+V).
- `clipmonger-cli permanent-delete`.
- Release regression runbook (`tests/manual/release-regression.md`) and the
  VM harness that drives it (`tests/vm`).

### Fixed

- Terminals now get Ctrl+Shift+V (they ignored Ctrl+V), including GNOME
  Terminal on GNOME 46 Xorg.
- GNOME Wayland: permanent hotkeys, duplicate image and file rows, Shell
  freeze on large images, large-clip paste and format choice, popup
  placement on GNOME 50, a UI crash on GNOME 50, auto-paste on GNOME 51
  (removed Clutter API), and the extension being refused on GNOME 47 to 51.
- GNOME 48+: the popup now opens with keyboard focus, and the extension
  reconnects within seconds of a daemon start, so GNOME no longer shows
  its own "Set shortcut" dialog for the popup hotkey.
- KDE Plasma Wayland: the Settings window froze (and the hotkey stopped
  working) when opened from the popup.
- Wayland: a hotkey press brings an open popup to the front with focus.
- X11: INCR transfers truncating or stalling, Qt images not captured,
  Klipper refills stored as new rows, charset-twin duplicates.
- GNOME Xorg: Clipmonger's own paste and permanent-clip writes were stored
  as new rows; tray paused state; denylist.
- Cinnamon: every second popup opened without keyboard focus.
- Tray icon missing when the panel or bar starts after Clipmonger.
- A stale "Connection lost" line right after the daemon started.
- Password-manager text re-offered without its hint is no longer stored.
- Windows: per-clip hotkey paste into an elevated window with modifiers
  held.
- Windows: the uninstaller left the `licenses` folder (and itself) behind
  and reported an error; the installer build now checks that every
  licence file is uninstalled.

## [0.1.0] — 2026-11-04

First public pre-release, for Windows and Ubuntu (`.deb`).

### Added

- One CPU-rendered egui UI across Windows, X11 and Wayland, with independent
  popup and Settings windows, hidden logic and persistent geometry (ADR-005).
- Image/file-list previews, bounded thumbnail work and lazy file metadata.
- Default-off Windows Scroll Lock monitoring toggle and decoded UTF-8
  minimum-length filtering.
- Self-write suppression diagnostics and capture filtering for daemon paste
  and restore writes before history ingestion.

- Paste delivery switch `popup.delivery` (config window, Popup tab):
  `clipboard_restore` (default — clipboard write + Ctrl+V with
  guarded restore, any size, standard and elevated routes) or
  `unicode_inject` (synthetic keystrokes).
- Portable mode: a `portable.marker` file next to `clipmonger.exe` keeps
  the profile beside the binary.
- One UI per profile (ADR-004): starting Clipmonger again brings up the
  running popup instead of a second copy with a second tray icon.
- Daemon-to-UI push (`events.subscribe`, `ui.show_popup`):
  `clipmonger-cli show-popup` opens the popup through the daemon, which
  starts the UI when none is running.
- `popup.preview_lines` (default 3, Popup tab): popup previews keep up to
  that many lines; `popup.preview_width` caps their total characters.
- The popup sizes itself to its clips at every show: it grows with the
  clip list up to 90% of the monitor's usable height (on Windows without
  the taskbar), is at most 30% of its usable width, and is sized again
  after a DPI or zoom change. While open it only grows.

### Changed

- Popup list: the separate "Current item" block is gone (the newest row is
  the current clip), "First page" is disabled on the first page, "End of
  history" follows the last row, and text rows no longer get an empty
  thumbnail box.
- Popup rows are highlighted and picked anywhere across their full width,
  a shortened preview shows its full text in a tooltip, and image rows
  show only the thumbnail.
- Settings filter searches every tab: matches are grouped under tab
  headings, and picking a tab clears the filter.
- Settings validation errors show in red under the setting: unparsable text
  unstages the older value, a value the daemon refuses on Apply keeps its
  text and focus, and the field keeps keyboard focus while errors appear.
- Windows admin-window paste (ADR-003): the app asks once when an
  elevated window is first focused. Program Files installs then use one
  UAC prompt to register a logon task that starts the elevated helper
  silently at every logon; portable copies use one UAC prompt per run and
  never create a scheduled task. Daemon, helper and popup run without
  console windows.
- The daemon owns the popup hotkey on every OS (ADR-004): presses on X11,
  through the Wayland portal and from the GNOME extension now open the
  popup. On Windows a changed popup hotkey applies without a restart; a
  refused chord keeps the previous one and shows in caps. Admin-window
  pastes need the hotkey press that opened the popup: from popups opened
  by the tray, the CLI or a second launch they are refused with a
  visible reason.
- Settings: the unused `windows.helper_auto_elevate` row was removed
  (28 rows).
- Settings: placement, paste delivery and log level are dropdowns; the
  Permanent Clips note says a clip's hotkey works once the clip is saved.

### Fixed

- Error text in the popup and in Settings is readable: a lighter red on
  dark and a darker red on light themes replace pure red, and the popup
  error is plain text without a tinted box.
- Windows clipboard pastes no longer randomly insert nothing: the capture
  monitor leaves the clipboard alone briefly after the daemon's own paste
  write, so the target's Ctrl+V can read it.
- Portable mode: Start on login is disabled with the reason shown, and the
  daemon refuses the change as unsupported instead of reporting a failed
  apply. `status` reports `autostart_portable`.

- A long popup history no longer runs under the footer, and a paste error is
  shown in a red box above the status line.
- A popup opened by `clipmonger-cli show-popup` pastes into the window that
  was active, instead of the next window Windows activates after the popup
  hides.
- Popup context, keyboard ownership, placement and offline/shutdown handling
  in the unified runner; Settings and remote displays use the same UI.
- Windows popup activation uses asynchronous showing and bounded confirmation;
  helper jobs recheck expiry before dispatch.
- Linux popup events carry X11 timestamps and available Wayland activation
  tokens; registered X11 popup presses toggle without creating a paste target.
- Capture loops recover, oversized captures become visible stubs, and Windows
  marker/fingerprint reads and image decoding stay bounded.
- Blob reuse verifies stored content, ingestion failures are reported, and
  backup/restore preserves raw config with checksum and rollback validation.
- X11 text aliases are served consistently; self-write matching retains
  privacy/size checks and complete backend projections.

Current native acceptance for the CPU runner and clipboard paths remains
pending; dated verification notes below retain their original scope.

- Any process holding the profile token could obtain an admin-paste
  gesture through `hotkey.fired` (ADR-003 known limitation); gestures now
  come only from hotkey presses and go only to the verified UI.
- Settings: the Windows settings window showed text values in JSON
  quotes, so an edited value (for example `popup.hotkey`) failed
  validation and was never applied; list values in both settings windows
  were shown as JSON but read back as comma-separated text. Both windows
  now show and read the same text form for every row kind.
- A refused admin-window paste from a popup not opened by the hotkey (no
  gesture) marked paste Degraded ("elevation refused") until the daemon
  restarted. It is now refused and audited only; a cancelled UAC prompt
  still degrades paste (seg-04 §5).
- GNOME extension: until the daemon's config arrived it registered the old
  default shortcut `Ctrl+Alt+V`, and its settings schema still defaulted to
  it; it now uses `Ctrl+Alt+H` like the daemon.
- Windows popup: a popup opened by `clipmonger-cli show-popup` or by
  starting Clipmonger again pasted into the window of an earlier hotkey
  press instead of the window in front, because it kept that press's
  target after hiding. It now forgets the target and the admin-paste
  gesture whenever it hides.
- Windows admin-window pastes were delayed by up to 30 s, silently
  dropped after ~7.5 min idle, or ran late into whatever window had
  focus: the helper heartbeat stalled on synchronous pipe I/O and jobs
  had neither a target window nor a deadline. Pastes now go only to the
  window the hotkey was pressed in, within 2 s of the pick, or fail with
  a visible reason.
- Tray Exit in the Windows popup now also stops the daemon (and the
  portable helper).
- The helper logon task is no longer stopped on battery power or after
  72 hours, and task creation works for install paths with spaces.
- UI test drift: the chord parser test and the settings-row tests match
  the configured default hotkey and rows again.
- The IPC acceptance suite did not compile for Windows (its socket tests
  use Unix-only APIs), so `cargo test -p clipmonger-ipc` failed there;
  those tests are now Unix-only and the protocol tests run on Windows.
- The default popup hotkey test still expected the old `ctrl+alt+v`
  default (changed to `ctrl+alt+h` in a1c36c9) and failed; it expects
  `ctrl+alt+h` now.
- UI text rendered as squares (tofu) on real displays: eframe's
  `default-features = false` had dropped its embedded/system fonts.
  Restored `default_fonts`/`system_fonts`; regression test pins it.
  Found by the user on Ubuntu 24.04 during Step 6 closure.
- Step 6 Ubuntu closure: `backup.create`/`backup.restore`/`logs.tail`
  daemon arms wired (were `unknown_method`; restore reopens the store
  in-process), seg-09 §1 popup viewport recipes (frameless/on-top)
  implemented, Linux tray added via ksni (was degraded-only).
- Joint manual QA fixes (Ubuntu, user-verified): copied text from X11
  (`text/plain;charset=utf-8`) no longer stores blank previews; arrow
  keys navigate while the popup search box has focus; Settings window
  is a deferred viewport (input/repaint independent of the popup) with
  a working native close button and status visible on every tab.
- T-409 UAC matrix (PASS 11/11, Windows host): daemon hotkey could
  never fire (global-hotkey message pump + registration thread);
  helper supervisor panicked creating the Tokio pipe outside the
  runtime; heartbeats could be mistaken for job results and the
  supervisor died after helper refusals; helper target validation
  raced the UAC desktop switch. Release builds now enable the
  platform backend features so the shipped daemon is not a skeleton.

## Unpublished 0.1.0 draft — 2026-10-27

Pre-release hardening build (R-F1). Draft artifacts are unsigned local
zips; no tag or GitHub release is created by this step (R-F4).

### Added

- Foundation (Step 1): Cargo workspace (core model/store/config/policy,
  platform traits + fakes, IPC, daemon skeleton, CLI skeleton);
  T-201..T-210, T-301..T-308, T-310..T-314.
- UI shell pilot (Step 1b): popup/tray/lifecycle against fakes + real IPC.
- Windows backend (Step 2): clipboard listener/transfer, hotkeys, enigo
  paste, on-demand elevated helper protocol, tray, autostart.
- X11 backend (Step 3): XFixes monitor, transfer + INCR, hotkeys, paste,
  KSNI tray model, `.desktop` autostart; Xvfb harness.
- Wayland backend (Step 4): data-control capture, portal hotkeys,
  dual X11+Wayland merge, honest write-and-toast paste fallback.
- GNOME Shell extension (Step 5): capture/hotkey relay, chunked blob
  transfer, config sync; Node test suite (T-701).
- UI v1 (Step 6): popup, maximalist config window, tray, keymap;
  permanents (store CRUD + groups, `permanent.*` IPC + exec, editor and
  popup group tabs, T-315..T-318).
- Release prep (Step 7): `[profile.release]` thin LTO + strip,
  `scripts/release-gate.sh`, headless caps golden test, `deny.toml`,
  `tests/manual/` QA scripts, release/perf evidence.

### Changed

- Nothing (first release).

### Fixed

- Nothing release-scoped (first release). Pilot bug: `ipc_bridge` sent
  `{id}`, daemon expects `{clip}` (fixed in Step 6).

### Known manual-pending items

- T-409 UAC matrix and T-410 reboot leg (Windows host, user).
- T-508 real-DE pass, T-606/T-607 compositor matrix (Ubuntu box).
- T-702..T-705 GNOME legs (Ubuntu 24.04 GNOME box).
- T-905..T-908 UI matrix (real displays).
- Per-box caps goldens beyond headless, coverage-floor enforcement,
  update-check (T-1202, out of 0.1.0 scope), cargo-packager installers
  (deferred to native runners).
