# Macros

A macro is a permanent clip that does more than paste text. Commands in square
brackets insert the date or another clip, press keys, wait for a copy, change
the clipboard, or start a program. Everything outside the brackets is pasted.

```
Kind regards[ENTER][DATE]
```

This pastes "Kind regards", presses Enter and pastes today's date.

## Create a macro

1. Open Settings, **Permanent Clips** tab, and click the group.
2. Click **New permanent clip** and choose **Macro**.
3. Write the macro. **Insert** lists every command with a short description,
   and **Examples** has macros to start from.
4. Look at **Check**. It names the line and column of anything that will be
   pasted as it is, and says when the macro will not run at all.
5. Click **Test**. It shows the text and the steps, using your current
   history. Nothing is pressed, started or changed. A macro with `[INDEX=$i]`
   is tested with the newest clip.
6. Click **Save clip**.

A bracket that does not start a command is pasted as it is, so `[1]` or
`[see below]` need nothing special.

## Run a macro

- Press its hotkey, as for any permanent clip.
- Pick it in the popup. It types into the window you opened the popup from.
- Choose it in the tray menu, under **Permanent clips**.
- Run `clipmonger-cli --profile-dir <profile> exec-permanent <clip id>`.
- For a macro with `[INDEX=$i]`: right-click a clip in the history and choose
  **Run macro**. The macro then works on that clip.

To stop a running macro, press **Esc** in the popup or choose **Stop macro** in
the tray menu. A macro also stops when another window comes to the front, so it
never types into the wrong one, and on macOS when Clipmonger can no longer see
which window is in front. Only one macro runs at a time.

## Commands

Names can be written in upper or lower case.

### Keys and pauses

| Command | What it does |
|---|---|
| `[TAB]` `[ENTER]` `[SPACE]` `[BACK]` `[DEL]` | Presses that key. `[BACK]` is Backspace. |
| `[LEFT]` `[RIGHT]` `[UP]` `[DOWN]` `[HOME]` `[END]` | Moves the cursor. |
| `[SELECTLEFT]` `[SELECTRIGHT]` | Selects one word to the left or right. |
| `[TAB=3]` | Presses the key three times. Works for the keys above. |
| `[INSERT]` `[SELECTALL]` `[CUT]` `[COPY]` | Presses Insert, selects everything, cuts, or copies without waiting. |
| `[KEY="ACSWHHname"]` | Presses any key. The four digits say whether Alt, Ctrl, Shift and Windows/Super are held (1 = held); then comes the key code: `0D` Enter, `1B` Esc, `30` to `39` digits, `41` to `5A` letters, `70` to `7B` F1 to F12. The rest is only a label. `[KEY="010053CTRL+S"]` presses Ctrl+S. |
| `[WAIT=500]` | Waits, in milliseconds. At most 10 seconds each. |

One macro presses at most 200 keys.

### Text and dates

| Command | What it does |
|---|---|
| `[DATE]` | Today's date, as month/day/year. |
| `[DATE="%Y-%m-%d"]` | The date or time in your own format, with `%` codes or with ArsClip's codes, such as `[DATE="hh:nn"]`. |
| `[CLIPBRD]` | The text on the clipboard when the macro started. |
| `[CLIPBRDCURRENT]` | The text on the clipboard at this point of the macro. |
| `[POPUPITEM=1]` | The text of a history clip. 0 is the newest. |

### Clipboard and history

| Command | What it does |
|---|---|
| `[COPYWAIT]` | Copies the selection and waits up to one second for it. `[COPYWAIT=3000]` waits longer, at most 10 seconds. |
| `[PASTEDEFAULT]` | Pastes the clipboard the way the program takes a paste. |
| `[TOCLIPBOARD=1]` | Puts a history clip on the clipboard. |
| `[CLIPBOARDUPPER]` `[CLIPBOARDLOWER]` `[CLIPBOARDCAPWORDS]` `[CLIPBOARDINVERSE]` | Changes the case of the clipboard text. |
| `[TRIMCLIPBOARD]` | Removes spaces and line breaks around the clipboard text. |
| `[CLIPBOARDFIND="old" REPLACE="new"]` | Replaces text on the clipboard. `\t` is a tab and `\n` a line break. `[CLIPBOARDFINDCASE…]` tells upper and lower case apart. |
| `[CLEAR]` | Empties the clipboard. |
| `[DELETECLIP=0]` | Deletes a history clip. |
| `[MOVECLIP=3 TO=0]` | Moves a history clip to the top. |
| `[INDEX=$i]` | Marks a macro that runs from a history clip's menu. `$i` then stands for that clip, as in `[INDEX=$i][TOCLIPBOARD=$i][PASTEDEFAULT]`. |

The macro's own text does not change what these commands see as the clipboard.
Text that Clipmonger put on the clipboard itself, for example with a permanent
clip, counts like any other copy. If the latest copy was not stored, for example
because it came from a password manager, a macro that needs the clipboard stops
instead of using it.

### Windows

