# Data, backup and restore

This page explains where Clipmonger keeps your history and settings, how
history is limited, and how to back it up, export and import it, move it and
delete it.

## The profile folder

Everything Clipmonger stores for you is in one folder, the profile:

| Install | Profile folder |
|---|---|
| Windows (installer) | `%APPDATA%\clipmonger` (usually `C:\Users\<you>\AppData\Roaming\clipmonger`) |
| Windows (portable ZIP) | The folder you extracted the ZIP into, next to `clipmonger.exe` |
| macOS | `~/Library/Application Support/clipmonger` |
| Linux (`.deb`, `.rpm` or per-user install) | `~/.local/share/clipmonger` (`$XDG_DATA_HOME/clipmonger` if that variable is set) |

The portable ZIP is recognised by an empty file named `portable.marker` next
to the programs. When it is present, the profile is that folder.

Settings shows the folder in use on the **Databases** tab, under **Profile
path**.

### What is in it

| Name | Contents |
|---|---|
| `clipstore.sqlite3` | The SQLite database: history entries, small payloads, permanent clips and their groups. |
| `clipstore.sqlite3-wal`, `clipstore.sqlite3-shm` | SQLite working files. They belong to the database; never copy the database without them while Clipmonger runs. |
| `blobs/` | Large payloads (over 256 KiB), such as images, stored as separate files. |
| `config.toml` | Your settings (see [Settings](settings.md#the-configuration-file)). |
| `config.toml.last-good` | A copy of the last readable settings, used while `config.toml` is damaged. |
| `audit.log` | Security events, such as paste refusals. Metadata only. |
| `logs/daemon.log`, `logs/ui.log` | Diagnostic logs. Each is rotated to a `.1` file at 1 MiB. Metadata only, never clip contents. |
| `token`, `rendezvous.json`, `clipmonger.sock`, `*.lock` | Connection details and locks of the running program. `token` is the secret the UI and the CLI use to talk to the background service. |
| `plugins/` | The [plugins](plugins.md) you installed, one folder each. |
| `plugin-approvals` | Which plugins you allowed, and for which contents of their folders. |
| `logs/plugin-<name>.log` | What a plugin printed as errors when it last ran. |
| `ui-window-state.json` | Size and position of the Settings window. |
| `ui-popup-position.json` | Where you last moved the popup. |
| `backup.zip` | Present only if you created a backup at the default path. |

On Unix systems `config.toml` and `token` are readable by your user only.

## Profiles and `--profile-dir`

You can run Clipmonger with a different profile folder, for example to keep
work and personal history apart or to test settings:

```sh
clipmonger --profile-dir ~/clipmonger-work
```

- The UI starts its background service with the same folder. The folder is
  created if it does not exist.
- Each profile has its own history, permanent clips, settings and logs.
- Only one UI and one background service run per profile. Starting the UI
  again for the same profile shows the running UI's popup instead.
- `clipmonger-cli` always needs the folder too:
  `clipmonger-cli --profile-dir ~/clipmonger-work status`. See
  [Command line](cli.md).
- Two profiles that run at the same time both try to register their popup
  hotkey. Give each a different **Popup hotkey**.

## History depth and retention

History is trimmed automatically each time a new entry is stored, and once
an hour (so the age limit also applies while you copy nothing). The oldest
entries go first; the age counts from when an entry was last used. Three limits apply, set on the **History** tab of
Settings:

| Limit | Default |
|---|---|
| **History maximum items** | 750 entries |
| **History maximum store bytes** | 512 MiB |
| **History retention days** | 0 (no age limit) |

- Pinned entries are never removed by these limits.
- Permanent clips are not history and are never removed by them.
- **Privacy strict mode** halves all three limits (375 entries, 256 MiB,
  and half the retention days when an age limit is set).
- Copying something that is already in your recent history moves the
  existing entry to the top instead of adding a second one.

### Deleted entries

Deleting an entry in the popup erases its content at once: its text,
pictures, file names, preview and search words. A deleted entry cannot be
brought back. If it is still on the clipboard, the clipboard is emptied too;
something you copied since then stays. Clearing the history does the same.

Clipmonger keeps only a fingerprint of the entry (a hash, not its content)
for up to 7 days, so that the same content is not saved again when Clipmonger
starts. To forget the fingerprints earlier, use one of these:

- Settings, **Databases**, **Purge removed clips**, or
- `clipmonger-cli --profile-dir <profile> purge-removed`.

Traces that the database keeps internally are removed by rewriting the
database file. Up to 4 MiB this is part of the deletion; a larger database is
rewritten about half a minute after the last deletion, or later while a popup
search is still running. Entries removed by the history limits are deleted
right away, and their traces within a day.

Entries that you deleted with an earlier version are erased the first time a
newer version opens the database. Backups that you made before deleting an
entry still contain it.

## Oversized items

A clipboard item larger than **Monitor maximum bytes** (default 16 MiB) is
not stored. Instead the history gets a stub entry, so the copy is not lost
silently. Its preview reads, for example:

```
Too large — not saved (16 MiB limit): image/png (25165824 B)
```

When the size is not known, the stub says `(size unknown)` instead. On GNOME
this is the usual case, because Clipmonger stops reading a copy as soon as it
passes the limit.

A stub cannot be pasted. To keep larger items, raise **Monitor maximum
bytes** on the History tab of Settings.

## Integrity checks

- Each time the background service starts, it runs SQLite's quick integrity
  check on the database.
- If the check fails, Clipmonger copies the damaged database (with its
  working files) to `clipstore.corrupt-<timestamp>.sqlite3` in the profile
  folder (with a number after the timestamp if that name is taken), logs `startup.store_open_failed` in `logs/daemon.log` and does not
  start the background service. The popup then reports that the connection
  is lost.
- An [encrypted history](encrypted-history.md) that fails the check is not
  copied aside, because every start would add a copy. The files stay as they
  are; restore a backup.
- Backups carry a SHA-256 checksum of the database and of every blob, and a
  restore checks them before anything is replaced.
- The database is opened in SQLite's write-ahead-log mode, so a crash or
  power loss does not leave half-written entries.
- Files left behind by a save, backup or restore that never finished are
  erased the next time Clipmonger starts. The exception is a `.restore-*`
  folder that still holds your previous database: it is kept, because it may
  be the only good copy.

If the database is damaged, recover like this:
<!-- TODO verify: recovery procedure after a failed quick_check (daemon exits; the original file stays in place) has not been tested end to end. -->

1. Quit Clipmonger (tray, **Quit**).
2. Move `clipstore.sqlite3`, `clipstore.sqlite3-wal` and
   `clipstore.sqlite3-shm` out of the profile folder. Keep the
   `clipstore.corrupt-*` copy for a bug report.
3. Start Clipmonger. It creates a new, empty database.
4. If you have a backup, restore it as described below.

## Backup

A backup is one ZIP file. It contains the database (history and permanent
clips), the large payloads from `blobs/`, `config.toml` and a manifest with
checksums. It does not contain logs, the connection token or locks.

1. Open Settings and go to the **Databases** tab.
2. In **Backup file path**, keep the default (`backup.zip` in the profile
   folder) or type another path. Missing folders are created.
3. Click **Create backup**. Settings shows "Backup saved:" and the path. An
   older backup at that path is replaced only once the new one is complete.

A backup of an unencrypted history is not encrypted. On Linux and macOS it is
readable by your user only, until you copy it elsewhere. A backup of an
[encrypted history](encrypted-history.md) is encrypted, and restoring it
needs the passphrase it was made with.

The backup is taken from the running database, so you do not need to quit
Clipmonger. A backup in the profile folder is lost if you delete the
profile, so copy it somewhere else for safekeeping.

`clipmonger-cli` has no backup or restore command; use Settings. To move only
some of your data, or to add it to what another computer already has, use
[export and import](#export-and-import) instead.

## Restore

A restore replaces your current history, permanent clips and settings with
the contents of the backup. It cannot be undone, so create a backup of the
current state first if you may want it back.

1. Open Settings and go to the **Databases** tab.
2. Type the path of the backup file in **Backup file path**.
3. Click **Restore backup**. The window is disabled while the restore runs.
4. Settings shows "Backup restored."

Before replacing anything, Clipmonger checks the archive: unsafe file
names, entries over 1 GiB or archives over 4 GiB in total, checksum
mismatches and a database that fails the integrity check are refused. A
refused backup leaves your current data unchanged. If the backup contains
readable settings and your current `config.toml` is a link to another file,
or cannot be written, it is not replaced: the restore is refused instead.

A backup is created even while `config.toml` has a setting that is not
valid; the file is stored exactly as it is. When such a backup is restored,
its settings are treated the same way as at startup: settings that are not
valid fall back to safe values, and Settings names them (see
[the configuration file](settings.md#the-configuration-file)). If the
backup's settings file cannot be read at all, for example because it is not
valid TOML, your clips are still restored, your current settings are kept,
and Settings shows "The backup's settings file could not be read, so your
current settings were kept."

After a restore, the history limits of the restored settings apply at once:
entries over **History maximum items** or the other history limits are
removed right away,
not at the next hourly check.

The restored settings include **Start on login**, which Clipmonger applies
to the operating system again. If that fails, the restore still succeeds
and Settings shows one of:

- "Starting automatically could not be applied and may have changed."
- "Starting automatically is unavailable."
- "Starting automatically is unavailable in portable mode."
- "Starting automatically may not have been applied."

Check **Start on login** on the Startup tab afterwards.

## Export and import

A backup replaces everything when you restore it. An export holds only what you
choose, and an import **adds** it to what is already there.

### Export

1. Open Settings and go to the **Databases** tab, section **Export**.
2. Choose what to export: **History**, **Permanent clips** (all groups or the
   ones you pick) and **Settings**.
3. **Include the program each clip came from** is off by default, so the file
   does not say which programs you use.
4. Check **Export file path** and click **Export**. An existing file is replaced
   only after you confirm it. **Cancel** stops a long export and leaves no file.

**The file is not encrypted: anyone who gets it can read everything in it.** On
Linux and macOS it is readable by your user only, until you copy it elsewhere.

To share one group of permanent clips, right-click the group in the popup, or
select it on the **Permanent Clips** tab, and choose **Export this group…**.

**Export settings…** writes only the settings, as a readable `.toml` file.
Settings that belong to one computer, such as **Start on login**, and those of
plugins are left out.

Clips whose content was never stored (the "Too large" entries) are not
exported.

### Import

1. In the **Import** section, type the path of an export, of a settings file
   (`.toml`), or of ArsClip's folder or database (see below).
2. Click **Check file**. Nothing is changed yet. Clipmonger lists what the
   import would do: how many clips are new or already there, what is refused and
   why, new groups, and every hotkey that would work afterwards.
3. If the file holds settings, tick **Also import the settings** to apply them
   too. Each change is listed with its old and new value, a list such as your
   rules with every entry that is added or removed. Changes that weaken your
   privacy settings are marked. If a new limit would remove clips, the list says
   how many. A file with a value too long to show in full is not applied.
4. Click **Import**. If it fails or you cancel it, no clip is imported. Settings
   that were already applied stay, and Clipmonger says so. If your settings
   changed after the check, nothing is applied and you are asked to check again.

What an import does with your clips:

- A clip you already have is skipped. Imported clips never become the newest
  entry, so the next paste still uses your last copy.
- A clip you deleted in the last 7 days stays deleted. Cleared history and
  deleted permanent clips are not remembered, so an import brings them back.
- Your privacy settings apply to the imported history: never-store patterns
  always, and the ignore list and the rules per program when the file says which
  program a clip came from. Permanent clips are not checked, just like the ones
  you create yourself.
- The history limits apply. When there is not enough room, the newest clips of
  the file are taken and none of yours are removed. To import more, raise
  **History maximum items** (or the other history limits) first.
- A permanent clip with the same name but other text is added as "Name (2)".
- A hotkey is left out if it is already in use, or if it would take over a key
  you type or paste with, such as a single letter or Ctrl+V.

- A macro's script comes along but is off. Read it, then tick **Run this
  script** in the macro editor. Restoring a backup turns scripts off too.

A damaged or unsafe file is refused as a whole.

### Import from ArsClip

Give the path of ArsClip's program folder, of a ZIP file of that folder, or of
one of its `clips*.dat` databases. Clipmonger only reads the files. It imports
text clips from the history and the permanent groups; the summary counts what it
leaves out. ArsClip's macros become [macros](macros.md). Quit ArsClip first, so that its latest clips are in the file.

### From the command line

`clipmonger-cli export` and `import` do the same, and can also write and read
one clip per line as JSON (`.jsonl`) for scripts. See
[Command line](cli.md#export-and-import).

## Moving history to a new computer

1. On the old computer, create a backup (see [Backup](#backup)) and copy the
   ZIP file to the new computer.
2. On the new computer, install Clipmonger and start it once (see
   [Windows](getting-started-windows.md), [macOS](getting-started-macos.md)
   or [Linux](getting-started-linux.md)).
3. Restore the backup (see [Restore](#restore)).
4. Check the settings that depend on the system: **Popup hotkey**, **Start
   on login** and the app names in **Privacy denylist** and **Monitor
   ignored apps**, which differ between operating systems.

<!-- TODO verify: copying the whole profile folder while Clipmonger is stopped likely also works, but it is untested and would carry over token/rendezvous files. -->

## Deleting all data

Quit Clipmonger first (tray, **Quit**), so nothing writes to the folder
while you delete it.

If you used [encrypted history](encrypted-history.md) with the system
keychain, also delete the **Clipmonger** entry from the keychain (Credential
Manager on Windows, Keychain Access on macOS, your desktop's password manager
on Linux). Deleting the profile does not remove it.

- **Windows (installer):** uninstall Clipmonger in Settings, Apps, and tick
  **Delete my default Clipmonger profile and everything inside it**. Or
  delete `%APPDATA%\clipmonger` by hand.
- **Windows (portable):** delete the folder you extracted.
- **macOS:** run

  ```sh
  /Applications/Clipmonger.app/Contents/MacOS/clipmonger-cli \
    --profile-dir ~/Library/Application\ Support/clipmonger \
    uninstall --delete-history
  ```

  This stops Clipmonger, removes its login agent and deletes the profile.
  It refuses to delete a folder that does not look like a Clipmonger
  profile. Then drag Clipmonger to the Trash.
- **Linux:** remove the program (`sudo apt remove clipmonger`,
  `sudo dnf remove clipmonger`, or
  `sh ~/.local/opt/clipmonger/install.sh --uninstall`), then delete
  `~/.local/share/clipmonger`. The per-user uninstall also removes the
  login entry. With the `.deb` or `.rpm`, turn off **Start on login** before
  removing the package, or delete
  `~/.config/autostart/com.martinambrus.clipmonger.desktop` afterwards.

To clear only some history and keep the program, delete entries in the
popup. See also [Privacy](privacy.md).
