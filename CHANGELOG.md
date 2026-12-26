# Changelog

All notable changes to Clipmonger. Semver per seg-12 §6; `1.0.0` is
reserved for the release that passes all seg-11 §5 gates.

## [Unreleased]

### Added

- Encrypted history, off by default: a passphrase protects clips, permanent
  clips, pictures, search data and backups. The system keychain can unlock it
  at login. **Lock now** is in the tray and in Settings; `clipmonger-cli` has
  `unlock`, `lock` and `encryption status`. Older versions refuse to open an
  encrypted profile.

- An optional clipboard bar shows your last clips at a screen edge. A click
  pastes into the window you are working in. Windows, macOS and X11; off by
  default.

- The popup can open when the pointer rests at a screen edge or corner you
  choose. Windows, macOS and X11; off by default.

- On Windows, holding the right mouse button can open the popup where you
  pressed it. A short right-click still opens the normal menu. Off by default:
  Settings › Popup.

- The popup can open over the window you opened it from, or where you last
  moved it: Settings › Popup › **Popup placement**. Drag the popup's bottom line
  to move it.

- The theme can follow the system, also while Clipmonger runs, and there is a
  high-contrast theme. New profiles follow the system; existing ones keep their
  theme.

- A notification when recording or saving the clipboard keeps failing, on
  Windows and Linux. Settings › General › **Show system notifications** turns it
  and the paste hints off.

- Permanent clips can be macros: commands in square brackets insert dates and
  clips, press keys, wait for a copy, start programs and search the web for the
  copied text. Settings has an editor with an Insert menu, a check and a test.
  Macros run from a hotkey, the popup, a clip's menu and the tray, and can be
  stopped. On X11 a macro goes on as soon as the window has read a paste.
  Clipmonger asks before a macro starts a program for the first time, and again
  after any change. ArsClip imports mark its macros. See the macros guide.

- Macros can carry a JavaScript that reads and changes clips and the clipboard,
  pastes, shows messages and starts the commands the macro declares. It cannot
  open files or use the network by itself. Imported and restored scripts stay
  off until you turn them on.

- Settings › Privacy › **Never let macros start programs**. It blocks web
  searches too.

- Groups of permanent clips can be **Hotkey only**, never shown in the popup.
  Groups and clips can be reordered with Alt+Up and Alt+Down.

- Export history, permanent clips and settings to a file (Settings › Databases,
  or `clipmonger-cli export`), and import them after a check that lists what
  would change. An import adds to what you have. The file is not encrypted.

- Import the history and the permanent clips of ArsClip.

- Share a group of permanent clips with **Export this group…**.

- Clipmonger can be shown in other languages: Settings › General › **Language**,
  no restart needed. Translators can add or change a language in the profile's
  `locales` folder. A Slovak draft exists; releases do not offer it until it is
  reviewed.

- Reset one settings page or all settings to their defaults (Settings ›
  Advanced). Clips stay, and privacy lists are kept unless you choose otherwise.

- Select several clips in the popup with Ctrl+click, Shift+click or
  Ctrl+Space, then paste them together in that order, paste them one by one
  with a new hotkey, or delete them at once. **Between clips pasted together**
  sets what goes between them.

- Settings › Privacy › **Rules per program**: store nothing from a program,
  skip its HTML, RTF, pictures or files, or never store copies that match a
  pattern. **Store copies only from listed programs** leaves out every other
  program. **Rules for <program>…** on a clip opens its rule. Rules cannot
  apply on Wayland desktops other than GNOME, which do not say which program
  copied.

- Popup rows have keys, Ctrl+1 to Ctrl+0. Settings › Popup lets you change
  every popup key by pressing the new one, and gives middle click and double
  click an action.

- Shift+F10 or the Menu key opens the menu of the selected clip, of several
  selected clips or of a permanent group. The arrow keys, Enter and Esc work in
  it. The popup grows when a menu does not fit.

- Edit a clip's title and text with Ctrl+E or **Edit…**. The search finds
  titles.

- A clip's tooltip shows its size, formats, times and program. File clips have
  icons.

- The tray menu copies permanent clips.

- **Open on the permanent group last used with the program in front**
  (Settings › Popup, off by default).

- **Select what was pasted** (Settings › Popup, off by default, not on
  Wayland).

- A hotkey for **Ignore next copy**.

