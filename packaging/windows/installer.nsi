Unicode true
!include "MUI2.nsh"
!include "nsDialogs.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "WordFunc.nsh"

Var ProfileSnapshot
Var ProfilePath
Var ProfileCheckbox
Var ProfileSelected
Var UpgradeMode
Var InstallChanged

!ifndef INPUT_DIR
  !error "INPUT_DIR is required"
!endif
!ifndef OUTPUT_FILE
  !error "OUTPUT_FILE is required"
!endif
Name "Clipmonger"
OutFile "${OUTPUT_FILE}"
InstallDir "$PROGRAMFILES64\Clipmonger"
RequestExecutionLevel admin
ShowInstDetails show
ShowUninstDetails show
!ifndef APP_VERSION
  !error "APP_VERSION is required (scripts/build-windows-installer.py passes it)"
!endif
!define MUI_ICON "clipmonger.ico"
!define MUI_UNICON "clipmonger.ico"

!define MUI_WELCOMEPAGE_TEXT "This wizard installs Clipmonger or upgrades the existing installation in place.$\r$\n$\r$\nYour profile and start-on-login settings are kept during an upgrade.$\r$\n$\r$\nSetup closes Clipmonger if it is running."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TEXT "Clipmonger is installed. It will start at your next sign-in if start-on-login is enabled. You can also start it from the Start menu.$\r$\n$\r$\nClick Finish to close this wizard."
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_WELCOME
!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.ProfileNotice un.ProfileLeave
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  SetRegView 64
  SetShellVarContext all
  StrCpy $INSTDIR "$PROGRAMFILES64\Clipmonger"
  IfFileExists "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe" 0 +3
    MessageBox MB_ICONSTOP "A previous recovery executable remains at $PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe. Resolve it before installing." /SD IDOK
    Abort
  StrCpy $UpgradeMode 0
  StrCpy $InstallChanged 0
  IfFileExists "$INSTDIR\*.*" 0 init_done
  IfFileExists "$INSTDIR\uninstall.exe" 0 check_empty
  IfFileExists "$INSTDIR\uninstall.exe\*.*" check_empty 0
  # Matching registration also identifies a damaged install missing its UI.
  # Without it, require both file markers; a different registration is unsafe.
  ClearErrors
  ReadRegStr $0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "UninstallString"
  ${IfNot} ${Errors}
  ${AndIf} $0 != ""
    ${If} $0 != '"$INSTDIR\uninstall.exe"'
    ${AndIf} $0 != "$INSTDIR\uninstall.exe"
      MessageBox MB_ICONSTOP "The Clipmonger uninstall registration points elsewhere. $INSTDIR cannot be upgraded. If it is a damaged Clipmonger installation, run uninstall.exe in it or remove the folder." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
    StrCpy $UpgradeMode 1
    Goto init_done
  ${EndIf}
  IfFileExists "$INSTDIR\clipmonger.exe" 0 check_empty
  IfFileExists "$INSTDIR\clipmonger.exe\*.*" check_empty 0
  StrCpy $UpgradeMode 1
  Goto init_done
check_empty:
  # Empty directories are safe for a fresh install; other contents need the
  # file markers or the uninstaller plus matching registration checked above.
  ClearErrors
  FindFirst $0 $1 "$INSTDIR\*.*"
  ${DoUntil} ${Errors}
    ${If} $1 != "."
    ${AndIf} $1 != ".."
      FindClose $0
      MessageBox MB_ICONSTOP "$INSTDIR contains files that do not identify a Clipmonger installation. If it is a damaged Clipmonger installation, run uninstall.exe in it or remove the folder." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
    FindNext $0 $1
  ${Loop}
  FindClose $0
init_done:
  ${If} $UpgradeMode == 1
    ClearErrors
    ReadRegStr $0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "DisplayVersion"
    ${IfNot} ${Errors}
    ${AndIf} $0 != ""
      # 1 means the first version is the newer one.
      ${VersionCompare} "$0" "${APP_VERSION}" $1
      ${If} $1 == 1
        # A silent install continues: a package manager may downgrade on purpose.
        MessageBox MB_ICONQUESTION|MB_YESNO|MB_DEFBUTTON2 "Clipmonger $0 is installed, which is newer than version ${APP_VERSION} in this installer.$\r$\n$\r$\nReplace it with the older version?" /SD IDYES IDYES +2
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ClearErrors
FunctionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext all
  StrCpy $INSTDIR "$PROGRAMFILES64\Clipmonger"

