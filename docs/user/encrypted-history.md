# Encrypted history

Clipmonger can keep your history encrypted on disk. It is off by default.
When it is on, a passphrase protects your clips, permanent clips, pictures,
search data and backups.

## Turning it on

1. Open Settings and go to the **Encryption** tab.
2. Click **Turn on encryption…**, type a passphrase twice and click
   **Turn on**.
3. If your system has a keychain (Windows Credential Manager, macOS
   Keychain, or a Secret Service keyring on Linux), you can tick **Unlock
   automatically with the system keychain**. Clipmonger then opens the
   history at login without asking.

The passphrase opens the history on any computer. The keychain entry only
works on the computer where it was made. If you forget the passphrase and
have no keychain entry for it, the history is lost and nobody can recover it.

Turning encryption on copies and checks every clip before it removes the old
files, so you need free space for a second copy of the history. Copies you
make meanwhile are kept. If it is interrupted, for example by a crash, the
next start finishes or undoes it.

Before it starts, Settings lists what stays readable without the passphrase
and what it will delete (damaged unencrypted copies of the history only).

## Locked history

The history is locked when Clipmonger starts and the keychain cannot open it,
and after you choose **Lock now** in the tray menu or on the **Encryption**
tab. Locking the screen does not lock the history.

While it is locked:

- The popup, Settings and the permanent-clip hotkeys ask for the passphrase.
- New copies are kept in memory only, up to 200 copies or 64 MiB. They are
  saved after you unlock and lost if Clipmonger exits first.
- A wrong passphrase makes the next try wait a little longer. Nothing is ever
  deleted because of a wrong passphrase.

A large history takes a few seconds to unlock.

## Changing the passphrase or turning it off

**Change passphrase…** on the **Encryption** tab needs the current
passphrase. Backups made before the change still open with the old one.

Turning encryption off also needs the passphrase. It writes the history back
unencrypted in the same careful way as turning it on.

## Backups

A backup of an encrypted history is encrypted and needs the passphrase to
restore. See [Backup](backup-and-data.md#backup).

## What stays readable

Encryption protects the history database and the pictures and large clips
next to it. These stay readable by anyone who can read your files:

- `config.toml`, including never-store patterns and program names;
- exports;
- backups made before you turned encryption on (Settings lists them and never
  deletes them);
- older copies of files that a disk, snapshot or earlier backup may keep.

If you delete a profile, also delete the **Clipmonger** entry from your
system keychain.

## Command line

- `clipmonger-cli unlock` reads the passphrase from standard input, one line.
  It is never taken as an argument.
- `clipmonger-cli lock` locks the history.
- `clipmonger-cli encryption status` says whether encryption is on and whether
  the history is locked.

While the history is locked, commands that read or change the history are
refused.

## Going back to an older version

Older versions of Clipmonger refuse to open an encrypted profile. Turn
encryption off before you go back.
