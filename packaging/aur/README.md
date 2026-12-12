# AUR package: clipmonger-bin

`clipmonger-bin/` holds the AUR recipe. It repackages the published `.deb`,
so it installs the same files to the same paths (`/opt/clipmonger`, the
desktop entries, the icons and the GNOME Shell extension).

Tested in an `archlinux:latest` container on 2026-12-12: `makepkg` builds,
`pacman -U` installs, `clipmonger-cli` runs, and `.SRCINFO` matches
`makepkg --printsrcinfo`. `namcap` reports one expected error ("ELF files
outside of a valid path ('opt/')"; the Arch guidelines allow `/opt` for
self-contained apps) and "may not be needed" warnings for the window and
input libraries, which the binaries load at run time.

## First submission

1. Create an account on aur.archlinux.org and add an SSH public key to it.
2. `git clone ssh://aur@aur.archlinux.org/clipmonger-bin.git` (an empty
   repository; cloning a name that does not exist yet creates it).
3. Copy `PKGBUILD`, `clipmonger-bin.install` and `.SRCINFO` into it, then
   commit and `git push`.

## Each release

1. Set `pkgver`, reset `pkgrel=1`, and put the new `.deb` checksum from the
   release's `SHA256SUMS` into `sha256sums`.
2. Regenerate `.SRCINFO` with `makepkg --printsrcinfo > .SRCINFO` (on Arch or
   in an `archlinux` container).
3. Commit here, then copy the three files to the AUR repository and push.