- A copy that was refused as private or blocked can be removed from the
  clipboard with **Clear clipboard** in the popup.

- **Skip copies whose type GNOME doesn't report** (Settings › Privacy, off by
  default).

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
  key as JSON. Unknown keys exit with a clear error, and settings in
  `config.toml` that are not valid are listed as warnings.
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
  chord) pastes what is on the clipboard as plain text without opening the
  popup. It pastes nothing while capture is paused.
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

- Plugins: small programs you install from a folder, which can add entries to
  the clip menu and the tray. Nothing runs until you allow it, after seeing what
  it asks for; a change to its files turns it off and asks again. A sample,
  Count words, is in the source. See the plugins guide.

### Changed

- Settings and the popup say when a changed capture setting needs a restart,
  and name the setting.

- Deleting a clip or clearing the history also empties the clipboard when it
  still holds that clip. **Put the next clip back after deleting the newest**
  puts the next clip there instead.

- Ctrl+Enter pastes as plain text. Holding a key down pastes once.

- Changes to ignored apps and the privacy denylist apply to the next copy,
  without a restart.

- On GNOME, a copy whose formats are never listed is now stored, unless it is
  marked as private. Until now it was skipped.

- Clips record the program they came from, except in strict privacy mode.

- On X11, **Restore clipboard after paste** brings back every format instead of
  only the text, and no longer puts back a copy marked as private.

- Pressing the popup hotkey again also steps through an open permanent group in
  the sets layout.

- Deleting a clip now erases its content at once: text, pictures, file names,
  preview and search words, also from the database's free space and write log.
  Until now the content stayed on disk until **Purge removed clips**. A
  deleted clip cannot be brought back. Only a fingerprint is kept, for up to
  7 days, so that the same content is not saved again when Clipmonger starts.
  Clips deleted with an earlier version are erased the first time this version
  opens the history.

- The Windows installer leaves Clipmonger closed after an upgrade. The finish
  page explains how to start it from the Start menu or at the next sign-in.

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

- Recording a copy no longer slows down as the history grows.

- Backing up a large history needs much less memory.

- On macOS, a copy whose data arrives a moment after the clipboard was emptied
  is no longer missed. Clipmonger cannot tell which program made it, so it
  leaves out whatever any denylist entry or rule that could apply would leave
  out.

- On macOS, typing a clip waits until the target window is in front, and
  selecting a pasted clip checks that it is still the same window, so neither
  can reach another window.

- On macOS, a paste refused by Secure Input or missing Accessibility access
  keeps the clip on the clipboard for Cmd+V. **Type the text** no longer says
  so, because it copies nothing. The messages are translated, also in the
  clipboard bar, and Windows and X11 show "Paste is not available right now"
  again instead of an English detail.

- On Windows, turning **Hold right-click** off or quitting while the button is
  held no longer leaves the window with a release and no press.

- In the popup, closing a menu or a row disappearing under the pointer no
  longer swallows or doubles the next click, and clicking a disabled
  **Paste as** keeps its menu open. Names keep flags and emoji whole, and
  hidden characters are written out in more places.

- GNOME without clipboard-owner signals: Clipmonger's own paste is recognised
  after capture was off because the denylist was not empty, and a copy is
  checked by its content rather than its format names.

- Macros stop when macOS no longer lets Clipmonger see the window in front.
  A macro stopped at its question or at a script's alert no longer counts as a
  paste from its group for **Open on the permanent group last used with the
  program in front**.

- **Popup delivery dwell** waits at least 100 ms on Windows and Linux, so a
  paste is not undone before the target has read it. The saved value is kept
  and Settings shows the time used.

- While a menu is open in the popup, a click outside it only closes the menu.
  Before, it could paste the clip under the pointer.

- Invisible characters that change the direction of text are written out in the
  names of permanent clips and groups, so a name cannot look like another one.

- **Paste as plain text** and `[CLIPBRD]` no longer give an earlier text after the
  clipboard was emptied, after its program quit (X11), or after a copy that is
  kept out or cannot be read (GNOME).

- A copy that is replaced while Clipmonger reads it is no longer mixed with, or
  stored as, the later one, also when that one comes from an ignored app or is
  marked as a password. macOS and X11.

- Copying a text again right after Clipmonger pasted it is recorded again.

- Pins changed in the popup or with the command line show in the clipboard bar.

