# Settings

This page describes every option in the Settings window, tab by tab, in the
order the tabs appear. It applies to Clipmonger 0.5.0 and later.

## Opening Settings

- Tray or menu bar icon: **Open settings**.
- Popup: **Open settings window** (see [The popup](popup.md)).

## How the window works

- **Filter settings** at the top searches the labels and the internal keys
  of every tab at once. While a filter is typed, the matching settings are
  listed under the name of their tab. Clicking a tab clears the filter.
- Changes are staged. Nothing is saved until you click **Apply**. **Revert**
  drops all staged changes. Both buttons stay at the bottom of the window and
  are enabled only while something is changed.
- The window says: "Apply saves each setting in order and stops at the first
  error." If one value is refused, the settings before it are already saved
  and the rest are not.
- An invalid value is shown in red under its field and is not staged. The
  messages are **Invalid value for this setting**, **Invalid chord for this
  setting**, **Invalid choice for this setting**, **Wrong type for this
  setting** and **Invalid list for this setting**.
- Lists (formats, app names) are typed as comma-separated text, for example
  `keepassxc, 1password`.
- Hotkeys are written as chords: modifiers and one key joined by `+`, for
  example `ctrl+alt+h`. Modifiers are `ctrl` (or `control`), `alt`, `shift`
  and `super` (also `win`, `meta`, `cmd`, `command`). Keys are a letter or
  digit, `F1` to `F24`, `Enter`, `Escape`, `Delete`, `Backspace`, `Tab`,
  `Space`, `Home`, `End`, `PageUp`, `PageDown` and the arrow keys (`up`,
  `down`, `left`, `right`). Case does not matter. On macOS, `alt` is the
  Option key.

### Theme controls

Every tab that lists settings (all tabs except **Databases** and **About and
Help**) starts with two theme controls. They apply at once, without
**Apply**.

| Label | What it does | Default | Range |
|---|---|---|---|
| **Theme** | Colours of the popup and Settings. **High contrast** is dark with text that stands out more. | **Follow the system** in a new profile; an existing profile keeps its theme | **Follow the system**, **Dark**, **Light**, **High contrast** |
| **Font scale** | Text size of the popup and Settings. | 1.0 | 0.8 to 1.6 |

**Follow the system** changes with the system's light or dark setting while
Clipmonger runs. On Linux this needs the desktop's settings portal, which GNOME
and KDE have; without it the theme is dark.

## History

