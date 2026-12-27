# The popup

The popup is where you search your clipboard history and paste from it. It
lists your history, most recently used first, and your permanent clips.

## Opening the popup

There are three ways to open it:

- **Hotkey.** Press the popup hotkey in any application. The default is
  **Ctrl+Alt+H** on Windows and Linux, and **Ctrl+Option+H** on macOS. You can
  change it in Settings, Popup tab, **Popup hotkey** (see
  [Settings](settings.md)).
- **Tray icon.** Click the Clipmonger tray icon (the menu bar icon on macOS),
  or choose **Show popup** from its menu. Clicking the icon again while the
  popup is open closes it.
- **Command line.** Run `clipmonger-cli --profile-dir <profile> show-popup`.
  See [Command line](cli.md) for the profile path on your system.

Only the hotkey remembers which window you were in. Use the hotkey when you
want the clip pasted back into a specific window; this matters most for
administrator windows on Windows (see [Paste modes](paste-modes.md)).

On Sway, Hyprland and COSMIC, applications cannot register global shortcuts.
Bind the popup command in the compositor's config instead; Settings, Popup tab
shows the exact command with a **Copy** button. See
[Getting started on Linux](getting-started-linux.md).

If another application already holds the popup hotkey, the popup shows
**Popup shortcut ... is already in use. Reassign it in Settings.**

The popup can also open when the mouse pointer rests at a screen edge or
corner you choose: Settings, Popup tab, **Open the popup when the pointer rests
at a screen edge or corner**. It is off at first. Nothing opens while a mouse
button is held or a full-screen window is in front. An edge shared by two
screens does not count. This does not work in a Wayland session.

On Windows the popup can also open when you hold the right mouse button:
Settings, Popup tab, **Open the popup when the right mouse button is held**. It
is off at first. The popup opens where you pressed the button, and the clip you
choose is pasted into the window there. A short right-click still opens the
normal menu, and dragging with the right button works as before. Holding does
nothing over a window that runs as administrator or while a full-screen window
is in front.
Holding is not used while an administrator window has focus.

## Where it appears

The **Popup placement** setting (Settings, Popup tab) has four values:

| Value | Where the popup opens |
|---|---|
| **At the mouse pointer** (`cursor`, default) | At the mouse pointer, kept inside the monitor the pointer is on. |
| **Middle of the screen** (`center`) | Centred on the monitor the pointer is on. |
| **Over the window you opened it from** (`program`) | Centred over that window, kept inside its monitor. In the middle of the screen when there is no such window, for example when it is minimised. On macOS this needs the Accessibility permission. |
| **Where you last moved it** (`last`) | Where you last dragged the popup, also after a restart. In the middle of the screen until you have moved it once. |

To move the popup, drag its bottom line.

On GNOME the Clipmonger extension places the popup. On other Wayland desktops
the compositor decides where windows go, so the popup may not follow this
setting.

The popup sizes itself to its content each time it opens: wide enough for the
**Popup preview width** (in characters) and tall enough for the list, within
the limits of the monitor.

## Layout

The popup has two layouts. **Popup layout** in Settings, Popup tab, switches
between them.

### Sets (the default)

Modelled on ArsClip. From top to bottom:

1. The search field. It has keyboard focus when the popup opens.
2. Your pinned clips, always on top.
3. The history in **clip sets** of 15 clips: **Clip set (1–15)**, **Clip set
   (16–30)** and so on. One set is open at a time; opening another closes
   the one that was open. **Clips per history set** in Settings changes the
   size (5 to 45).
4. Your permanent clip groups, each a section such as **Work (3)**. Click
   one to open it; at most one is open at a time, and clicking an open
   group closes it.
5. The footer: messages, the status line (for example **25 items**,
   **12 results** or **Monitoring paused**) and the **Open settings window**
   button.

When the popup opens, the newest clip is selected, so **Enter** pastes it.
A search shows its matches in clip sets of their own, with matching
permanent clips first; the pinned clips and groups are hidden meanwhile.

### Tabs

The layout of Clipmonger 0.5 and earlier:

1. The search field.
2. The tabs: **History** and one tab per permanent clip group. Tabs are only
   shown when at least one group exists, and are hidden while you search.
3. Paging buttons.
4. The list.
5. The footer, as above.