`[WINDOWSEARCH]`, `[WINDOWCONFIG]`, `[WINDOWHISTORY]`, `[WINDOWCLIPBOARD]`,
`[WINDOWPERMANENT]` and `[WINDOWPASTESEL]` open the search, Settings, the
history, the editor of the newest clip, the permanent clips and the selection
of several clips. `[STAYOPEN]` shows the popup again after the macro.

### Programs and addresses

| Command | What it does |
|---|---|
| `[RUN]https://example.org[ENDRUN]` | Opens a web address, an e-mail address (`mailto:`), a file or a folder. |
| `[RUN]calc[ENDRUN]` | Starts a program. It stays open. |
| `[RUN OUTPUT=PASTE]hostname[ENDRUN]` | Pastes what the program prints. |
| `[RUN INPUT=CLIPBOARD OUTPUT=CLIPBOARD]sort[ENDRUN]` | Passes the clipboard through a program. |
| `[RUN]https://www.google.com/search?q=[CLIPBRDCURRENT]` | Searches the web for the copied text. |

Tick **Run in a shell** to use pipes and other shell syntax.

**Clipmonger asks first.** Before a command runs for the first time, a question
shows the whole command. After **Run** it does not ask again on this computer,
until the command, its input, its output or the shell setting changes. Restoring
a backup or importing a file makes it ask again for every command.

**Clip text never becomes part of a command.** It reaches a program only on its
standard input. The one exception is a web address. There you type `http://` or
`https://`, the website and the port yourself, and the copied text may only
follow the first `/`, `?` or `#`. It is encoded, so it can add nothing but data,
and the question names the website that receives it. Such an address cannot use
a shell, `INPUT=` or `OUTPUT=`, and one longer than 8000 bytes is not opened.

**Time and size.** A program whose output the macro waits for is ended after 30
seconds, with everything it started. At most 1 MiB of output is taken. A program
that is only started has no limit and stays open when Clipmonger quits.

To rule programs out, turn on Settings, Privacy tab, **Never let macros start
programs**. It blocks web searches and other addresses too.

## Scripts

A macro can also carry a small JavaScript, for what the commands cannot do. Open
**Script (JavaScript)** in the macro editor. The script runs after the macro
text, and the text may be empty.

```
const text = getClipboard();
paste(text.toUpperCase());
```

| Call | What it does |
|---|---|
| `getClipboard()` | The text on the clipboard at this point. |
| `setClipboard(text)` | Puts text on the clipboard. |
| `getPopupClip(0)` | The text of a history clip. 0 is the newest. |
| `deletePopupClip(0)` | Deletes a history clip. |
| `paste(text)` | Pastes text into the window. |
| `alert(text)` | Shows a message with **OK** and **Stop the macro**. |
| `run(name, input)` | Starts a command the macro text declares. |

**Insert call** and **Script examples** help you start. **Test** shows what the
script would do, without doing it. It also works while the script is off.

A script cannot open files or use the network by itself. To start a command, the
macro text must declare it with a name, and the script starts it by that name:

```
[RUN NAME="sort" OUTPUT=SCRIPT]sort[ENDRUN]
```

```
setClipboard(run("sort", getClipboard()));
```

Clipmonger asks before such a command runs for the first time, as for every
command. The command itself can do anything a program can, and the script chooses
what to send to its input. Be careful with `sh`, `powershell` or `python`: they
run whatever the script gives them.

**Imported scripts are off.** After an import or a restored backup, read the
script and tick **Run this script**.

A script stops after 5 seconds of its own running time (waiting for a program or
for your answer does not count), 200 pastes or 100 started programs. When it
fails, the message names the line and the column.

## Groups that are hotkey only

Tick **Hotkey only (never shown in the popup)** when you create a group to keep
its clips and macros out of the popup and its search. Their hotkeys still work.

## Macros from ArsClip

An import from ArsClip marks its macros as macros. Commands that Clipmonger does
not have are pasted as text, and **Check** lists them. The summary of the import
counts those macros. See [Export and import](backup-and-data.md#export-and-import).

Some things differ from ArsClip:

- A macro that presses one of Clipmonger's own hotkeys is refused, because the
  key would run that hotkey instead of reaching the window.
- A macro stops when a copy does not arrive in time or a clip does not exist,
  instead of going on with old text.
- `[PASTEDEFAULT]` and `[CLIPBRDCURRENT]` ignore text the macro itself pasted.
- Other commands cannot be used inside `[RUN]`.

## What to expect on each system

- **Windows:** a macro cannot type into a window that runs as administrator.
- **macOS:** typing needs the Accessibility permission (System Settings, Privacy
  & Security). Letters are pressed at their place on a US keyboard. Nothing can
  be typed while a password field has the focus. A program that puts itself in
  the background can outlive the 30 seconds.
- **GNOME (Wayland):** needs the Clipmonger extension that comes with this
  version. Log out and in after an update.
- **Wayland desktops:** what was on the clipboard before is not put back after
  the macro.