What is captured and how much history is kept.

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Monitor formats** | Clipboard formats Clipmonger stores. Remove one to stop capturing it. | `text/plain;charset=utf-8, text/plain, text/html, text/rtf, image/png, text/uri-list` | Comma-separated list of these format names, at most 32 (a longer list in `config.toml` keeps its first 32) | `text/uri-list` is a file copy/cut list, `image/png` an image. |
| **Monitor maximum bytes** | Largest single clipboard item that is stored in full. A bigger item is kept as a visible stub that says it was too large (see [Data, backup and restore](backup-and-data.md#oversized-items)). | `16777216` (16 MiB) | 1 or more, in bytes | |
| **Monitor minimum length** | Text copies shorter than this many bytes are not stored. `0` stores everything. | `0` | 0 or more | As of 0.5.0, this is applied to clipboard copies on Windows only. |
| **Toggle monitoring with Scroll Lock** | The Scroll Lock key pauses and resumes monitoring. | Off | On or off | Windows only. Hidden on macOS; shown on Linux but has no effect there. |
| **Monitor ignored apps** | Applications whose copies are never stored. Works the same way as **Privacy denylist**; both lists are combined. | Empty | Comma-separated app names | See [Privacy](privacy.md) for how names are matched. |
| **Office picture split programs** | A copy from one of these programs that holds both a picture and visible text, such as cells from Excel or LibreOffice Calc, is stored as two entries: the picture first, the text as the newest entry. Without it such a copy is one text entry. The picture counts against the picture limits like any copied image. | Empty (off) | Comma-separated program names, such as `excel, powerpnt, winword, soffice` | Windows, macOS, X11 and GNOME. The example names are Windows and X11 program names (LibreOffice is `soffice` there); on macOS enter the app name instead, such as `Microsoft Excel` or `LibreOffice`. On GNOME, enter the app's window class (`libreoffice-calc` for LibreOffice Calc) or its program file (`soffice.bin`), with the extension supplied with this version; `soffice` does not match there. Not available on other Wayland desktops, which do not say which program copied. Off in strict privacy mode. |
| **Capture primary selection** | Also records the Linux primary selection (text you select, pasted with the middle mouse button). | Off | On or off | Linux only, without effect on GNOME Wayland. Hidden on macOS. |
| **History maximum items** | How many history entries are kept. When a new entry would exceed it, the oldest unpinned entries are removed. | `750` | 1 or more | Pinned entries and permanent clips are never removed by this limit. |
| **History maximum store bytes** | Total size of stored history. The oldest unpinned entries are removed when it is exceeded. | `536870912` (512 MiB) | 1 or more, in bytes | |
| **History retention days** | Entries not used for this many days are removed, checked at every copy and once an hour. `0` turns the age limit off. | `0` | 0 or more | |
| **History dedupe window** | Intended number of recent entries checked for a duplicate copy. | `100` | 0 or more | As of 0.5.0, the value is saved but not used: Clipmonger always checks the last 100 entries and moves a repeated copy to the top instead of adding a new row. |

**Privacy strict mode** (Privacy tab) halves the three history limits while
it is on.

## Popup

How the popup opens, looks and pastes. For using the popup itself, see
[The popup](popup.md). For the paste options, see
[Paste modes](paste-modes.md).

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Popup hotkey** | Global hotkey that opens the popup. | `ctrl+alt+h` (Ctrl+Option+H on macOS) | A chord | See the notes below the table. |
| **Popup layout** | `sets`: pinned clips on top, the history in clip sets with one open at a time, then the permanent groups as sections, as in ArsClip. `tabs`: permanent groups as tabs, the history in pages (Clipmonger 0.5 and earlier). | **Clip sets** (`sets`) | **Clip sets** (`sets`), **Tabs** (`tabs`) | See [The popup](popup.md). |
| **Clips per history set** | How many clips one clip set holds in the `sets` layout. | `15` | 5 to 45 | |
| **Popup placement** | Where the popup opens. See [Where it appears](popup.md#where-it-appears). | **At the mouse pointer** (`cursor`) | **At the mouse pointer** (`cursor`), **Middle of the screen** (`center`), **Over the window you opened it from** (`program`), **Where you last moved it** (`last`) | The popup is always kept inside the monitor. Where the desktop does not let apps position their windows (most Wayland sessions), the desktop decides. |
| **Open the popup when the pointer rests at a screen edge or corner** | See [Opening the popup](popup.md#opening-the-popup). | **Off** | **Off**, an edge, or a corner | Not in a Wayland session. |
| **How long the pointer must rest there (milliseconds)** | | `500` | 100 to 5000 | As above. |
| **Open the popup when the right mouse button is held** | See [Opening the popup](popup.md#opening-the-popup). | Off | On or off | Windows only. |
| **How long the button must be held (milliseconds)** | | `400` | 200 to 2000 | As above. |
| **Show the clipboard bar at a screen edge** | See [The clipboard bar](popup.md#the-clipboard-bar). | Off | On or off | Not in a Wayland session. |
| **Clips in the clipboard bar (1 to 20)** | How many of the latest clips the bar shows. | `5` | 1 to 20 | As above. |
| **Screen edge of the clipboard bar** | | **Bottom** | **Top**, **Bottom**, **Left**, **Right** | As above. |
| **Screen of the clipboard bar** | The main screen is used while the chosen one is not connected. | **Main screen** | A connected screen | As above. |
| **Opacity of the clipboard bar in percent (30 to 100)** | Lower lets what is behind the bar show through. | `100` | 30 to 100 | On X11 this needs a desktop with a compositor. |
| **Popup preview width** | Width of the entry previews, in characters. | `80` | 1 or more | The popup is never wider than 30% of the monitor's work area. |
| **Popup preview lines** | Number of text lines shown per entry. | `3` | 1 or more | |
| **Dismiss popup on focus loss** | Closes the popup when you click another window. | On | On or off | |
| **Popup key bindings** | The popup's keyboard shortcuts. Click the heading to open the list, **Change…** to press a new key and **Reset** to go back to the built-in one. | Built-in keys | See below | |
| **Middle click on a clip** | What a middle click on a history clip does. | Do nothing | Do nothing, Paste, Paste as plain text, Pin or unpin, Edit, Delete | |
| **Double click on a clip** | What a double click on a history clip does. With anything but **Paste**, a single click pastes after a short pause. | Paste | As above | |
| **Paste method per program** | How the paste is sent to each program: Ctrl+V, Shift+Insert, Ctrl+Shift+V, Type text or Clipboard only. See [Paste modes](paste-modes.md#per-program-paste-methods). | One row: `*` with Ctrl+V | Rows of a program name (or `*`) and a method | In the config file this is `popup.paste_chords`, a JSON list of `{"app": ..., "chord": ...}` where chord is `ctrl+v`, `shift+insert`, `ctrl+shift+v`, `type` or `none`. |
| **Popup paste delivery** | How a picked clip is delivered: `clipboard_restore` writes the clip to the clipboard and presses Ctrl+V (Cmd+V on macOS); `unicode_inject` types the text as keystrokes. | **Through the clipboard** (`clipboard_restore`) | **Through the clipboard** (`clipboard_restore`), **Type the text** (`unicode_inject`) | `unicode_inject` is used on Windows and macOS for plain text only; images, files and text over **Popup unicode limit** still use the clipboard. <!-- TODO verify: whether any Linux backend honours unicode_inject (X11 engine appears to use the clipboard route only) --> |
| **Restore clipboard after paste** | Puts your previous clipboard content back after the paste. It is only restored if nothing else was copied in the meantime. | Off | On or off | |
| **Paste as plain text hotkey** | Global hotkey that pastes what is on the clipboard as plain text, without opening the popup. A file list pastes as its paths, one per line. After a paste by Clipmonger it pastes the text that paste left on the clipboard. Nothing is pasted while capture is paused, when the latest copy was not stored, when it has no text, or when the clipboard was emptied. | Empty (off) | A chord, or empty | Works wherever per-clip hotkeys work: Windows, macOS, X11, GNOME with the Clipmonger extension, and desktops with a shortcut service such as KDE Plasma on Wayland. |
| **Ignore next copy hotkey** | Global hotkey for **Ignore next copy** (see [Privacy](privacy.md#pausing-monitoring)). | Empty (off) | A chord, or empty | As for the plain text hotkey. |
| **Paste one by one hotkey** | Global hotkey that pastes the next clip of the ones you chose with **Paste one by one** (see [The popup](popup.md#several-clips-at-once)). | Empty (off) | A chord, or empty | As for the plain text hotkey. |
| **Between clips pasted together** | What **Paste together** puts between the clips. | New line | New line, Blank line, Space, Tab, Comma, Nothing | |
| **Put the next clip back after deleting the newest** | When you delete the clip that is on the clipboard and it is the newest, the next clip takes its place. Off: the clipboard is emptied. | Off | On or off | |
| **Select what was pasted** | Selects pasted plain text afterwards, up to 2000 characters. See [Paste modes](paste-modes.md#selecting-what-was-pasted) for a warning. | Off | On or off | Not on Wayland, and not in terminals. |
| **Open on the permanent group last used with the program in front** | The popup opens on the permanent group you last pasted from into this program. | Off | On or off | Not on desktops that do not say which program is in front; Settings says so. On GNOME it needs the extension supplied with this version. |
| **Hide the popup from screenshots and screen sharing** | Keeps the popup out of screenshots, screen recordings and screen sharing. Off by default, because it would also hide the popup from anyone watching your screen on purpose, for example in a recording or a remote session. | Off | On or off | Windows and macOS only; not shown on Linux. Never applied inside a Windows remote desktop session, where the popup would otherwise be invisible to you. Takes effect the next time the popup opens. |

**Popup hotkey notes:**

- On Windows, X11 desktops and GNOME with the Clipmonger extension, a new
  hotkey works as soon as you click **Apply**.
- Where the desktop's shortcut service owns the hotkey (for example KDE
  Plasma on Wayland), Settings shows "Your desktop asks you to confirm a new
  shortcut". Approve it in the dialog the desktop shows.
- On Sway, Hyprland and COSMIC apps cannot set global shortcuts. Settings
  shows "This desktop does not let apps set global shortcuts..." with the
  exact command to bind and a **Copy** button. See
  [Getting started on Linux](getting-started-linux.md).
- If another program already holds the hotkey, the popup shows "Popup
  shortcut ... is already in use. Reassign it in Settings."

**Popup key bindings** refuses a key that another action, the search field or
a global hotkey already uses, and says which. In the config file the setting is
`popup.keys`, which maps an action to a chord, for example
`{"paste": "ctrl+j", "dismiss": "ctrl+q"}`. The actions are `paste`,
`paste_into` (paste as plain text), `dismiss`, `remove`, `edit`, `pin`,
`select`, `refresh`, `navigate_up`, `navigate_down`, `page_up`, `page_down`,
`home`, `end`, `row_1` to `row_10` and `group_1` to `group_9`. An entry that
cannot be used keeps its built-in key; the others still apply. The built-in
keys are listed in [The popup](popup.md#keyboard-shortcuts).

## Tray

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Tray icon enabled** | Intended to show or hide the tray icon. | Not set (shown unticked) | On or off | As of 0.5.0, the value is saved but not used: the tray icon is always shown. |

## Startup

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Start on login** | Starts Clipmonger, with the popup hidden, when you log in. | Off | On or off | See below. |

**Start on login** is applied to the operating system when you click
**Apply**:

- Windows: a `clipmonger` entry in the current user's Run key.
- macOS: a login agent, `~/Library/LaunchAgents/com.martinambrus.clipmonger.plist`.
- Linux: `~/.config/autostart/com.martinambrus.clipmonger.desktop` (or under
  `$XDG_CONFIG_HOME`).
- Portable mode (Windows ZIP): not available. The checkbox is disabled and
  Settings says "Starting automatically is unavailable in portable mode."
- Sway and Hyprland do not run login items. Settings shows the command to
  add to the compositor's startup config (Sway: `exec`, Hyprland:
  `exec-once`) with a **Copy** button.

## Privacy

See [Privacy](privacy.md) for what these options protect against.

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Privacy strict mode** | Stores plain text only (copies that offer no plain text are skipped) and halves **History maximum items**, **History maximum store bytes** and **History retention days**. | Off | On or off | |
| **Never store copies matching** | Regular expressions, one per line. A copy whose text matches any of them is not stored. `^` and `$` match the start and end of the whole copy. | Empty | Up to 100 valid regular expressions, each up to 1000 characters | See [Privacy](privacy.md). |
| **Privacy denylist** | Applications whose copies are never stored. Combined with **Monitor ignored apps**. | Empty | Comma-separated app names | Names are matched without regard to case: against the executable on Windows, the window class on X11, the bundle id or app name on macOS, and the app id on GNOME. Other Wayland desktops do not say which program copied, so it cannot apply there; Settings says so. |
| **Skip copies whose type GNOME doesn't report** | Leaves out copies whose formats GNOME does not list, because one could be a password marked as private. Off: Clipmonger asks for the mark by name and stores the copy if there is none, or if the program does not answer (see [Privacy](privacy.md)). | Off | On or off | GNOME with the extension supplied with this version. |
| **Rules per program** | What to leave out from each program: everything, some formats, or copies matching a pattern. The first rule that matches counts. | None | Rows of a program name (or `*`) and what to leave out | See [Privacy](privacy.md#rules-per-program). In the config file this is `[[privacy.rules]]` with `app`, `store`, `skip` (`html`, `rtf`, `image`, `files`) and `ignore_patterns`. |
| **Never let macros start programs** | Refuses every macro that starts a program or opens an address, web searches included. | Off | On or off | See [Macros](macros.md#programs-and-addresses). |
| **Store copies only from listed programs** | Stores nothing from programs without a rule of their own, or whose program is unknown. | Off | On or off | On Wayland desktops other than GNOME nothing is stored with this on. |

## Advanced

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Monitor poll interval** | How often, in milliseconds, the capture loop wakes up. On macOS it is how often the clipboard is checked for changes. | `500` | 1 or more; the daemon uses at least 50 and at most 5000 | |
| **Primary debounce interval** | How long, in milliseconds, a primary selection must stay unchanged before it is stored, so dragging a selection does not store every step. | `500` | 0 or more | Linux only, with **Capture primary selection** on. |
| **Popup unicode limit** | Longest text that **Type the text** types as keystrokes. Longer text is pasted through the clipboard. | `65536` | 1 or more | Windows and macOS. Counted in characters. |
| **Popup delivery dwell** | With **Restore clipboard after paste** on, how long, in milliseconds, the clip stays on the clipboard before the previous content is restored. | `1000` | 0 or more | Windows. Windows and Linux wait at least 100, also for macros; the field shows the time used. |
| **Logging level** | How much the logs record. | **Normal** | **Everything** (`trace`), **Debugging details** (`debug`), **Normal** (`info`), **Warnings and errors** (`warn`), **Errors only** (`error`) | Up to 0.5.0 the value was saved but not used. |

**Reset to defaults** resets one page, or every page with **Reset everything…**.
Clipmonger first lists each setting with its old and new value and asks. No clip
is removed: a history limit that would remove clips keeps its value. Your privacy
lists (never-store patterns, ignore lists and rules per program) are kept unless
you tick **Also reset my privacy lists**.

**Capture primary selection**, **Primary debounce interval** and **Monitor
poll interval** are read when Clipmonger starts. After changing one, quit
Clipmonger (tray, **Quit**) and start it again. While such a change waits,
Settings and the popup show **Restart Clipmonger to apply** with the names of the
settings. The GNOME extension follows **Monitor poll interval** at once.
Everything on the Privacy tab and **Monitor ignored apps** apply to the next copy.

## Permanent Clips

This tab manages permanent clips and their groups. Changes here save
immediately ("Permanent clips save immediately"); **Apply** is not needed.

- A text field with **New group** creates a group.
- The group list selects a group. **Delete group** works only on an empty
  group ("Group still has clips" otherwise).
- **New permanent clip** opens the editor with **Name**, **Group**,
  **Hotkey** and **Text to paste**, and **Save clip** / **Cancel**.
- Selecting a clip opens it in the editor. **Delete permanent clip** asks
  "Delete this permanent clip? This cannot be undone."
- On Sway, Hyprland and COSMIC, **Copy shortcut command** copies the command
  to bind for the selected clip.

Full instructions: [Permanent clips](permanent-clips.md).

## General

| Label | What it does | Default | Valid values | Platform notes |
|---|---|---|---|---|
| **Language** | The language of the popup, Settings, the tray, notifications and `clipmonger-cli`. Changes at once, without a restart. | Follow the system | Follow the system, or a language Clipmonger has texts for | Without texts for the system's language, Clipmonger is in English. To add a language, see [Translating](translating.md). |
| **Fallback language** | Used for texts that the chosen language lacks. What this one lacks too is shown in English. | English | A language Clipmonger has texts for | |
| **Show system notifications** | Shows a notification when recording or saving the clipboard keeps failing, at most once an hour for each. Off also hides the hints to press Ctrl+V yourself. | On | On or off | The failure notifications are for Windows and Linux; macOS has none. |
| **Permanent clip groups** | Older group list kept for compatibility. | Not set | Comma-separated names | Not used as of 0.5.0. Manage groups on the **Permanent Clips** tab. |
| **Check for updates** | Once a day, asks GitHub whether a newer Clipmonger exists and says so at the bottom of the popup, with a **Download** button that opens the release page. Nothing is downloaded or installed. | On | On or off | The first check waits until the popup has shown its notice once. Uses the system `curl` or `wget`; without both, or offline, the check is skipped silently. |

## Encryption

Turns [encrypted history](encrypted-history.md) on and off. These act at
once; **Apply** is not used.

| Control | What it does |
|---|---|
| **Turn on encryption…** | Asks for a passphrase twice and whether the system keychain may unlock the history automatically, lists what stays readable, then encrypts the history. Shows its progress. |
| **Lock now** | Locks the history until you enter the passphrase. Also in the tray menu. |
| **Change passphrase…** | Needs the current passphrase. Backups made before the change still open with the old one. |
| **Turn off encryption…** | Needs the passphrase, then writes the history back unencrypted. |

## Databases

Profile, database and backup actions. These act at once; **Apply** is not used.

| Control | What it does |
|---|---|
| **Profile path** | Shows the folder that holds your history and settings. |
| **Database** | The database file size (with its write log and the folder of large items), the free space inside it, the schema version, and how many clips it holds (and of how many deleted clips a fingerprint is still kept). |
| **Health** | "not checked yet" until you press **Check integrity**, then "OK" or "damaged" with the reason. A damaged database: restore a backup. |
| **Refresh** | Reads the numbers again. |
| **Check integrity** | Runs SQLite's full integrity and foreign-key checks. Can take a few seconds on a large history. |
| **Compact** | Rewrites the database without its free space and shows the size before and after. If the popup is busy reading the history it may report that the database is busy; try again. |
| **Open profile folder** | Opens the profile folder in your file manager. |
| **Purge removed clips** | Forgets the fingerprints of the entries you deleted in the popup. Their content was already erased when you deleted them. |
| **Clear history…** | Asks for confirmation, then deletes every clip in the history. Pinned clips and permanent clips are kept. Shows how many clips were cleared. This cannot be undone. |
| **Backup file path** | Path of the backup file to create or restore. Default: `backup.zip` in the profile folder. |
| **Create backup** | Writes a backup of history, permanent clips and settings to **Backup file path**. On success: "Backup saved:" and the path. |
| **Restore backup** | Replaces history, permanent clips and settings with the backup at **Backup file path**. On success: "Backup restored." |
| **Export** | Writes the history, permanent clips and settings you choose to a file that is not encrypted. **Export settings…** writes the settings alone. |
| **Import** | **Check file** lists what a Clipmonger export, a settings file or ArsClip's data would add or change. Nothing is changed until you click **Import**. |

See [Data, backup and restore](backup-and-data.md) for details.

## Plugins

Install, allow, start, stop and remove [plugins](plugins.md). These act at once;
**Apply** is not used. **Use plugins** switches all of them off and on.

## About and Help

| Item | What it shows |
|---|---|
| **Version** | The installed Clipmonger version. |
| **Send feedback…** | Opens a GitHub issue form in your browser with the Clipmonger version and your system (operating system, and on Linux the desktop and session type) filled in. Nothing else is included and nothing is sent until you submit the form; GitHub issues are public and need a GitHub account. |
| Screen reader note | "Screen reader support: not available in this build. Keyboard operation is fully supported." |
| **Capabilities** | What works on this system, one line each: capture, hotkey, paste and start on login, on Windows and macOS also the tray, with the reason when something is limited. **Copy technical details** copies the full report. |
| **Logs** | The last 100 lines of a log. **Source** picks `audit`, `daemon` or `ui`; **Refresh logs** reloads. |

Use this tab when reporting a problem; see
[Troubleshooting](troubleshooting.md#reporting-a-bug).

## The configuration file

Settings are saved in `config.toml` in the profile folder:

| Install | Path |
|---|---|
| Windows (installer) | `%APPDATA%\clipmonger\config.toml` |
| Windows (portable ZIP) | `config.toml` next to `clipmonger.exe` |
| macOS | `~/Library/Application Support/clipmonger/config.toml` |
| Linux | `~/.local/share/clipmonger/config.toml` (or under `$XDG_DATA_HOME`) |

With `--profile-dir`, it is in that folder instead.

The file is TOML. Each setting is under a section named after the first part
of its key, for example:

```toml
[popup]
hotkey = "ctrl+alt+h"
placement = "cursor"

[history]
max_items = 750

[privacy]
strict = false
denylist = ["keepassxc"]
```

Hand-editing is possible, with these rules:

1. Quit Clipmonger first (tray, **Quit**). The file is read when Clipmonger
   starts and rewritten in full each time you click **Apply**, so edits made
   while it runs are ignored and then overwritten.
2. Comments and formatting are not kept after the next **Apply**. Unknown
   keys are kept.
3. A setting with a wrong value (a typo, a word where a number belongs) uses
   its default; every other setting in the file is kept. In the lists
   `privacy.denylist`, `privacy.ignore_patterns` and `monitor.ignores` only
   the wrong entries are dropped (a single word instead of a list counts as a
   list of one); a number or table in place of the whole list empties it.
   Ignore patterns that are not valid or go past the limit of 100 are dropped
   too, and if the patterns together are too large to use, none of them
   apply. A broken entry in `privacy.rules` is kept in the file and shown in
   Settings; if its `store` value cannot be read, nothing is stored for that
   program. A wrong value for `privacy.strict`, `privacy.only_listed_programs`,
   `privacy.skip_unlisted_types` or `popup.hide_from_capture`, or a wrong
   `[privacy]` or `[popup]` section, turns that protection on; a wrong
   `updates.check` or `[updates]` section turns update checks off. Other
   settings, such as size limits and how long history is kept, fall back to
   their defaults. Settings shows which settings were not valid, and the
   daemon log has a `config.value_invalid` line for each (an entry in
   `popup.paste_chords` with an unknown paste method logs
   `paste.method_invalid`), with the setting's name only, never its value.
4. A file that is not valid TOML, is suddenly empty, or cannot be read is not
   used. Clipmonger then keeps your last readable settings, including the ignore
   list and rules, from the copy in `config.toml.last-good`. Without such a copy
   it stores nothing. The popup and Settings say so and name the file. Once you
   have repaired the file, Clipmonger uses it within a few seconds. If you delete
   it, the default settings apply. Changes in Settings are refused, and the file is left alone, while `config.toml` cannot be
   read, is a link to another file, is not a normal file (for example a
   folder), or cannot be written (because of its permissions, or, mostly on
   Windows, because another program has it open); Settings says which. Make the file readable and writable again, edit the link's
   target by hand, or replace the link with a normal file.
5. Before the first **Apply** replaces a file that did not load cleanly,
   Clipmonger keeps a copy of the original next to it as
   `config.toml.broken-<number>`. Settings shows its name until Clipmonger
   restarts. Copy your settings back from it by hand if you need them.
6. The file bypasses the Settings window's checks. For example, a hand-set
   `0` for `history.max_items` or `history.max_store_bytes` means no limit.
   Settings itself requires at least 1.
7. Do not change `[autostart]` by hand; use **Start on login**, which also
   updates the operating system.

The file also has keys that Settings does not show: `config_version`,
`[windows] helper_auto_elevate` and the theme under `[ui.theme]`.

Settings can also be overridden for one run with environment variables named
`CLIPMONGER_<SECTION>_<KEY>`, for example `CLIPMONGER_POPUP_HOTKEY=ctrl+alt+j`
or `CLIPMONGER_PRIVACY_DENYLIST=keepassxc,1password` (lists are
comma-separated). They exist for `monitor`, `history`, `popup` (except
`keys`, `paste_chords`, `delivery` and `restore_clipboard`), `privacy` and
`autostart.enabled`, and are read by the background service when it starts.
An overridden value is used while Clipmonger runs but is never written to
`config.toml`: **Apply** saves the file's own values. While an override is
set, Settings shows the overridden value, even after you apply a different
one; remove the environment variable and restart to use the saved value.