## Searching

Type to search. You do not need to click into the search field first.

- The search covers your whole history, not only the rows on screen, and all
  permanent clips in every group.
- Matching is a case-insensitive substring match. "inv" finds "Invoice" and
  "pinvoke".
- For text clips the full text is searched, not only the preview you see.
- For file lists the file names are searched.
- Permanent clips match by name or by the text they paste. They are listed
  before the history matches, shown as **[Group] Name**.
- Images have no text, so they never match a search.

While a search runs the popup shows **Searching…**. If nothing matches it
shows **No matches**. **Backspace** removes the last character; clear the field
to return to the normal list and tabs.

If some stored file lists could not be indexed, the popup shows **File search
may be incomplete; some files may need repair.**

## Paging (tabs layout)

The list loads in pages.

Without a search:

- **Next page** loads the next page of older clips.
- **First page** returns to the newest clips.
- **End of history** appears below the last clip.

During a search:

- **Previous page** and **Next page** move through the results.
- **Page 1 of 3** shows where you are.
- **End of results** appears below the last match.

## Keyboard shortcuts

These are the defaults. Most can be changed with **Popup key bindings** in
Settings, Popup tab.

| Key | Action |
|---|---|
| Any character | Type into the search field |
| Backspace | Delete the last search character |
| Up / Down | Move the selection one row (in the sets layout, headers included) |
| Page Up / Page Down | Sets layout: open the previous / next clip set. Tabs layout: move the selection ten rows |
| Home / End | Select the first / last row |
| Enter | Paste the selected clip (or run the selected permanent clip); on a set or group header, open it |
| The popup hotkey, again | Move the selection down one row (see below) |
| Ctrl+Enter | Paste the selected history clip as plain text |
| Ctrl+1 to Ctrl+9, Ctrl+0 | Paste the first to tenth clip in the list; the key is shown at the end of the row |
| Ctrl+Space | Select or unselect the clip, to act on several (see [Several clips at once](#several-clips-at-once)) |
| Esc | Unselect the selected clips; with none selected, close the popup without pasting |
| Delete | Delete the selected history clip |
| Ctrl+E | Edit the selected history clip |
| Shift+F10, or the Menu key | Open the menu of the selected line (see [The menu by keyboard](#the-menu-by-keyboard)) |
| Ctrl+P | Pin or unpin the selected history clip |
| Alt+1 to Alt+9 | Open permanent group 1 to 9 (a tab in the tabs layout) |
| F5 | Reload the list |

Notes:

- Home, End, the arrow and page keys work on the list even while you are
  typing in the search field.
- While you type in the search field, **Delete** first removes the character
  after the cursor. With nothing after the cursor, it deletes the selected
  clip.
- Holding a key down pastes once, not repeatedly.
- **Ctrl+P**, **Ctrl+E** and **Delete** do nothing on permanent clips. Edit those in
  Settings (see [Permanent clips](permanent-clips.md)).
- On macOS, the shortcuts that use Ctrl use the Control key, not Command, and
  Alt is the Option key: **Control+P**, **Option+1**. Command+C, Command+X and
  Command+V work as usual in the search field.

### Pressing the hotkey again

While the popup shows the history (in the tabs layout, the History tab),
pressing its hotkey again moves the selection down one row instead of
reopening the popup; in the sets layout, past the end of a clip set it opens
the next set. In the sets layout it also steps through an open permanent
group. Hold the
modifier keys (for example Ctrl+Alt), tap the letter to step down the list,
and let go of the modifiers to paste the selected clip, as with Alt-Tab. If
you press and release the whole hotkey quickly, the selection only moves;
press Enter to paste. Holding the hotkey down does not race down the list.

### The menu by keyboard

**Shift+F10** or the **Menu** key opens the menu that a right-click opens: of
the selected history clip, of the selected clips when several are, or of a
permanent group in the sets layout.

- Up and Down move through the entries, and Enter chooses one.
- Right opens **Paste as** or another submenu.
- Left closes a submenu. Esc closes a submenu, then the menu; the popup stays
  open.
- What you type while a menu is open does not reach the search field.

To use another key, change **Open the entry menu** under **Popup key bindings**
in Settings, Popup tab. If you gave Shift+F10 or the Menu key to another action
in an earlier version, that action keeps it.

## Using the mouse

- Hover over a row to highlight it.
- Click a row to paste it.
- Middle click does nothing and double click pastes, until you choose another
  action for them in Settings, Popup tab. If double click does something other
  than paste, a single click pastes after a short pause.
- Ctrl+click and Shift+click select several clips (see
  [Several clips at once](#several-clips-at-once)).
- If a preview is shortened (it ends with "…"), hover over it to see the
  longer text in a tooltip.
- Hover over an image row to see the image enlarged in a tooltip.
- The tooltip of a history row also shows its size, its formats, when it was
  copied and last used, and the program it came from where that is known.
- Right-click a history row for **Pin entry** (or **Unpin entry**),
  **Edit…**, **Make permanent…**, **Show QR code**, **Paste as**, **Rules for
  <program>…** and **Delete entry**. **Rules for <program>…** appears when
  Clipmonger knows where the clip came from, and opens the rule for that
  program in Settings (see [Privacy](privacy.md#rules-per-program)).
  Permanent clips have no right-click menu.
- While a menu is open, a click outside it only closes the menu.
- In the tabs layout, click a tab to switch between **History** and a
  permanent group.
- Click **Open settings window** to open Settings.

### Several clips at once

Select clips with Ctrl+click, a range with Shift+click, or the selected row
with Ctrl+Space. Each selected row shows its number (**#1**, **#2**, ...) in
the order you selected them. Then:

| Action | How |
|---|---|
| Paste them together as one text | Enter, or right-click, **Paste together** |
| Paste them one after the other | Right-click, **Paste one by one**, then press the paste-one-by-one hotkey once for each clip |
| Delete them | Delete, or right-click, **Delete selected**. Clipmonger asks first. |
| Unselect them | Esc |

- **Paste together** puts a new line between the clips. **Between clips pasted
  together** in Settings, Popup tab, offers a blank line, space, tab, comma or
  nothing instead. The joined text is not added to the history. Pictures have
  no text and cannot be pasted together.
- **Paste one by one** needs a hotkey: set **Paste one by one hotkey** in
  Settings, Popup tab. The popup and the tray menu show how many clips are
  left and can cancel. The queue also ends when Clipmonger quits or after ten
  minutes without a paste. On Sway, Hyprland and COSMIC, where applications
  cannot register hotkeys, it is not available yet.
- Permanent clips cannot be selected.

### Paste as

**Paste as** pastes a text clip changed on the way, without editing the
stored clip:

| Choice | What is pasted |
|---|---|
| **Plain text** | The text without formatting (no HTML or RTF). |
| **Trimmed** | The text without spaces and line breaks at the start and end. |
| **UPPERCASE** / **lowercase** | The text in capitals / small letters. |
| **Title Case** | Each word starting with a capital, the rest of the word in small letters. A word that starts with a digit gets no capital (`21st`). |
| **Sentence case** | Small letters, with a capital at the start and after a `.`, `!` or `?` followed by a space or line break (so `e.g.x` and `3.5` are left alone). |
| **One line** | Line breaks, and the spaces around them, become one space; spaces at the start and end are removed. |
| **Without blank lines** | Empty lines (or lines of only spaces) removed. |

It pastes into the same window as Enter would, using the program's paste
method (see [Paste modes](paste-modes.md)). The original clip moves to the top
of history; the changed text is not stored as a new entry. A file list is
treated as its paths, one per line. **Paste as** is greyed out for a picture
without text, while the clip's text is still being looked up, and if it
could not be read. If nothing
is left after the change (for example **Trimmed** on a clip of only spaces),
Clipmonger shows an error instead of pasting.

## What the rows show

- **Text** shows a preview of up to **Popup preview lines** lines and
  **Popup preview width** characters (defaults: 3 lines, 80 characters).
- **Images** show a thumbnail. An image without text shows only the
  thumbnail.
- **File lists** (files you copied or cut in a file manager) show the file
  names, with an icon for a file, a folder or several items.
- **Clips that were too large** to save appear as a row starting with **Too
  large — not saved**, followed by the limit and the formats that were
  offered. Nothing of their content is stored. The limit is **Monitor maximum
  bytes** in Settings, History tab.
- **Clips with a title** show the title.
- **Pinned clips** are kept when the history limits remove old clips. In
  the sets layout they are listed above the clip sets.

## Editing a clip

Press **Ctrl+E** or right-click a history clip and choose **Edit…**. You can
give the clip a title, which the list shows and the search finds, and change
its text. Click **Save** or press Ctrl+Enter.

- Saving a new text removes the clip's other formats, such as HTML. The form
  names them first.
- The old text is erased and cannot be brought back. If a program still has it
  on the clipboard, it can be stored again as a new clip.
- If another clip already has the same text, the two become one.
- Pictures, files and texts over 256 KiB can only get a title.

## Making a clip permanent

Right-click a history clip and choose **Make permanent…**. Pick a group
(type a new name to create one) and a name, then click **Save** or press
Enter. The clip's text is copied into the group as a permanent clip; a file
list is saved as its paths. Clips without text, such as pictures, cannot be
made permanent. Esc or **Cancel** closes the form.

## Deleting clips

Deleting a clip with **Delete** or **Delete entry** removes it from the
popup at once and erases its content. There is no confirmation for a single
clip, and a deleted clip cannot be brought back.

If the deleted clip is still on the clipboard, the clipboard is emptied too.
Something you copied since then stays. With **Put the next clip back after
deleting the newest** on (Settings, Popup tab), the next clip in the history
takes its place instead.

For 7 days, a deleted clip whose content is still
on the clipboard is not saved again when Clipmonger starts; copying it again
saves it as usual. **Purge removed clips** (Settings), `clipmonger-cli
purge-removed` or clearing the history ends this earlier. See
[Backup and data](backup-and-data.md).

## Closing the popup

The popup closes when you:

- press **Esc**,
- paste a clip,
- click the tray icon,
- switch to another window, when **Dismiss popup on focus loss** is on (the
  default; Settings, Popup tab).

On Windows, Alt+Tab from the popup closes it and switches to the most recently
used window, which may not be the window you came from.

## The clipboard bar

A narrow bar at a screen edge can show your latest clips all the time. Turn it
on with **Show the clipboard bar at a screen edge** (Settings, Popup tab).

- Click a clip to paste it into the window you are working in. The bar never
  takes the keyboard from that window.
- **Pause** stops recording, **Resume** starts it again, and **Open** opens the
  popup.
- The bar lies over other windows and does not make them smaller. It stays out
  of the way of full-screen windows, and the popup opens beside it.
- **Hide the popup from screenshots and screen sharing** hides the bar too.

The bar is for Windows, macOS and X11. In a Wayland session a program cannot
place its window at an edge.

## What happens when you paste

1. The popup closes.
2. Clipmonger returns to the window that was active when you pressed the
   hotkey. If you opened the popup from the tray or the command line, it
   pastes into whatever window is in front once the popup has closed.
3. The clip is pasted using the delivery mode from Settings. By default
   Clipmonger puts the clip on the clipboard and presses Ctrl+V for you (Cmd+V
   on macOS, Ctrl+Shift+V in Linux terminals). See
   [Paste modes](paste-modes.md).
4. The clip moves to the top of the history.

A permanent clip is pasted the same way.

If the target window closed or changed, the paste is refused rather than sent
to a different window. The popup shows **Target changed. Pick the destination
again.** or reopens with the reason. If the paste could not be delivered at
all, the popup reopens with **Paste is not available right now** or a more
specific message.

## Messages

| Message | Meaning |
|---|---|
| **Nothing here yet** | The history (or the group) is empty. |
| **Loading history…** | The list is loading. |
| **Monitoring paused** | Clipboard monitoring is paused; new copies are not recorded. See [Privacy](privacy.md). |
| **the next copy will not be stored** | You chose **Ignore next copy**; the next copy will be skipped. See [Privacy](privacy.md). |
| **last copy not stored: …** | Your latest copy was skipped, and why. Shown for ten minutes or until a copy is stored. **Clear clipboard** removes a private or blocked copy from the clipboard. See [Privacy](privacy.md). |
| **Connection lost. Reconnecting.** | The UI lost its connection to the background daemon. |
| **History is getting ready. Refresh to try again.** | The database is still starting. Press F5. |
| **History is unavailable. Refresh to try again.** | The history could not be read. Press F5; see [Troubleshooting](troubleshooting.md). |
