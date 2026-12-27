# Tests the build scripts that decide what is built again and what is reused.
#
#   pwsh scripts/test-build-scripts.ps1
#
# It takes seconds, and needs 7-Zip and rustc, but no Ghidra, Visual Studio or network: a batch
# file stands for Ghidra, and small archives for the libraries and the installer.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'downloads.ps1')
$zip7 = Find-7Zip
$generator = Join-Path $PSScriptRoot 'build-function-ids.ps1'
$expand = Join-Path $PSScriptRoot 'expand-installer.ps1'
$work = Join-Path ([IO.Path]::GetTempPath()) ('makingrest-build-scripts-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
$problems = New-Object System.Collections.Generic.List[string]

function Assert([bool]$Condition, [string]$What) {
    if ($Condition) { Write-Host "  ok      $What" } else { Write-Host "  FAILED  $What"; $problems.Add($What) }
}
# The error a script ends with, or nothing.
function Get-Failure([scriptblock]$Script) {
    try { & $Script | Out-Null } catch { return "$_" }
}
function Write-Text([string]$Path, [string]$Text) {
    New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
    [IO.File]::WriteAllText($Path, $Text)
}
function New-Archive([string]$Path, [string]$Folder) {
    & $zip7 a -t7z $Path "$Folder\*" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to make $Path" }
}

# --- A repository with three databases, and a Ghidra that only copies its list of libraries ---

$repo = Join-Path $work 'repo'
$cache = Join-Path $work 'cache'
$ghidra = Join-Path $work 'ghidra'
$jdk = Join-Path $work 'jdk'
$runs = Join-Path $ghidra 'support\runs'
$pins = Join-Path $work 'libraries.ps1'
New-Item -ItemType Directory -Force $cache, $jdk, $runs, (Join-Path $ghidra 'Ghidra\Features\FunctionID\data') | Out-Null
$data = Join-Path $ghidra 'Ghidra\Features\FunctionID\data'

function Write-Pins([string]$GhidraHash) {
    Write-Text (Join-Path $repo 'payload\pins.toml') @"
[entries.jdk]
sha256 = "$('1' * 64)"

[entries.ghidra]
url = "https://example.invalid/ghidra.zip"
archive = "ghidra.zip"
sha256 = "$GhidraHash"
size = 1
"@
}
# The pins of one made-up archive for each database. Only that of -Changed is packed again, as an
# archive also holds the times of its files.
function Write-Libraries([string]$Changed = '') {
    $lines = foreach ($id in 'one_x64', 'one_x86', 'two_x64') {
        $name, $arch = $id.Split('_')
        $folder = Join-Path $work "library-$id"
        $archive = Join-Path $cache "$id.7z"
        if ($id -eq $Changed) { Remove-Item -Force $archive }
        if (-not (Test-Path $archive)) {
            foreach ($file in 'libgcc.a', 'libgcc_eh.a', 'libstdc++.a', 'libmingw32.a', 'libmingwex.a', 'libmsvcrt.a', 'libpthread.a', 'libucrt.a', 'crt2.o', 'dllcrt2.o') {
                Write-Text (Join-Path $folder "lib\$file") "$id $file $(if ($id -eq $Changed) { 'changed' })"
            }
            New-Archive $archive $folder
        }
        "@{ name = '$name'; arch = '$arch'; archive = '$id.7z'; url = 'https://example.invalid'; size = $((Get-Item $archive).Length); sha256 = '$(Get-Sha256 $archive)' }"
    }
    Write-Text $pins "@(`n$($lines -join "`n")`n)`n"
}
function Get-Plan([string[]]$Names = @()) {
    $plan = @{}
    # vs2022 is left out, as it needs Visual Studio.
    & $generator -Root $repo -Cache $cache -LibraryPins $pins -Names $(if ($Names) { $Names } else { 'one', 'two' }) -Plan |
        ForEach-Object { $plan[$_.Id] = $_ }
    $plan
}
function Invoke-Generator([switch]$Install, [string]$Names = 'one,two') {
    Get-ChildItem $runs | Remove-Item -Force
    & $generator -Root $repo -Cache $cache -LibraryPins $pins -Names $Names -Ghidra $ghidra -Jdk $jdk -Parallel 2 -Install:$Install
}
function Get-Runs { @(Get-ChildItem $runs -Filter '*.started' | ForEach-Object { $_.BaseName } | Sort-Object) -join ' ' }

# %5 to %8 are what BuildFunctionIds.java gets: the data folder, name, architecture and libraries.
# With FAKE_TOGETHER it waits for that many to have started, which only happens if they overlap.
Write-Text (Join-Path $ghidra 'support\analyzeHeadless.bat') (@'
@echo off
setlocal
set runs=%~dp0runs
if "%~4"=="TrimFunctionIds.java" (
  echo trimmed>"%runs%\trimmed"
  echo INFO  TrimFunctionIds.java^> TRIMMED ALL ^(GhidraScript^)
  exit /b 0
)
set id=%~6_%~7
echo %XDG_CONFIG_HOME%>"%runs%\%id%.started"
echo running>"%runs%\%id%.running"
for /f %%n in ('dir /b "%runs%\*.running" ^| find /c /v ""') do if %%n gtr 2 echo %%n>"%runs%\too-many"
if "%FAKE_TOGETHER%"=="" goto work
for /l %%i in (1,1,30) do (
  for /f %%n in ('dir /b "%runs%\*.started" ^| find /c /v ""') do if %%n geq %FAKE_TOGETHER% goto work
  ping -n 2 127.0.0.1 >nul
)
echo alone>"%runs%\alone"
:work
del "%runs%\%id%.running"
if "%id%"=="%FAKE_FAIL%" (
  echo ERROR made-up failure of %id%
  exit /b 0
)
copy /y "%~8" "%~dp8%id%.fidbf" >nul
echo INFO  BuildFunctionIds.java^> BUILT ALL %id%.fidbf ^(GhidraScript^)
'@ -replace "`r?`n", "`r`n")

$variables = 'FAKE_FAIL', 'FAKE_TOGETHER'
try {
    Write-Host '== Keys'
    Write-Pins ('a' * 64)
    Write-Libraries
    $first = Get-Plan
    $again = Get-Plan
    Assert ($first.Count -eq 3) 'every database has a key'
    Assert (-not @($first.Keys | Where-Object { $first[$_].Key -ne $again[$_].Key })) 'the same content has the same key'
    Assert ((Get-Plan 'one').Count -eq 2 -and (Get-Plan 'one')['one_x64'].Key -eq $first['one_x64'].Key) 'a group alone has the keys it has with the others'
    Assert (@($first.Values | Where-Object { $_.Cached }).Count -eq 0) 'nothing is cached yet'
    Write-Libraries 'one_x86'
    $changed = Get-Plan
    $different = @($first.Keys | Where-Object { $first[$_].Key -ne $changed[$_].Key }) -join ' '
    Assert ($different -eq 'one_x86') 'another library changes the key of its database, and no other'
    Write-Pins ('b' * 64)
    $other = Get-Plan
    Assert (-not @($other.Keys | Where-Object { $other[$_].Key -eq $changed[$_].Key })) 'another Ghidra changes every key'
    Assert ((Get-Failure { Get-Plan 'three' }) -match 'no function ID database called three') 'an unknown group is an error'

    Write-Host '== A failure among databases made at once'
    $env:FAKE_TOGETHER = '2'
    $env:FAKE_FAIL = 'one_x86'
    $failure = Get-Failure { Invoke-Generator -Install }
    $plan = Get-Plan
    Assert ($failure -match '1 of 3 function ID databases failed' -and $failure -match 'made-up failure of one_x86') 'the script fails and shows the log'
    Assert ((Get-Runs) -eq 'one_x64 one_x86 two_x64') 'the others are still made'
    Assert (-not (Test-Path (Join-Path $runs 'alone'))) 'they run at the same time'
    Assert (-not (Test-Path (Join-Path $runs 'too-many'))) 'and not more than -Parallel'
    $settings = @(Get-ChildItem $runs -Filter '*.started' | ForEach-Object { (Get-Content $_.FullName).Trim() } | Sort-Object -Unique)
    Assert ($settings.Count -eq 3 -and -not @($settings | Where-Object { $_ -notlike "$cache*" })) 'each Ghidra has settings of its own'
    Assert ($plan['one_x64'].Cached -and $plan['two_x64'].Cached -and -not $plan['one_x86'].Cached) 'only the finished ones are cached'
    Assert (-not @(Get-ChildItem $data)) 'nothing is installed'
    Assert (-not @(Get-ChildItem $cache -Filter 'building-*')) 'nothing unfinished is left'

    Write-Host '== What is up to date'
    $env:FAKE_TOGETHER = ''
    $env:FAKE_FAIL = ''
    Invoke-Generator | Out-Null
    Assert ((Get-Runs) -eq 'one_x86') 'only the missing one is made'
    $times = @(Get-ChildItem $cache -Filter '*.fidbf' | ForEach-Object { $_.LastWriteTimeUtc.Ticks }) -join ' '
    Invoke-Generator | Out-Null
    Assert (-not @(Get-ChildItem $runs)) 'no Ghidra starts when all are cached'
    Assert ((@(Get-ChildItem $cache -Filter '*.fidbf' | ForEach-Object { $_.LastWriteTimeUtc.Ticks }) -join ' ') -eq $times) 'and the cache stays as it is'
    # Not even an unpacked one is needed: ghidra.zip does not exist.
    Assert (-not (Get-Failure { & $generator -Root $repo -Cache $cache -LibraryPins $pins -Names 'one,two' })) 'nor is one downloaded'
    Invoke-Generator -Install | Out-Null
    Assert ((Get-Runs) -eq '' -and (Test-Path (Join-Path $runs 'trimmed'))) 'installing cached ones only trims'
    Assert ((@(Get-ChildItem $data | ForEach-Object { $_.Name }) -join ' ') -eq 'one_x64.fidbf one_x86.fidbf two_x64.fidbf') 'and installs all of them'
    Assert ((Get-Failure { Invoke-Generator -Install }) -match 'freshly extracted') 'a Ghidra that has them already is an error'
    Get-ChildItem $data | Remove-Item -Force
    Write-Libraries 'two_x64'
    Invoke-Generator | Out-Null
    Assert ((Get-Runs) -eq 'two_x64') 'a changed library makes only its database again'

    Write-Host '== The installer as an artifact'
    $rust = Join-Path $work 'wb.rs'
    Write-Text $rust @'
fn main() {
    let root = std::env::var("MAKINGREST_ROOT").expect("MAKINGREST_ROOT");
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert_eq!(args, ["payload", "verify-all"]);
    let manifest = std::fs::read_to_string(format!("{root}/payload/manifest.json")).unwrap();
    if manifest.trim() != "good" {
        println!("made-up mismatch");
        std::process::exit(1);
    }
}
'@
    $installed = Join-Path $work 'installed'
    New-Item -ItemType Directory -Force (Join-Path $installed 'payload\bin') | Out-Null
    & rustc -o (Join-Path $installed 'payload\bin\makingrest-wb.exe') $rust
    if ($LASTEXITCODE -ne 0) { throw 'rustc failed' }
    Write-Text (Join-Path $installed 'payload\manifest.json') 'good'
    $output = Join-Path $work 'output'
    New-Item -ItemType Directory -Force $output | Out-Null
    New-Archive (Join-Path $output 'MakingRest_1.0.0_x64-setup.exe') $installed
    Write-Text (Join-Path $output 'MakingRest_DMA_Helper_1.0.0_x64-setup.exe') 'not an archive'
    $before = $env:MAKINGREST_ROOT
    $out = Join-Path $work 'out'
    & $expand -From $output -Out $out | Out-Null
    Assert (Test-Path (Join-Path $out 'payload\bin\makingrest-wb.exe')) 'the main installer is unpacked, not the DMA helper'
    Assert ($env:MAKINGREST_ROOT -eq $before) 'and leaves MAKINGREST_ROOT alone'
    Assert ((Get-Failure { & $expand -From $output -Out $out }) -match 'is not empty') 'an older unpacked one is not mixed in'
    Write-Text (Join-Path $installed 'payload\manifest.json') 'bad'
    New-Archive (Join-Path $output 'MakingRest_1.0.1_x64-setup.exe') $installed
    Assert ((Get-Failure { & $expand -From $output -Out (Join-Path $work 'out-two') }) -match 'expected one main installer') 'two main installers are an error'
    Assert ((Get-Failure { & $expand -From (Join-Path $output 'MakingRest_1.0.1_x64-setup.exe') -Out (Join-Path $work 'out-bad') }) -match 'made-up mismatch') 'a payload that is not what its manifest says is an error'

    Write-Host '== The workflow'
    $jobs = @{}
    $job = ''
    foreach ($line in Get-Content (Join-Path $root '.github\workflows\ci.yml')) {
        if ($line -match '^  ([\w-]+):\s*$') { $job = $Matches[1] }
        if ($job) { $jobs[$job] += "$line`n" }
    }
    $groups = @('vs2022') + @(& (Join-Path $PSScriptRoot 'function-id-libraries.ps1') | ForEach-Object { $_.name } | Select-Object -Unique)
    $matrix = if ($jobs['function-ids'] -match 'group: \[(.*?)\]') { $Matches[1] -split ',\s*' }
    Assert (($matrix -join ' ') -eq ($groups -join ' ')) "it makes every group of databases ($($groups -join ', '))"
    Assert ($jobs['installer'] -match 'build-installer\.ps1' -and $jobs['installer'] -notmatch 'build-restdecomp|cargo test') 'the installer job builds no RestDecomp and runs no live tests'
    foreach ($name in 'live-menus', 'live-analysis', 'restdecomp') {
        $text = $jobs[$name]
        Assert ($text -match 'needs: installer' -and $text -match 'expand-installer\.ps1' -and $text -notmatch 'build-(installer|payload)\.ps1') "$name uses the installer of that job"
    }
} finally {
    foreach ($name in $variables) { [Environment]::SetEnvironmentVariable($name, $null) }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($problems.Count) { throw "$($problems.Count) checks of the build scripts failed:`n  $($problems -join "`n  ")" }
Write-Host 'the build scripts do what they should'
# The last check is of a program that fails, and CI's shell ends with the last exit code.
exit 0