FunctionEnd

Function un.ProfileNotice
  SetOverwrite try
  StrCpy $ProfileSelected 0
  StrCpy $ProfileSnapshot ""
  StrCpy $ProfilePath ""
  ClearErrors
  SetOutPath "$INSTDIR"
  File /oname=cleanup.ps1 "cleanup.ps1"
  File /oname=profile-removal.cs "profile-removal.cs"
  ${IfNot} ${Errors}
    nsExec::ExecToStack '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\cleanup.ps1" -InstallDir "$INSTDIR" -Mode ProfileInfo'
    Pop $0
    Pop $1
    ${If} $0 == 0
      # The helper emits only a bounded base64 path, SID and hexadecimal IDs.
      # Validate every character before putting this value in a command line.
      StrCpy $2 0
      StrCpy $3 ""
      ${Do}
        StrCpy $4 $1 1 $2
        ${If} $4 == ""
          ${ExitDo}
        ${EndIf}
        StrCpy $5 0
        ${Do}
          StrCpy $6 "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=:-" 1 $5
          ${If} $6 == ""
            StrCpy $3 "invalid"
            ${ExitDo}
          ${EndIf}
          ${If} $6 == $4
            ${ExitDo}
          ${EndIf}
          IntOp $5 $5 + 1
        ${Loop}
        IntOp $2 $2 + 1
      ${Loop}
      ${If} $3 == ""
        StrCpy $ProfileSnapshot $1
        StrCpy $2 0
        ${Do}
          StrCpy $3 $1 1 $2
          ${If} $3 == ":"
            ${ExitDo}
          ${EndIf}
          ${If} $3 == ""
            StrCpy $ProfileSnapshot ""
            ${ExitDo}
          ${EndIf}
          IntOp $2 $2 + 1
        ${Loop}
        ${If} $ProfileSnapshot != ""
          StrCpy $2 $1 $2
          System::Call 'crypt32::CryptStringToBinaryW(w r2, i 0, i 1, p 0, *i .r3, p 0, p 0) i .r4'
          ${If} $4 == 1
            IntOp $5 $3 + 2
            System::Alloc $5
            Pop $5
            System::Call 'kernel32::RtlZeroMemory(p r5, p r3)'
            System::Call 'crypt32::CryptStringToBinaryW(w r2, i 0, i 1, p r5, *i r3, p 0, p 0) i .r4'
            ${If} $4 == 1
              IntOp $6 $5 + $3
              System::Call '*$6(&i2 0)'
              System::Call '*$5(&w${NSIS_MAX_STRLEN} .r6)'
              StrCpy $ProfilePath $6
            ${Else}
              StrCpy $ProfileSnapshot ""
            ${EndIf}
            System::Free $5
          ${Else}
            StrCpy $ProfileSnapshot ""
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "Default profile" "Choose whether to remove your default profile."
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateCheckbox} 0 0 100% 24u "Delete my default Clipmonger profile and everything inside it"
  Pop $ProfileCheckbox
  ${If} $ProfileSnapshot == ""
    EnableWindow $ProfileCheckbox 0
    ${NSD_CreateLabel} 0 32u 100% 46u "The default profile could not be verified. Profile data will be kept."
  ${Else}
    ${NSD_CreateLabel} 0 32u 100% 64u "$ProfilePath"
  ${EndIf}
  Pop $0
  nsDialogs::Show
FunctionEnd

Function un.ProfileLeave
  ${NSD_GetState} $ProfileCheckbox $0
  ${If} $0 == ${BST_CHECKED}
    MessageBox MB_ICONEXCLAMATION|MB_YESNO|MB_DEFBUTTON2 "Delete this folder and everything inside it?$\r$\n$\r$\n$ProfilePath" /SD IDNO IDYES +2
    Abort
    StrCpy $ProfileSelected 1
  ${EndIf}
FunctionEnd

!macro CheckInstall
  ${If} ${Errors}
    ${If} $InstallChanged == 0
      MessageBox MB_ICONSTOP "Installation did not start. No installed files or settings were changed. Correct the problem and run this installer again." /SD IDOK
    ${ElseIf} $UpgradeMode == 0
      MessageBox MB_ICONSTOP "Installation did not finish. Remove this partial installation by running uninstall.exe in $INSTDIR if it exists, or by deleting the folder. Correct the access or disk-space problem and run this installer again." /SD IDOK
    ${Else}
      MessageBox MB_ICONSTOP "Installation did not finish. Some installed files may have changed. Correct any access or disk-space problem and run this installer again." /SD IDOK
    ${EndIf}
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

