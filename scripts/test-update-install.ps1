# Tests what installing over an older MakingRest does to its files, with the real installer hook.
#
#   pwsh scripts/test-update-install.ps1 [-Hooks <hooks.nsh>] [-Nsis <generated NSIS folder>]
#
# Two small installers are made with the hook and with Tauri's own check for a running app. The
# newer one is started like the app's updater starts it, over the older one, in a folder under
# TEMP. They write no shortcuts and no PATH but one in a registry key of their own, so the installed
# MakingRest is not touched. At the end the hook is compiled into the real installer script, which
# is not run. One small window is shown on purpose, to know that a window would be noticed.
# It needs the NSIS that Tauri downloads and the files of an earlier installer build.

param(
    [string]$Hooks = (Join-Path (Split-Path -Parent $PSScriptRoot) 'crates\makingrest-app\installer\hooks.nsh'),
    [string]$Nsis = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\nsis\x64')
)

$ErrorActionPreference = 'Stop'
$makensis = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'tauri') -Directory -Filter 'NSIS-*' |
    ForEach-Object { Join-Path $_.FullName 'makensis.exe' } | Where-Object { Test-Path $_ } | Select-Object -Last 1
$plugins = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'tauri\NSIS-plugins') -Recurse -Filter 'nsis_tauri_utils.dll' |
    Where-Object { $_.FullName -match 'x86-unicode' } | Select-Object -Last 1
if (-not $makensis -or -not $plugins) { throw "Tauri's NSIS is missing: build an installer first" }
if (-not (Test-Path (Join-Path $Nsis 'process.nsh'))) { throw "$Nsis has no process.nsh: build an installer first" }

$template = [IO.File]::ReadAllText((Join-Path $Nsis 'installer.nsi'))
# How Tauri's script opens the app again.
$onSuccess = [regex]::Match($template, '(?ms)^Var LaunchArgs\r?$.*?^Function \.onInstSuccess\r?$.*?^FunctionEnd').Value
if (-not $onSuccess) { throw "$Nsis\installer.nsi has no .onInstSuccess" }
$app = Join-Path (Split-Path -Parent $PSScriptRoot) 'crates\makingrest-app'
$flags = [regex]::Match([IO.File]::ReadAllText((Join-Path $app 'src\updater.rs')), 'const INSTALLER_ARGS: [^=]+= \[([^\]]+)\]').Groups[1].Value
$flags = @([regex]::Matches($flags, '"([^"]+)"') | ForEach-Object { $_.Groups[1].Value })
if (-not $flags) { throw 'updater.rs has no INSTALLER_ARGS' }

Add-Type @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class ShownWindows {
    delegate bool Each(IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each e, IntPtr l);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint p);
    /// Process ids by window.
    public static Dictionary<long, uint> All() {
        var all = new Dictionary<long, uint>();
        EnumWindows((w, l) => { uint p; if (IsWindowVisible(w)) { GetWindowThreadProcessId(w, out p); all[w.ToInt64()] = p; } return true; }, IntPtr.Zero);
        return all;
    }
}
"@

$id = [guid]::NewGuid().ToString('N').Substring(0, 12)
$work = Join-Path ([IO.Path]::GetTempPath()) "makingrest-update-$id"
$pathKey = "Software\makingrest-update-$id"
# With a space, as a user name can have one.
$log = Join-Path $work 'the updates\install.log'
$problems = New-Object System.Collections.Generic.List[string]
$started = New-Object System.Collections.Generic.List[object]