- macOS: opening the app again brings Clipmonger back after its window process
  stopped, and the popup is placed right on screens of different scale.

- The first popup after the start fits its clips and opens at the pointer also
  near the bottom of the screen, and on X11 it stays clear of the panels. On Wayland a short list opens short, without changing size.

- Settings › **About and Help** says in words what works on this system. On Linux
  it no longer lists the tray as unavailable.

- `clipmonger --help` lists the options, and an unknown option is an error
  instead of opening the popup.

- Windows: the tray tooltip stays after Explorer restarts.

- **Logging level** works.

- Large permanent clips are found by searching for text anywhere in them.

- Deleting the last clip of a history page shows the page before it.

- Key hints are readable in the dark theme.

- A notice about failed recording or saving is not lost when no window is there
  to show it.

- The lists before an import or a reset name choices as the Settings tabs do.

- Pausing from a hotkey or `clipmonger-cli`, and the new order after a paste,
  show in the app at once.

- **Paste as plain text** uses what is really on the clipboard, also after
  Clipmonger pasted a permanent clip or put earlier content back. Before, it
  could paste an older copy.

- Without **Restore clipboard after paste**, two quick pastes no longer overtake
  each other.

- A copy that is replaced before Clipmonger reads it is no longer read as if it
  were the new content, on X11 systems where the clipboard watch does not answer.

- Windows: a paste that stays on the clipboard is not recorded again as a new
  copy.

- A copy that is too large to store still shows up when applying the history
  limits fails.

- Permanent clips refuse names, texts and hotkeys that an import would refuse.

- No empty **Next** page at the end of the history.

- Hotkeys and paste keys that use `[` or `]` are accepted.

- A very long list of permanent clips no longer fails to load, and a very large
  clip no longer hides the older history after it.

- **Rules per program** that skip pictures skip every picture format.

- Settings shows its choices in words, such as **At the mouse pointer** instead
  of `cursor`. Popup keys that edit the search field or move its cursor cannot be
  chosen.

- On Linux and macOS, a backup file is readable by your user only. An older
  backup is replaced only once the new one is complete.

- The background service also shuts down cleanly when the system ends it.

- **A damaged `config.toml` no longer drops your ignore list and rules.**
  Clipmonger uses the last readable settings, or stores nothing, until the file
  is repaired, and says so in the popup and Settings.

- A clip that you delete and copy again right away is stored. A paste no longer
  puts back something you have deleted.

- The popup always opens with the newest clip selected and in view, and keeps
  your selection when the history changes while it is open. **Down** while a
  clip set still loads no longer stops **Enter** from pasting.

- A `config.toml` that gets damaged while Clipmonger runs is kept as a copy
  before a change in Settings replaces it.

- **Open on the permanent group last used with the program in front** remembers
  the window the popup was opened over.

- Permanent clips are pasted into the window the popup was opened from.

- Copies refused as private or by the ignore list stay out in more cases: when
  their program quits at once, when they are larger than 1 MiB, when another
  program offers them again, and after a paste on macOS and Windows that puts
  back the previous clipboard.

- **Windows: a refused copy no longer gets into the history after a paste.**
  With **Restore clipboard after paste** on, a copy from an ignored program was
  stored when the paste put it back on the clipboard.

- Windows: the previous clipboard is also put back after you paste a picture,
  and the clip put back after you delete the newest one is not captured again.

- On X11, **Clear clipboard** stays available when a paste puts a refused copy
  back on the clipboard.

- On macOS, **Clear clipboard** no longer erases something you copied right after
  a paste put a refused copy back.

- GNOME extension: locking the screen or turning the extension off stops a paste
  that is still running. The system log no longer names the programs you copy
  from, and the extension's description says what it does with the clipboard.

- On X11, a paste no longer hangs when the X server stops answering. A refused
  mouse selection no longer blocks the plain paste hotkey.

- **Windows: the ignore list.** A copy from an ignored program was left out
  only until that program closed or was taken off the list, and then stored.
  It now stays out until you copy it again.

- **macOS: the ignore list.** After something was copied while the popup was
  open, Clipmonger took every later copy for its own, and the ignore list did
  nothing until Clipmonger was restarted. It now asks macOS for the program in
  front each time.

- On X11, the ignore list also applies to programs built with Qt, such as Kate
  and other KDE programs. Before, Clipmonger could not tell which program made
  their copies.