!macro ProbeInstalledExe FileName
  # Opening an existing image for append detects locks without changing bytes.
  # Skip missing files so a repair does not create empty executables here.
  ${If} ${FileExists} "$INSTDIR\${FileName}"
    ClearErrors
    FileOpen $0 "$INSTDIR\${FileName}" a
    ${If} ${Errors}
      MessageBox MB_ICONSTOP "$INSTDIR\${FileName} could not be opened for writing. Close programs using it and run this installer again. No installed files or settings were changed." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
    FileClose $0
  ${EndIf}
!macroend

Section "Install"
  SetRegView 64
  # Failed writes must reach our checked error path without a native retry dialog.
  SetOverwrite try
  # Never recursively remove a license junction or symlink: its target may
  # belong to another folder. Check before extracting even the stop helper.
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\licenses") i .r0 ?e'
  Pop $1
  ${If} $0 != -1
    IntOp $0 $0 & 0x400
    ${If} $0 != 0
      MessageBox MB_ICONSTOP "$INSTDIR\licenses is a junction or symbolic link. Remove the link and run this installer again. No installed files or settings were changed." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${ElseIf} $1 != 2
  ${AndIf} $1 != 3
    # Only a missing path is safe to skip; an unreadable path may be a link.
    MessageBox MB_ICONSTOP "$INSTDIR\licenses could not be checked for junctions or symbolic links. Correct access and run this installer again. No installed files or settings were changed." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  ${If} $UpgradeMode == 1
    # The installed helper may remove autostart settings. Run this version
    # under a separate name in Program Files, whose ACL protects the script
    # from unelevated replacement; the user's TEMP may be user-writable.
    ClearErrors
    SetOutPath "$INSTDIR"
    !insertmacro CheckInstall
    File /oname=upgrade-stop.ps1 "cleanup.ps1"
    ${If} ${Errors}
      # Failed extraction may leave a partial helper; remove it before abort.
      Delete "$INSTDIR\upgrade-stop.ps1"
      SetErrors
      !insertmacro CheckInstall
    ${EndIf}
    StrCpy $0 -1
    ClearErrors
    ExecWait '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\upgrade-stop.ps1" -InstallDir "$INSTDIR" -Mode StopInstalled' $0
    StrCpy $1 0
    ${If} ${Errors}
    ${OrIf} $0 != 0
      StrCpy $1 1
    ${EndIf}
    # Remove the helper on success and on launch/stop failure alike.
    ClearErrors
    Delete "$INSTDIR\upgrade-stop.ps1"
    !insertmacro CheckInstall
    ${If} $1 == 1
      MessageBox MB_ICONSTOP "Clipmonger could not be closed. Close Clipmonger for all signed-in users, then run this installer again. No installed files were changed." /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}
  ClearErrors
  SetOutPath "$INSTDIR"
  !insertmacro CheckInstall
  !insertmacro ProbeInstalledExe "clipmonger.exe"
  !insertmacro ProbeInstalledExe "clipmonger-daemon.exe"
  !insertmacro ProbeInstalledExe "clipmonger-cli.exe"
  # From here a failed operation may have changed part of the installation.
  StrCpy $InstallChanged 1
  ${If} $UpgradeMode == 0
    # Keep a way to remove a fresh install if extracting an image fails.
    WriteUninstaller "$INSTDIR\uninstall.exe"
    !insertmacro CheckInstall
  ${EndIf}
  # During upgrades replace the images first: a late lock must not first
  # remove licenses or replace the working uninstaller.
  File "${INPUT_DIR}/clipmonger.exe"
  !insertmacro CheckInstall
  File "${INPUT_DIR}/clipmonger-daemon.exe"
  !insertmacro CheckInstall
  File "${INPUT_DIR}/clipmonger-cli.exe"
  !insertmacro CheckInstall
  ${If} $UpgradeMode == 1
  ${AndIf} ${FileExists} "$INSTDIR\licenses\*.*"
    # License names change between versions; do not retain obsolete notices.
    RMDir /r "$INSTDIR\licenses"
    !insertmacro CheckInstall
  ${EndIf}
  ${If} $UpgradeMode == 1
    WriteUninstaller "$INSTDIR\uninstall.exe"
    !insertmacro CheckInstall
  ${EndIf}
  File /oname=cleanup.ps1 "cleanup.ps1"
  !insertmacro CheckInstall
  File /oname=profile-removal.cs "profile-removal.cs"
  !insertmacro CheckInstall
  SetOutPath "$INSTDIR\licenses"
  !insertmacro CheckInstall
  File /r "${INPUT_DIR}/licenses/*"
  !insertmacro CheckInstall
  SetOutPath "$INSTDIR"
  !insertmacro CheckInstall
  CreateDirectory "$SMPROGRAMS\Clipmonger"
  !insertmacro CheckInstall
  CreateShortcut "$SMPROGRAMS\Clipmonger\Clipmonger.lnk" "$INSTDIR\clipmonger.exe" "" "$INSTDIR\clipmonger.exe" 0
  !insertmacro CheckInstall
  CreateShortcut "$SMPROGRAMS\Clipmonger\Uninstall.lnk" "$INSTDIR\uninstall.exe"
  !insertmacro CheckInstall
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "DisplayName" "Clipmonger"
  !insertmacro CheckInstall
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "DisplayIcon" '"$INSTDIR\clipmonger.exe",0'
  !insertmacro CheckInstall
  # SHCNE_ASSOCCHANGED: an upgrade would otherwise keep the shell's cached icon.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "UninstallString" '"$INSTDIR\uninstall.exe"'
  !insertmacro CheckInstall
  # Shown in Settings > Apps and Programs and Features.
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "DisplayVersion" "${APP_VERSION}"
  !insertmacro CheckInstall
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "Publisher" "Martin Ambrus"
  !insertmacro CheckInstall
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "URLInfoAbout" "https://github.com/martinambrus/clipmonger"
  !insertmacro CheckInstall
  # Report the installed files' size in KB and avoid offering unsupported
  # Modify and Repair actions in Windows' installed-app list.
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  !insertmacro CheckInstall
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "EstimatedSize" $0
  !insertmacro CheckInstall
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "NoModify" 1
  !insertmacro CheckInstall
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "NoRepair" 1
  !insertmacro CheckInstall
