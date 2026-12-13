# winget manifest

`manifests/m/MartinAmbrus/Clipmonger/<version>/` mirrors the folder layout of
[microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs). The 0.5.0
files pass the winget 1.10.0 JSON schemas, and the installer URL resolves.

## Before the first submission: test upgrades on Windows

New releases with the in-place installer must use `UpgradeBehavior: install`.
The installer stops only programs from `C:\Program Files\Clipmonger`, replaces
its files and licenses, and keeps the profile, loaded users' `clipmonger` Run
values and the `ClipmongerHelper` task. It never runs the old uninstaller:
that would remove start-on-login settings and the helper task. Every message
has a silent default; the installer leaves the app stopped after upgrading.

Keep `uninstallPrevious` in the checked-in 0.5.0 manifest. Its URL and hash
still identify the released installer, which refuses an existing directory.
WinGet uses the incoming installer's upgrade behavior, so changing this old
manifest would also change upgrades *to* 0.5.0; it cannot express a policy
only for later versions. Copy the manifest for the next release, set
`UpgradeBehavior: install` there, and update its version, URL and hash to the
newly built installer. Do not replace the published 0.5.0 asset or reuse its
hash. See the [manifest specification](https://github.com/microsoft/winget-pkgs/blob/master/doc/manifest/schema/1.10.0/installer.md#upgradebehavior---the-upgrade-method)
and [WinGet's installer workflow](https://github.com/microsoft/winget-cli/blob/master/src/AppInstallerCLICore/Workflows/InstallFlow.cpp).

Before submission, use disposable Windows VMs:

1. Build the new installer and portable ZIP and run
   `python scripts/check-windows-installer.py <setup.exe> <portable.zip>`.
   Create the new version's manifest and run `winget validate --manifest <folder>`.
2. Test a fresh install interactively and with `/S`, then upgrade the released
   0.5.0 installation both ways while its UI, daemon and CLI are running.
   Keep a profile with saved clips, enable start-on-login and create the helper
   task first. Compare the profile, Run values and task definition before and
   after; check the new version, shortcuts, executable contents and licenses.
3. Run `winget install --manifest <new-version-folder> --silent` over 0.5.0
   and repeat with `--interactive`. Confirm WinGet recognizes an upgrade and
   never launches the old uninstaller. Test the normal `winget upgrade`
   command against a test source containing the new manifest as well.
4. Check an arbitrary non-empty installation directory is refused without
   changes. Force a stop failure and a file-replacement failure, both with
   `/S` as well as interactively: neither may hang; a failed stop must keep
   installed files/settings, and a partial upgrade must ask to run the
   installer again. Correct the failure and retry.
5. Confirm the installer never starts the app elevated. Start it from the
   Start menu as a normal user, and test the next sign-in with start-on-login
   both on and off. Uninstall the upgraded version interactively and with
   `/S`; silent removal must keep the profile, and both must clean up only
   this installation's Run values and helper task.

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