function Assert([bool]$Condition, [string]$What) {
    if ($Condition) { Write-Host "  ok      $What" } else { Write-Host "  FAILED  $What"; $problems.Add($What) }
}
function Write-Text([string]$Path, [string]$Text) {
    New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
    [IO.File]::WriteAllText($Path, $Text)
}
# The files under a folder, but for what was moved aside.
function Get-Files([string]$Folder) {
    @(Get-ChildItem $Folder -Recurse -File | ForEach-Object { $_.FullName.Substring($Folder.Length + 1) } |
        Where-Object { $_ -notmatch '^payload\.old-|^bin\\[^\\]+\.old-' } | Sort-Object)
}
function Invoke-MakeNsis([string]$Script) {
    $out = & $makensis /V2 $Script
    if ($LASTEXITCODE -ne 0) { throw "makensis failed:`n$($out -join "`n")" }
}
# A program without a window. It notes its version in `opened` beside it, or waits with /WAIT.
function New-App([string]$Version) {
    $script = Join-Path $work "app-$Version.nsi"
    Write-Text $script @"
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "MakingRest update test app"
OutFile "$work\app-$Version.exe"
!include FileFunc.nsh
!include LogicLib.nsh
Section
  `${GetOptions} `$CMDLINE "/WAIT" `$0
  `${IfNot} `${Errors}
    Sleep 300000
  `${EndIf}
  FileOpen `$0 "`$EXEDIR\opened" w
  FileWrite `$0 "$Version"
  FileClose `$0
SectionEnd
"@
    Invoke-MakeNsis $script
    Join-Path $work "app-$Version.exe"
}
# An installer of -Files, each of which holds the version. Programs are real, so they can be run.
# -Size is what it says to need, in KB. -Path is the script that adds to PATH.
function New-Installer([string]$Version, [string[]]$Files, [string]$Dir, [string]$Name = $Version, [int]$Size = 1024, [string]$Path = $realPath) {
    $stage = Join-Path $work "stage-$Name"
    $program = New-App $Version
    $lines = foreach ($file in @($Files) + 'installer\path.ps1') {
        Write-Text (Join-Path $stage $file) $(if ($file -like '*.ps1') { $Path } else { "$file $Version" })
        if ($file -like '*.exe') { Copy-Item -Force "$env:SystemRoot\System32\PING.EXE" (Join-Path $stage $file) }
        if ($file -eq 'makingrest-app.exe') { Copy-Item -Force $program (Join-Path $stage $file) }
        "CreateDirectory `"`$INSTDIR\$(Split-Path -Parent $file)`"`nFile /a `"/oname=$file`" `"$(Join-Path $stage $file)`""
    }
    $script = Join-Path $work "$Name.nsi"
    Write-Text $script @"
Unicode true
RequestExecutionLevel user
Name "MakingRest update test"
OutFile "$work\$Name-setup.exe"
InstallDir "$Dir"
!addplugindir "$($plugins.DirectoryName)"
!addincludedir "$Nsis"
!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include "Win\RestartManager.nsh"
!include "$Hooks"
!define PRODUCTNAME "MakingRest update test"
!define MAINBINARYNAME "makingrest-app"
!define VERSION "$Version"
!define ESTIMATEDSIZE "$Size"
Var PassiveMode
!include "console.nsh"
!include "process.nsh"
Page instfiles
!insertmacro MUI_LANGUAGE "English"
!include "English.nsh"
Function .onInit
  `${GetOptions} `$CMDLINE "/P" `$PassiveMode
  `${IfNot} `${Errors}
    StrCpy `$PassiveMode 1
  `${EndIf}
FunctionEnd
Section Install
  SetOutPath `$INSTDIR
  !insertmacro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "`$INSTDIR\`${MAINBINARYNAME}.exe" "`${PRODUCTNAME}"
  $($lines -join "`n  ")
  !insertmacro NSIS_HOOK_POSTINSTALL
  SetAutoClose true
SectionEnd
$onSuccess
"@
    Invoke-MakeNsis $script
    Join-Path $work "$Name-setup.exe"
}
# Whether a process is the installer or was started by it.
function Test-Within([uint32]$Process, [uint32]$Of) {
    for ($i = 0; $Process -and $i -lt 8; $i++) {
        if ($Process -eq $Of) { return $true }
        $Process = [uint32](Get-CimInstance Win32_Process -Filter "ProcessId=$Process" -Property ParentProcessId).ParentProcessId
    }
    $false
}
# Runs an installer as the app does and returns its exit code. -Closing is the app, which closes
# itself once the log says that the install began.
function Install([string]$Setup, $Closing, [switch]$ByHand) {
    Remove-Item $log, (Join-Path $dir 'opened') -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force (Split-Path -Parent $log) | Out-Null
    $script:windows = 0
    $script:beganFirst = $false
    $seen = [ShownWindows]::All()
    $arguments = if ($ByHand) { @('/P') } else { $flags + "/LOG=`"$log`"" }
    $run = Start-Process $Setup -ArgumentList $arguments -PassThru
    $null = $run.Handle
    $limit = [DateTime]::Now.AddSeconds(90)
    while (-not $run.WaitForExit(10)) {
        if ([DateTime]::Now -gt $limit) { $run.Kill(); throw "$Setup waits for an answer" }
        foreach ($shown in [ShownWindows]::All().GetEnumerator()) {
            if ($seen.ContainsKey($shown.Key)) { continue }
            $seen[$shown.Key] = $shown.Value
            if (Test-Within $shown.Value $run.Id) { $script:windows++ }
        }
        if ($Closing -and -not $Closing.HasExited -and @(Get-Log)[0] -like 'installing *') {
            $script:beganFirst = $true
            $Closing.Kill()
        }
    }
    # The app opens on its own time. Waited for, so it is not taken for the one of the next install.
    if ($run.ExitCode -eq 0 -and -not $ByHand) { $null = Get-Opened }
    $run.ExitCode
}
function Get-Log {
    if (-not (Test-Path $log)) { return }
    $file = New-Object IO.FileStream($log, 'Open', 'Read', 'ReadWrite, Delete')
    $reader = New-Object IO.StreamReader($file, [Text.Encoding]::Unicode)
    try { $reader.ReadToEnd() -split "`r`n" | Where-Object { $_ } } finally { $reader.Dispose() }
}
# The version of the app that was opened after an install, if one is within -Seconds.
function Get-Opened([int]$Seconds = 15) {
    $file = Join-Path $dir 'opened'
    for ($i = 0; $i -lt $Seconds * 10; $i++) {
        $text = Get-Content $file -Raw -ErrorAction SilentlyContinue
        if ($text) { return $text }
        Start-Sleep -Milliseconds 100
    }
}
function Get-TestPath {
    [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($pathKey).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
}
function Start-Program([string]$Path) {
    $arguments = if ($Path -like '*makingrest-app.exe') { '/WAIT' } else { '-n', '300', '127.0.0.1' }
    $program = Start-Process $Path -ArgumentList $arguments -WindowStyle Hidden -PassThru
    $started.Add($program)
    $program
}

$both = 'makingrest-app.exe', 'bin\makingrest.exe', 'bin\makingrest-helper.exe', 'payload\manifest.json',
    'payload\bin\makingrest-wb.exe', 'payload\bin\makingrest-xhunter2-bridge.exe', 'payload\tools\frida\frida-inject.exe', 'payload\tools\memprocfs\vmm.dll',
    'payload\tools\dnspyex\bin\dnSpy.Console.dll', 'payload\tools\ue4ss\ue4ss\UE4SS.dll',
    'payload\tools\zword\zword-mcp.exe', 'payload\tools\die\diec.exe', 'payload\templates\dma\cheat.toml'
$newFiles = @($both + 'payload\tools\ue4ss\added.dll' | Sort-Object)
try {
    New-Item -ItemType Directory -Force $work | Out-Null
    $dir = Join-Path $work 'MakingRest'
    [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($pathKey).SetValue('Path', '%USERPROFILE%\mine', 'ExpandString')
    $realPath = [IO.File]::ReadAllText((Join-Path $app 'installer\path.ps1')).Replace("`$KeyName = 'Environment'", "`$KeyName = '$pathKey'")
    if (-not $realPath.Contains($pathKey)) { throw 'path.ps1 has no key to replace' }
    $old = New-Installer '1.0.0' ($both + 'payload\tools\ue4ss\ue4ss\dropped.dll' + 'payload\tools\dropped\tool.exe') $dir
    $new = New-Installer '1.1.0' $newFiles $dir

    Write-Host '== Nothing is running'
    Assert ((Install $old) -eq 0) 'the older version installs'
    # What is the person's own, beside the payload.
    Write-Text (Join-Path $dir 'config.toml') 'mine'
    Write-Text (Join-Path $dir 'runs\1\log.txt') 'mine'
    Assert ((Install $new) -eq 0) 'the newer version installs over it'
    $files = Get-Files $dir
    $payload = @($files | Where-Object { $_ -like 'payload\*' })
    $extra = @($payload | Where-Object { $newFiles -notcontains $_ })
    Assert (-not $extra) "no file of the older payload is left$(if ($extra) { " (left: $($extra -join ', '))" })"
    $stale = @($newFiles | Where-Object { $_ -notlike '*.exe' -and [IO.File]::ReadAllText((Join-Path $dir $_)) -ne "$_ 1.1.0" })
    Assert (-not $stale) 'every file is the newer one'
    Assert (-not @($newFiles | Where-Object { $files -notcontains $_ })) 'none is missing'
    Assert ((Get-Content (Join-Path $dir 'config.toml')) -eq 'mine' -and (Test-Path (Join-Path $dir 'runs\1\log.txt'))) 'settings and runs are kept'
    Assert (-not @(Get-ChildItem $dir -Directory -Filter 'payload.old-*')) 'nothing is left aside'
    Assert ($windows -eq 0) 'no window is shown'
    $lines = @(Get-Log)
    Assert ($lines[0] -eq 'installing 1.1.0' -and $lines[-1] -eq 'done') 'the log says that it began and that it is done'
    Assert (-not @($lines -match '^(error|warning): ')) 'and nothing else that the app has to tell'
    Assert ((Get-Opened) -eq '1.1.0') 'the newer app is opened'
    Assert ((Get-TestPath) -eq "%USERPROFILE%\mine;$dir\bin") 'PATH has the bin folder once, after what was there'

    Write-Host '== The app closes when the install begins'
    Install $old | Out-Null
    $open = Start-Program (Join-Path $dir 'makingrest-app.exe')
    Start-Sleep -Milliseconds 500
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Assert ((Install $new $open) -eq 0) 'the newer version installs'
    Assert $beganFirst 'the log says that it began while the app is still open'
    Assert ($clock.Elapsed.TotalSeconds -lt 9.5) 'it goes on as soon as the app is closed'
    Assert ((Get-Opened) -eq '1.1.0') 'the newer app is opened'

    Write-Host '== The app and the programs of a run are running'
    Install $old | Out-Null
    $open = Start-Program (Join-Path $dir 'makingrest-app.exe')
    $programs = 'bin\makingrest.exe', 'payload\bin\makingrest-wb.exe', 'payload\bin\makingrest-xhunter2-bridge.exe', 'payload\tools\frida\frida-inject.exe',
        'payload\tools\zword\zword-mcp.exe', 'payload\tools\die\diec.exe' |
        ForEach-Object { Start-Program (Join-Path $dir $_) }
    Start-Sleep -Milliseconds 500
    Assert ((Install $new) -eq 0) 'the newer version installs without a question'
    Assert ($open.HasExited) 'an app that does not close is closed'
    Assert ((Get-Opened) -eq '1.1.0') 'and the newer one is opened'
    Assert (-not @($programs | Where-Object { $_.HasExited })) 'the programs of the run go on'
    $payload = @(Get-Files $dir | Where-Object { $_ -like 'payload\*' })
    $extra = @($payload | Where-Object { $newFiles -notcontains $_ })
    Assert (-not $extra) "the payload holds the newer version only$(if ($extra) { " (left: $($extra -join ', '))" })"
    Assert (-not @($newFiles | Where-Object { -not (Test-Path (Join-Path $dir $_)) })) 'and all of it'
    $programs | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    Install $new | Out-Null
    Assert (-not @(Get-ChildItem $dir -Recurse | Where-Object { $_.Name -like '*.old-*' })) 'the next install deletes what was moved aside'

    Write-Host '== A file of the payload is open'
    Install $old | Out-Null
    # The last one is of the older payload only.
    $programs = 'payload\bin\makingrest-wb.exe', 'payload\bin\makingrest-xhunter2-bridge.exe', 'payload\tools\frida\frida-inject.exe', 'payload\tools\zword\zword-mcp.exe',
        'payload\tools\die\diec.exe', 'payload\tools\dropped\tool.exe' |
        ForEach-Object { Start-Program (Join-Path $dir $_) }
    # Open so that it can be deleted, but its folder cannot be moved.
    $open = New-Object IO.FileStream((Join-Path $dir 'payload\tools\ue4ss\ue4ss\dropped.dll'), 'Open', 'Read', 'ReadWrite, Delete')
    Start-Sleep -Milliseconds 500
    try { Assert ((Install $new) -eq 0) 'the newer version still installs' } finally { $open.Dispose() }
    $extra = @(Get-Files $dir | Where-Object { $_ -like 'payload\*' -and $newFiles -notcontains $_ })
    Assert (-not $extra) "and leaves nothing of the older payload$(if ($extra) { " (left: $($extra -join ', '))" })"
    Assert (-not @($newFiles | Where-Object { -not (Test-Path (Join-Path $dir $_)) })) 'and all of the newer one is there'
    Assert (-not @($programs | Where-Object { $_.HasExited })) 'the running programs go on'
    $programs | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    Install $new | Out-Null
    Assert (-not @(Get-ChildItem $dir -Directory -Filter 'payload.old-*')) 'the next install deletes what was moved aside'

    Write-Host '== A program cannot be replaced'
    Install $old | Out-Null
    $before = @(Get-Files $dir | Where-Object { $_ -ne 'opened' })
    $held = [IO.File]::Open((Join-Path $dir 'bin\makingrest.exe'), 'Open', 'Read', 'Read')
    try { Assert ((Install $new) -ne 0) 'the install stops' } finally { $held.Dispose() }
    Assert ($windows -eq 0) 'without a window'
    Assert (@(Get-Log)[-1] -match '^error: .*makingrest\.exe is in use') 'the log ends with the reason'
    Assert ((Get-Opened) -eq '1.0.0') 'the older app is opened again'
    Assert (-not (Compare-Object $before @(Get-Files $dir | Where-Object { $_ -ne 'opened' }))) 'and nothing of it was removed'

    Write-Host '== A file of the payload cannot be replaced'
    $held = [IO.File]::Open((Join-Path $dir 'payload\tools\memprocfs\vmm.dll'), 'Open', 'Read', 'Read')
    try { Assert ((Install $new) -ne 0) 'the install stops' } finally { $held.Dispose() }
    Assert ($windows -eq 0) 'without a window'
    $lines = @(Get-Log)
    Assert ($lines[-1] -like 'error: Not all of the new files*' -and $lines -contains 'Writing the new files') 'the log says that the installation is not complete'
    Assert ([bool](Get-Opened)) 'the app is opened to tell it'
    Assert ((Install $new) -eq 0 -and @(Get-Log)[-1] -eq 'done') 'installing again works'
    Assert (-not @($newFiles | Where-Object { -not (Test-Path (Join-Path $dir $_)) })) 'and completes it'

    Write-Host '== The disk is full'
    $huge = New-Installer '1.2.0' $newFiles $dir -Name 'huge' -Size 2000000000
    $open = Start-Program (Join-Path $dir 'makingrest-app.exe')
    Assert ((Install $huge $open) -ne 0) 'the install stops'
    Assert (@(Get-Log)[0] -like 'error: The update needs * MB of free disk space*') 'the log starts with the reason'
    Assert (-not $open.HasExited) 'the app stays open'
    Assert (-not (Get-Opened 2)) 'and is not opened twice'
    $open.Kill(); $open.WaitForExit()

    Write-Host '== PATH cannot be changed'
    $noPath = New-Installer '1.2.0' $newFiles $dir -Name 'no-path' -Path "'not allowed'; exit 3"
    Assert ((Install $noPath) -eq 0) 'the newer version still installs'
    Assert ($windows -eq 0) 'without a window'
    $lines = @(Get-Log)
    Assert ($lines[-1] -eq 'done' -and @($lines -match '^warning: .*PATH \(exit code 3\)').Count -eq 1) 'the log has it as a warning'
    Assert ((Get-Opened) -eq '1.2.0') 'the newer app is opened'

    Write-Host '== Installed by hand'
    Assert ((Install $new -ByHand) -eq 0) 'the version installs'
    Assert ($windows -gt 0) 'its window is shown, and noticed here'
    Assert (-not (Test-Path $log)) 'no log is written'

    Write-Host '== A folder that is not of MakingRest'
    Remove-Item -Recurse -Force $dir
    Write-Text (Join-Path $dir 'payload\notes.txt') 'mine'
    Install $new | Out-Null
    Assert (Test-Path (Join-Path $dir 'payload\notes.txt')) 'a payload folder without a manifest is not cleared'

    Write-Host "== The hook in Tauri's own script"
    $real = [regex]::Replace($template, '(?m)^!include "[^"]*\\installer\\hooks\.nsh"', "!include `"$Hooks`"".Replace('$', '$$'))
    if (-not $real.Contains("!include `"$Hooks`"")) { throw 'installer.nsi does not include the hook' }
    # Without the files, which take minutes to compress.
    $real = [regex]::Replace($real, '(?m)^\s*File (/a |"\$\{MAINBINARYSRCPATH\}").*$', '')
    Write-Text (Join-Path $work 'real.nsi') "!addincludedir `"$Nsis`"`n$real"
    $problem = $null
    try { Invoke-MakeNsis (Join-Path $work 'real.nsi') } catch { $problem = "$_" }
    Assert (-not $problem) "it compiles$(if ($problem) { ": $problem" })"
} finally {
    $started | Where-Object { -not $_.HasExited } | ForEach-Object { $_.Kill(); $_.WaitForExit() }
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($pathKey, $false)
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($problems.Count) { throw "$($problems.Count) checks of installing an update failed:`n  $($problems -join "`n  ")" }
Write-Host 'an update replaces the whole installation'