SectionEnd

Section "Uninstall"
  SetOverwrite try
  SetRegView 64
  ClearErrors
  SetOutPath "$INSTDIR"
  File /oname=cleanup.ps1 "cleanup.ps1"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "The cleanup helper could not be restored. The uninstaller and registration were kept; retry after correcting access or disk space." /SD IDOK
    Abort
  ${EndIf}
  File /oname=profile-removal.cs "profile-removal.cs"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "The profile helper could not be restored. The uninstaller and registration were kept." /SD IDOK
    Abort
  ${EndIf}
  StrCpy $0 -1
  ClearErrors
  ExecWait '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\cleanup.ps1" -InstallDir "$INSTDIR"' $0
  ${If} ${Errors}
  ${OrIf} $0 != 0
    MessageBox MB_ICONSTOP "Cleanup could not establish ownership or stop installed processes. No program files were removed." /SD IDOK
    Abort
  ${EndIf}
  ${IfNot} ${Silent}
  ${AndIf} $ProfileSelected == 1
    StrCpy $0 -1
    ClearErrors
    ExecWait '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\cleanup.ps1" -InstallDir "$INSTDIR" -Mode ProfileDelete -Expected "$ProfileSnapshot"' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
      MessageBox MB_ICONSTOP "Profile removal failed. Some profile contents may already have been removed. The uninstaller and registration were kept." /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
  ClearErrors
  Delete "$INSTDIR\clipmonger.exe"
  Delete "$INSTDIR\clipmonger-daemon.exe"
  Delete "$INSTDIR\clipmonger-cli.exe"
  Delete "$INSTDIR\licenses\fonts\Hack-Regular.txt"
  Delete "$INSTDIR\licenses\fonts\OFL.txt"
  Delete "$INSTDIR\licenses\fonts\README.md"
  Delete "$INSTDIR\licenses\fonts\UFL.txt"
  Delete "$INSTDIR\licenses\fonts\egui-icons.txt"
  Delete "$INSTDIR\licenses\fonts\emoji-icon-font-mit-license.txt"
  Delete "$INSTDIR\licenses\native\OPENSSL.txt"
  Delete "$INSTDIR\licenses\native\SQLCIPHER.txt"
  Delete "$INSTDIR\licenses\rust-upstream\016fcc02048817d628b04b140c54db290fd9d29a5e8a55b77871194e810716ac.txt"
  Delete "$INSTDIR\licenses\rust-upstream\23f18e03dc49df91622fe2a76176497404e46ced8a715d9d2b67a7446571cca3.txt"
  Delete "$INSTDIR\licenses\rust-upstream\2a2826f6acf46fa650730cf42cbb22a642be33a7ef119c9c4f4bf6daf3bef48e.txt"
  Delete "$INSTDIR\licenses\rust-upstream\508a77d2e7b51d98adeed32648ad124b7b30241a8e70b2e72c99f92d8e5874d1.txt"
  Delete "$INSTDIR\licenses\rust-upstream\5b19674a1db628a475850a131956ed49521b744e3dda8f5a94141f9aba681219.txt"
  Delete "$INSTDIR\licenses\rust-upstream\8f196cb13afd271f5e267fd29543fc454596382ad580e7592709492843996ac8.txt"
  Delete "$INSTDIR\licenses\rust-upstream\95ca92f5f8ea5231f1580b3a2a799e8260af3114b900e1def5355a7f44bcf60c.txt"
  Delete "$INSTDIR\licenses\rust-upstream\976ad3d07927343ab99b31510625acba89eac8e0e517c712925620ddeda91b70.txt"
  Delete "$INSTDIR\licenses\rust-upstream\9eff396a99bafd208e7126602420d6864f6066c08b84485a5b032320a9c01997.txt"
  Delete "$INSTDIR\licenses\rust-upstream\README.md"
  Delete "$INSTDIR\licenses\rust-upstream\ad89cf5f9a0ca133418eae187ae954f2805fd3261aa00716642ed93fc7f3892d.txt"
  Delete "$INSTDIR\licenses\rust-upstream\apache-2.0.txt"
  Delete "$INSTDIR\licenses\rust-upstream\apache-source.json"
  Delete "$INSTDIR\licenses\rust-upstream\b47fb719a40d9ef9c8e3be525c41ce129c46d613cfc96a91bddd7c19dcebf7a1.txt"
  Delete "$INSTDIR\licenses\rust-upstream\c2cfccb812fe482101a8f04597dfc5a9991a6b2748266c47ac91b6a5aae15383.txt"
  Delete "$INSTDIR\licenses\rust-upstream\c8167fdeeed46d3f244d3f85c5bf998ce889343691c32be2c61a8bc4b5c08333.txt"
  Delete "$INSTDIR\licenses\rust-upstream\c9bff75738922193e67fa726fa225535870d2aa1059f91452c411736284ad566.txt"
  Delete "$INSTDIR\licenses\rust-upstream\d09216dc1ea5f273997667935a8d6514d80f00b89fb6954ecc3a43e0a6e360de.txt"
  Delete "$INSTDIR\licenses\rust-upstream\e353f37b12aefbb9f9b29490e837cfee05d9bda70804b3562839a3285c1df1e5.txt"
  Delete "$INSTDIR\licenses\rust-upstream\eb227437252b2a7a9c1fc342c93ade1f3d7ce38cc6dd754f613db07d53ceff0b.txt"
  Delete "$INSTDIR\licenses\rust-upstream\fe56c030c2d8c3404a37fe711cebb27ebea13d0aacf7e3524db4198335ad8cd1.txt"
  Delete "$INSTDIR\licenses\rust-upstream\sources.json"
  Delete "$INSTDIR\licenses\wayland\LGPL-2.1.txt"
  Delete "$INSTDIR\licenses\wayland\README.md"
  Delete "$INSTDIR\licenses\RUST-NOTICES.txt"
  IfFileExists "$INSTDIR\licenses\rust-upstream\*.*" 0 +2
  RMDir "$INSTDIR\licenses\rust-upstream"
  IfFileExists "$INSTDIR\licenses\fonts\*.*" 0 +2
  RMDir "$INSTDIR\licenses\fonts"
  IfFileExists "$INSTDIR\licenses\native\*.*" 0 +2
  RMDir "$INSTDIR\licenses\native"
  IfFileExists "$INSTDIR\licenses\wayland\*.*" 0 +2
  RMDir "$INSTDIR\licenses\wayland"
  IfFileExists "$INSTDIR\licenses\*.*" 0 +2
  RMDir "$INSTDIR\licenses"
  Delete "$SMPROGRAMS\Clipmonger\Clipmonger.lnk"
  Delete "$SMPROGRAMS\Clipmonger\Uninstall.lnk"
  IfFileExists "$SMPROGRAMS\Clipmonger\*.*" 0 +2
  RMDir "$SMPROGRAMS\Clipmonger"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "Some installed files or shortcuts could not be removed. The uninstaller has been kept." /SD IDOK
    Abort
  ${EndIf}
  Delete "$INSTDIR\profile-removal.cs"
  Delete "$INSTDIR\cleanup.ps1"
  Delete "$INSTDIR\upgrade-stop.ps1"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "The cleanup helper could not be removed. The uninstaller and registration were kept." /SD IDOK
    Abort
  ${EndIf}
  # Query the key itself: absence is distinct from access or API failures.
  System::Call 'advapi32::RegOpenKeyExW(p 0x80000002, w "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger", i 0, i 0x20119, *p .r1) i .r0'
  StrCpy $8 0
  ${If} $0 == 0
    StrCpy $8 1
    System::Call 'advapi32::RegCloseKey(p r1) i .r0'
    ${If} $0 != 0
      MessageBox MB_ICONSTOP "The uninstall registration could not be queried. The uninstaller was kept." /SD IDOK
      Abort
    ${EndIf}
  ${ElseIf} $0 != 2
    MessageBox MB_ICONSTOP "The uninstall registration is inaccessible. The uninstaller was kept." /SD IDOK
    Abort
  ${EndIf}
  # The recovery name is fixed and never overwritten. It remains available if
  # restoring the original executable fails during finalization.
  IfFileExists "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe" 0 +3
    MessageBox MB_ICONSTOP "A recovery executable already exists at $PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe. Preserve it and resolve that collision before retrying." /SD IDOK
    Abort
  ClearErrors
  SetOutPath "$WINDIR"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "A safe working directory could not be selected. The uninstaller and registration were kept." /SD IDOK
    Abort
  ${EndIf}
  ClearErrors
  Rename "$INSTDIR\uninstall.exe" "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "The recovery copy could not be established. The uninstaller was kept." /SD IDOK
    Abort
  ${EndIf}
  # The cleanup helper's compile folder, if it could not remove it itself.
  RMDir /r "$INSTDIR\cleanup-tmp"
  ClearErrors
  RMDir "$INSTDIR"
  ${If} ${Errors}
    ClearErrors
    Rename "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe" "$INSTDIR\uninstall.exe"
    ${If} ${Errors}
      MessageBox MB_ICONSTOP "The directory could not be removed. Recovery is at $PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe; restore it to $INSTDIR\uninstall.exe before retrying." /SD IDOK
    ${Else}
      MessageBox MB_ICONSTOP "The directory could not be removed. The uninstaller and registration were kept." /SD IDOK
    ${EndIf}
    Abort
  ${EndIf}
  # A registration naming another folder belongs to that installation.
  ${If} $8 == 1
    ClearErrors
    ReadRegStr $0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger" "UninstallString"
    ${If} $0 != ""
    ${AndIf} $0 != '"$INSTDIR\uninstall.exe"'
    ${AndIf} $0 != "$INSTDIR\uninstall.exe"
      StrCpy $8 0
    ${EndIf}
  ${EndIf}
  ${If} $8 == 1
    ClearErrors
    DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Clipmonger"
    ${If} ${Errors}
      ClearErrors
      CreateDirectory "$INSTDIR"
      Rename "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe" "$INSTDIR\uninstall.exe"
      ${If} ${Errors}
        MessageBox MB_ICONSTOP "The registration could not be removed. Recovery is at $PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe; restore it to $INSTDIR\uninstall.exe before retrying." /SD IDOK
      ${Else}
        MessageBox MB_ICONSTOP "The registration could not be removed. The uninstaller and registration were kept." /SD IDOK
      ${EndIf}
      Abort
    ${EndIf}
  ${EndIf}
  ClearErrors
  Delete "$PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe"
  ${If} ${Errors}
    MessageBox MB_ICONEXCLAMATION "Clipmonger was removed, but its recovery executable remains at $PROGRAMFILES64\Clipmonger-Uninstall-Recovery.exe. Remove that file after resolving access." /SD IDOK
  ${EndIf}
SectionEnd