- One popup key that cannot be used no longer drops all the others, and
  punctuation keys and Insert can be used.

- Delete works on the selected clip from the search field when there is nothing
  after the cursor. Esc in the **Make permanent…** form closes only the form.

- The popup reads its settings again after it reconnects to the background
  service, and an open popup follows deleted clips and changes of the "last
  copy not stored" note.

- The "last copy not stored" note names an ignored app as the reason on Windows
  and GNOME, and text selected with the mouse no longer changes it.

- On X11, accented text from old programs is stored correctly, and Clipmonger no
  longer hangs while it connects to an X server that does not answer.

- The GNOME extension follows **Monitor poll interval** and gives up on a text
  that cannot be converted.

- On X11 desktops without a clipboard manager, what you copied stays available
  after you close the program. Clipmonger offered this before, but programs
  such as those built with GTK and Qt ask for it in another way and were
  refused. A copy marked as private or from a program on the denylist is not
  kept.

- On X11, a large copy could lose its beginning. It is now stored whole, or not
  at all.

- On X11, a clip with a special format is offered to other programs under the
  format's own name, and text with letters outside Latin-1 is no longer sent
  garbled to old programs that can only read Latin-1.

- Clipmonger is much less likely to hang, or to refuse to quit, when the X
  server, the Wayland desktop or the program that owns the clipboard stops
  answering.

- Text you select with the mouse no longer uses up **Ignore next copy** when
  **Capture primary selection** is on; the copy you make next is the one left
  out. A selection you replaced quickly is no longer stored late.

- **Ignore next copy** also covers a "too large" copy that the desktop reports
  twice.

- On X11, a copy made while Clipmonger starts is no longer recorded twice, and
  pasting works without a restart when Clipmonger started before the display
  was ready.

- Restoring a backup keeps your old data on disk when the restored files cannot
  be written safely.

- **Pause for one hour**, status updates and Quit no longer wait while another
  window covers the popup.

- When a search expires while you scroll, it starts again instead of showing an
  error.

- On Windows, **Popup unicode limit** counts characters instead of bytes, so
  text with accents, Chinese characters or emoji is typed up to the full limit.

- The Windows installer asks before it replaces a newer version (a silent
  install goes on without asking), lets a running Clipmonger quit by itself
  before it ends it, and compiles its helper in a folder only administrators
  can write to. The uninstaller keeps the registration of an installation in
  another folder.

- A copy refused as private now uses up **Ignore next copy**, so the copy after
  it is stored as usual. On Linux, a copy skipped with **Ignore next copy** is
  no longer stored when it also arrives through the second clipboard
  connection.

- On KDE, a password that Klipper puts back on the clipboard is no longer
  stored when the marked copy before it could not be read.

- A copy that could not be saved is stored when it is offered again, instead of
  being taken for a duplicate.

- Clipmonger refuses to start when the system gives it no random bytes, instead
  of creating a login token that could be guessed.

- Large items left on disk by a crash or a failed save are now erased, and so
  are copies of the history left by a backup or restore that was stopped.

- **Purge removed clips** now reports an error instead of "0 purged".

- A second damaged database no longer overwrites the copy kept of an earlier
  one, and a large item is reported as not saved when its folder cannot be
  written safely to disk.

- The same text copied from programs that name its format differently is one
  history entry, and the clip used last stays on top when two are used at
  almost the same time.

- Closing a program no longer stores its last copy again after you pasted or
  typed another clip, or when only line endings or an invisible byte order
  mark differ.

- Popup search no longer finds a file list by file names it no longer holds.

- Office copies whose text is only invisible characters keep their picture, and
  so do short copies with a picture on Windows. Blank formatted copies that
  start with a DOCTYPE are recognised as blank; ones with list markers or a
  background picture are kept.

- An empty line in a list of programs no longer matches programs without a
  name.

- `clipmonger-cli add` says in words when the input is over the size limit, and
  stores a "too large" entry if the limit is lowered during the upload.

- On GNOME, capture waits until the denylist has been loaded from
  Clipmonger, so a copy made right after login or a restart is checked against
  the full list. Changes to the denylist in the extension's settings apply
  without a new login, and an entry with no program name no longer turns capture off.

- On GNOME, copying something again after you deleted its clip stores it again,
  also while the program you copy from stays open.

