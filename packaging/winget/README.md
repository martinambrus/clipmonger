# winget manifest

`manifests/m/MartinAmbrus/Clipmonger/<version>/` mirrors the folder layout of
[microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs). The 0.5.0
files pass the winget 1.10.0 JSON schemas, and the installer URL resolves.

## Before the first submission: test upgrades on Windows

A first install through winget should work. Upgrades are not tested:

- `UpgradeBehavior: uninstallPrevious` makes winget run the old
  `uninstall.exe /S` first. A silent uninstall keeps the profile, but an NSIS
  uninstaller copies itself to a temp folder and exits at once, so winget can
  start the new installer before the old files are gone.
- The installer stops when `C:\Program Files\Clipmonger` already exists, and
  its `MessageBox` calls have no `/SD` default, so in silent mode that box
  can block the install.

On a Windows VM, with 0.4.0 installed, run
`winget install --manifest <folder> --silent`, then repeat with a newer
version to exercise the upgrade path. If it hangs or aborts, fix the installer
first: give every `MessageBox` a `/SD` answer, and in `.onInit` run an
existing `uninstall.exe /S _?=$INSTDIR` with `ExecWait`. That also removes the
"uninstall the old version first" limitation from the README.

## Submitting

1. On Windows: `winget validate --manifest <folder>`, then
   `winget install --manifest <folder>` (needs
   `winget settings --enable LocalManifestFiles` once, as administrator).
2. Fork microsoft/winget-pkgs, add the folder at the same path, and open a
   pull request. Alternatively, `wingetcreate submit <folder>` does the fork
   and the pull request for you.
3. The validation bot installs the package in a sandbox; unsigned
   installers are allowed, but SmartScreen and Defender results are checked.

For each release, copy the folder to the new version, then update
`PackageVersion`, `InstallerUrl`, `InstallerSha256` (upper case, from
`SHA256SUMS`), `DisplayVersion`, `ReleaseDate` and `ReleaseNotesUrl`.
