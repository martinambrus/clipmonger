# Stop installed processes, clean up an uninstall, or remove a selected default profile.
param([Parameter(Mandatory=$true)][string]$InstallDir, [ValidateSet("Cleanup", "StopInstalled", "ProfileInfo", "ProfileDelete", "TaskExceptionClassifier")][string]$Mode = "Cleanup", [string]$Expected = "")
$ErrorActionPreference = 'Stop'
# Accept the missing-task HRESULT, including through the wrappers used by the
# PowerShell COM adapter. Unknown wrappers and other HRESULTs remain failures.
function Test-MissingTaskException([Exception]$exception) {
    while ($exception -is [Management.Automation.MethodInvocationException] -or
           $exception -is [Reflection.TargetInvocationException]) {
        $exception = $exception.InnerException
    }
    return ($null -ne $exception -and $exception.HResult -eq -2147024894)
}
# This read-only mode exposes the exact classifier to focused policy-respecting tests.
if ($Mode -eq 'TaskExceptionClassifier') { return ${function:Test-MissingTaskException} }
# Add-Type compiles through the temp folder, which the unelevated user can write:
# a DLL swapped there would load into this elevated process. Program Files is
# writable by administrators only.
function Invoke-ProtectedCompile([scriptblock]$compile) {
    $scratch = Join-Path $InstallDir 'cleanup-tmp'
    $oldTemp = $env:TEMP
    $oldTmp = $env:TMP
    try {
        if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
        [void](New-Item -ItemType Directory -Path $scratch)
        $env:TEMP = $scratch
        $env:TMP = $scratch
        & $compile
    } finally {
        $env:TEMP = $oldTemp
        $env:TMP = $oldTmp
        Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}
if ($Mode -in 'ProfileInfo', 'ProfileDelete') {
    Invoke-ProtectedCompile { Add-Type -Path (Join-Path $InstallDir 'profile-removal.cs') }
    if ($Mode -eq 'ProfileInfo') {
        $d = [ClipmongerProfileRemoval]::Discover()
        $path = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($d.Path))
        $result = "$path`:$($d.Sid)`:$($d.AnchorId)`:$($d.TargetId)"
        if ($result.Length -gt 900) { throw 'Profile information exceeds the supported length' }
        [Console]::Out.Write($result)
    } else {
        $parts = $Expected.Split(':')
        if ($parts.Length -ne 4 -or $Expected.Length -gt 900) { throw 'Invalid confirmation' }
        $d = New-Object 'ClipmongerProfileRemoval+Discovery'
        $d.Path = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($parts[0]))
        $d.Sid = $parts[1]; $d.AnchorId = $parts[2]; $d.TargetId = $parts[3]
        [ClipmongerProfileRemoval]::DeleteConfirmed($d)
    }
    exit 0
}
Invoke-ProtectedCompile { Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
public static class ClipmongerCleanup {
  [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern bool QueryFullProcessImageName(IntPtr h, uint flags, StringBuilder name, ref int length);
  [DllImport("kernel32.dll", SetLastError=true)] static extern bool TerminateProcess(IntPtr h, uint exitCode);
  [DllImport("kernel32.dll", SetLastError=true)] static extern bool GetExitCodeProcess(IntPtr h, out uint exitCode);
  [DllImport("kernel32.dll", SetLastError=true)] static extern uint WaitForSingleObject(IntPtr h, uint milliseconds);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("shell32.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern IntPtr CommandLineToArgvW(string command, out int count);
  [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr p);
  public static string Executable(string command) {
    int count; IntPtr args = CommandLineToArgvW(command, out count);
    if (args == IntPtr.Zero || count == 0) throw new Win32Exception(Marshal.GetLastWin32Error());
    try { return Marshal.PtrToStringUni(Marshal.ReadIntPtr(args)); } finally { LocalFree(args); }
  }
  static bool HasExited(IntPtr h) {
    uint code;
    if (!GetExitCodeProcess(h, out code)) throw new Win32Exception(Marshal.GetLastWin32Error());
    return code != 259; // STILL_ACTIVE
  }
  static bool IsInstalledRunning(IntPtr query, string ui, string daemon, string cli) {
    if (HasExited(query)) return false;
    var buf = new StringBuilder(32768); int n = buf.Capacity;
    if (!QueryFullProcessImageName(query, 0, buf, ref n)) {
      int error = Marshal.GetLastWin32Error();
      if (HasExited(query)) return false;
      throw new Win32Exception(error);
    }
    string path = buf.ToString();
    return (String.Equals(path, ui, StringComparison.OrdinalIgnoreCase) ||
            String.Equals(path, daemon, StringComparison.OrdinalIgnoreCase) ||
            String.Equals(path, cli, StringComparison.OrdinalIgnoreCase)) && !HasExited(query);
  }
  public static bool IsInstalledRunning(uint pid, string ui, string daemon, string cli) {
    // Query access is enough to identify a candidate. An inaccessible foreign
    // same-named process must not block cleanup of this installation.
    IntPtr query = OpenProcess(0x1000, false, pid);
    if (query == IntPtr.Zero) return false;
    try { return IsInstalledRunning(query, ui, daemon, cli); }
    finally { CloseHandle(query); }
  }
  public static bool StopIfInstalled(uint pid, string ui, string daemon, string cli) {
    IntPtr query = OpenProcess(0x1000, false, pid);
    if (query == IntPtr.Zero) return false;
    try {
      if (!IsInstalledRunning(query, ui, daemon, cli)) return false;
      // Keep the query handle open while reopening: the verified process
      // object stays alive, so its PID cannot be reused for a foreign copy.
      IntPtr stop = OpenProcess(0x0001 | 0x00100000, false, pid);
      if (stop == IntPtr.Zero) {
        int error = Marshal.GetLastWin32Error();
        if (error == 87 || HasExited(query)) return true;
        throw new Win32Exception(error);
      }
      try {
        if (WaitForSingleObject(stop, 0) == 0) return true;
        if (!TerminateProcess(stop, 0)) {
          int error = Marshal.GetLastWin32Error();
          if (WaitForSingleObject(stop, 0) == 0 || HasExited(query)) return true;
          throw new Win32Exception(error);
        }
        if (WaitForSingleObject(stop, 10000) != 0) throw new Exception("Process did not stop");
        return true;
      } finally { CloseHandle(stop); }
    } finally { CloseHandle(query); }
  }
}
'@ }
$root = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$ui = Join-Path $root 'clipmonger.exe'
$daemon = Join-Path $root 'clipmonger-daemon.exe'
$cli = Join-Path $root 'clipmonger-cli.exe'

# Ask each installed UI to quit as its tray Quit does, so it stops its daemon
# cleanly. The stop passes end whatever stays, such as a version without the event.
function Request-InstalledUiQuit {
    foreach ($process in Get-Process -Name 'clipmonger' -ErrorAction SilentlyContinue) {
        try {
            if (-not [ClipmongerCleanup]::IsInstalledRunning([uint32]$process.Id, $ui, $daemon, $cli)) { continue }
            $quit = $null
            if ([System.Threading.EventWaitHandle]::TryOpenExisting("Local\ClipmongerQuit-$($process.Id)", [System.Security.AccessControl.EventWaitHandleRights]::Modify, [ref]$quit)) {
                try {
                    [void]$quit.Set()
                    [void]$process.WaitForExit(10000)
                } finally { $quit.Dispose() }
            }
        } catch {
            # Asking is optional: the stop passes still end this process.
        }
    }
}

# Stop the UI before its daemon so it cannot restart the daemon while closing.
# Fresh snapshots catch a helper or CLI that appeared during the previous pass.
function Stop-InstalledProcesses {
    $names = 'clipmonger','clipmonger-daemon','clipmonger-cli'
    Request-InstalledUiQuit
    for ($pass = 0; $pass -lt 5; $pass++) {
        foreach ($name in $names) {
            foreach ($process in Get-Process -Name $name -ErrorAction SilentlyContinue) {
                [void][ClipmongerCleanup]::StopIfInstalled([uint32]$process.Id, $ui, $daemon, $cli)
            }
        }
        Start-Sleep -Milliseconds 100
        $remaining = $false
        foreach ($name in $names) {
            foreach ($process in Get-Process -Name $name -ErrorAction SilentlyContinue) {
                if ([ClipmongerCleanup]::IsInstalledRunning([uint32]$process.Id, $ui, $daemon, $cli)) {
                    $remaining = $true
                }
            }
        }
        if (-not $remaining) { return }
    }
    throw 'Installed Clipmonger processes are still running after five stop passes'
}

# Upgrades keep the task and Run entries, which still name the same directory.
# Return before even querying those settings or loading the profile helper.
if ($Mode -eq 'StopInstalled') {
    Stop-InstalledProcesses
    exit 0
}

# Task Scheduler gives structured actions, not marker text. An unrelated task
# with the same name is preserved; any query or shape uncertainty stops cleanup.
$service = New-Object -ComObject 'Schedule.Service'
$service.Connect()
$folder = $service.GetFolder('\')
$task = $null
try { $task = $folder.GetTask('ClipmongerHelper') }
catch {
    if (-not (Test-MissingTaskException $_.Exception)) { throw }
}
if ($null -ne $task) {
    $actions = $task.Definition.Actions
    if ($actions.Count -ne 1) { throw 'ClipmongerHelper has an ambiguous action list' }
    $action = $actions.Item(1)
    if ($action.Type -ne 0 -or [string]::IsNullOrWhiteSpace($action.Path)) { throw 'ClipmongerHelper is not a single executable action' }
    if (-not [IO.Path]::IsPathRooted($action.Path)) { throw 'ClipmongerHelper has a relative action path' }
    $taskPath = [IO.Path]::GetFullPath($action.Path)
    if ([string]::Equals($taskPath, $daemon, [StringComparison]::OrdinalIgnoreCase)) {
        $folder.DeleteTask('ClipmongerHelper', 0)
    }
}

# Only loaded user hives can be examined. Retain any entry whose parsed command
# does not name this installation; never remove an entire Run key.
$users = [Microsoft.Win32.Registry]::Users
foreach ($sid in $users.GetSubKeyNames()) {
    if ($sid -notmatch '^S-1-5-21(-[0-9]+){4}$') { continue }
    $run = $users.OpenSubKey("$sid\Software\Microsoft\Windows\CurrentVersion\Run", $true)
    if ($null -eq $run) { continue }
    try {
        $value = $run.GetValue('clipmonger', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $value) { continue }
        if ($value -isnot [string]) { throw "Unrecognized Run entry in $sid" }
        $exe = [ClipmongerCleanup]::Executable($value)
        if (-not [IO.Path]::IsPathRooted($exe)) { throw "Ambiguous Run entry in $sid" }
        if ([string]::Equals([IO.Path]::GetFullPath($exe), $ui, [StringComparison]::OrdinalIgnoreCase)) {
            $run.DeleteValue('clipmonger', $false)
        }
    } finally { $run.Dispose() }
}

Stop-InstalledProcesses