- The settings window of the GNOME extension opens again; it showed only an
  error. An edit there is saved when you press Enter, leave the field or close
  the window, so changing a denylist entry no longer drops it for a moment.

- On GNOME, the hour for which a password copy is remembered now includes time
  the computer is suspended. Passwords offered only as formatted text, or in a
  JSON, XML or SVG format you added to **Monitor formats**, are covered too.

- On GNOME, nothing is captured while the formats of a copy cannot be listed,
  because the copy could be a marked password; capture tries again by itself.

- On GNOME, large pictures and texts are read and checked in small steps, so
  the screen does not stutter.

- On GNOME, choosing a clip after working in one window for a long time pastes
  with that window's paste method, and an old popup no longer decides how a
  later paste is done.

- On GNOME, closing a program no longer brings back what you copied from it.
  GNOME keeps such a copy on the clipboard in one format, and Clipmonger
  stored that as a new clip even if you had deleted the original, skipped it
  with **Ignore next copy**, or copied it from a program on the denylist. A
  marked password is kept out too when its program closes right after the
  copy. Copying the same content again yourself still stores it.

- On GNOME, a copy marked as a password is kept out more reliably: its
  formatted (HTML or RTF) form is not stored either, and a marked copy whose
  text cannot be read keeps out copies that contain text for an hour.
  Pictures and files without text copied meanwhile are stored as usual.

- **Ignore next copy** is no longer used up, or bypassed, when the GNOME
  extension reconnects and reports a clipboard that is already in the history
  or was just skipped.

- On GNOME, text in more single-byte encodings (such as Thai CP874) is saved.

- On Wayland, a program that stops sending its clipboard data no longer
  blocks Clipmonger: it gives up on that copy after five seconds, saves none
  of it, and keeps saving later copies. This includes the selection copied
  by highlighting text.

- On macOS, a damaged settings file is still backed up on drives that cannot
  flush folder changes to disk.

- A copy that offers more than 32 formats is no longer lost; Clipmonger keeps
  plain text and pictures among the 32 it stores. **Monitor formats** accepts
  up to 32 formats, and a longer list saved in `config.toml` keeps its first 32
  instead of falling back to the default list.

- On X11, and on Wayland desktops other than GNOME, a copy is no longer stored
  mixed with parts of the next copy when the clipboard changes while
  Clipmonger is reading it.

- Copying an oversized item again no longer adds another **Too large** row
  that looks the same as an existing one; that row moves to the top instead.

- If the format size limits change while `clipmonger-cli add` reads its
  input, it retries once instead of failing.

- **Ignore next copy** is no longer used up by a copy that would not have been
  stored anyway because it is empty or because its formats are all over their
  own size limits.

- A copy whose formats are all over their size limits is no longer ignored
  when it comes right after a paste from Clipmonger.
- On GNOME, text copied from programs that use an older text encoding
  (such as Latin-1 or UTF-16) is now saved, converted to ordinary text.

- On GNOME, a copy that offers many formats keeps its text and picture, and
  a copy that lists more than 256 formats is no longer lost. Formats are kept
  in the order the program offered them, as on other desktops.

- On GNOME, **Monitor formats** matches format names exactly, as on other
  desktops; plain text with or without "charset=utf-8" counts as the same.

- On GNOME, a format skipped by its own size limit shows up as skipped, and
  lowering a size limit no longer adds a "Too large" entry for a copy that is
  already saved. Pasting a clip that is over a size limit no longer adds a
  "Too large" entry.

- With strict privacy on GNOME, a picture copied together with an unknown
  text format is refused instead of saved.

- Creating a backup no longer fails while the settings file has a setting
  that is not valid. Restoring such a backup works too: settings that are not
  valid fall back to safe values, as they do at startup. If a backup's
  settings file cannot be read at all, the clips are still restored and your
  current settings are kept.

- Settings changed with a `CLIPMONGER_...` environment variable are no longer
  written into `config.toml` the next time you click **Apply**.

- After you restore a backup, its history limits apply right away instead of
  at the next hourly check.

- Restoring a backup that contains settings is refused before anything
  changes when `config.toml` cannot be written. Restored files are saved to
  disk before they replace the old ones, so a power cut right after a restore
  is much less likely to leave empty files, and on Linux and macOS the
  restored files are readable by your user only.

- On GNOME, a copy made in a program on the denylist is no longer stored
  after you switch to another window. It also stays out after a quick switch
  or a screen lock.

- On GNOME, capture no longer stops when the background service leaves a
  request unanswered. It recovers on its own without adding the same copy
  twice, and a copy you skipped with **Ignore next copy** stays skipped.

- On GNOME, a password from a password manager is still kept out of the
  history when another program offers it again after the password manager
  closes, also when the password is very long or could only be read on a
  second try.

- On GNOME, password marks and the denylist still apply while capture is
  paused after an error. After a reconnect, Clipmonger waits briefly for your
  current privacy settings before storing the next copy.

- On GNOME, copying a large picture or a long text no longer freezes the
  desktop for seconds. Clipmonger stops reading a copy once it passes the
  size limit, and a clip that stays on the clipboard is not read again on
  every check. Formats that cannot be saved because the text is already too
  large are skipped. A **Too large** entry from GNOME now says "size unknown",
  because reading stops at the limit.
- Silent Windows installs and uninstalls no longer wait for message-box
  answers.

- The Windows installer upgrades an existing installation in place, keeping
  the profile, start-on-login settings and helper task. Old license files are
  replaced, and an interrupted upgrade asks you to run the installer again.
  Setup closes a running Clipmonger first.
- Closing a program such as LibreOffice after copying rich text no longer adds
  a second, text-only history entry. When the clipboard keeps only part of
  the newest clip, that is not counted as a new copy, so it does not use up
  **Ignore next copy**.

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

- GNOME Wayland: copies made while Clipmonger is stopped or restarting are
  no longer lost. The extension keeps a copy until Clipmonger has accepted it
  and sends it after reconnecting, and gives up on a copy after three failed
  connections. A copy Clipmonger refused is not sent again.

- GNOME Wayland: a copy whose text could not be read at first no longer ends
  up as two history entries (one without the text, then one with it). The
  extension tries again on the next checks; after three failed reads it keeps
  the other formats as one entry. The same applies to pictures and other
  formats, which were stored empty before.

- GNOME Wayland: copies with several large formats (for example a big
  picture plus rich text) are no longer dropped for being too large to send.

- GNOME Wayland: a password copied while Clipmonger is not running is still
  recognised, so it is not stored when the password manager exits later.

- GNOME Wayland: when capture pauses after repeated errors, the extension
  says so in the system log, and it resumes on its own.

- One wrong value in config.toml no longer resets every setting: only that
  setting uses its default, and a wrong privacy switch uses the safer choice.
  Settings lists the settings that were not valid. Before the first change is
  saved over such a file, the original is kept as
  `config.toml.broken-<number>`. Changes are refused, and the file left alone,
  while it cannot be read, is a link or cannot be written. Saving settings can
  no longer leave a half-written file behind.

- Turning update checks off from the update notice is shown as saved only
  after it was saved. If saving fails, the notice says why.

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

- Windows: a copy reaches the history at once. It used to wait up to half a
  second, and was lost when another copy replaced it in that time.
- Copying A, then B, then A again quickly keeps the last A. It was dropped when
  the repeat came within two seconds.

- On GNOME, Clipmonger says when an update still needs you to log out and in:
  until then GNOME runs the old extension, which can miss privacy settings.
  Meanwhile, copies whose program is unknown are not stored if you have an
  ignore list or rules per program.

- On GNOME, a paste no longer goes into another window when you switch windows
  while it waits. The clip stays on the clipboard for you to paste.

- On macOS, Settings opened from the menu bar comes to the front. Closing the
  popup returns to your program, and the shortcut opens the popup while
  Settings is open.

- On Windows, a copy Clipmonger refused stays out of the history after a paste
  that failed halfway. On all systems, the offer to store a refused copy is no
  longer replaced by an older one.

- Saving a clip waits when another Clipmonger program writes to the history,
  instead of failing with "database is locked". The popup and
  `clipmonger-cli status` say when the history limits could not be applied.

- Very large permanent clips are listed again. You can paste, copy and delete
  them, but not edit them.

- Smaller corrections: **Logging level** shows its default, yes/no settings show
  their name once, sizes are in KB and MB everywhere, long entries in the import
  list are shortened, the tray tooltip follows a pause on Windows and macOS, and
  deleting the only permanent clip on a later page goes back one page.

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
