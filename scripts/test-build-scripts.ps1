# Tests how the installer is unpacked as an artifact, and how the workflow uses it.
#
#   pwsh scripts/test-build-scripts.ps1
#
# It takes seconds, and needs 7-Zip and rustc, but no Visual Studio or network: a small archive
# stands for the installer.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'downloads.ps1')
$zip7 = Find-7Zip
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

try {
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
    Assert ($jobs['installer'] -match 'build-installer\.ps1' -and $jobs['installer'] -notmatch 'cargo test') 'the installer job runs no live tests'
    foreach ($name in 'live-menus', 'live-analysis') {
        $text = $jobs[$name]
        Assert ($text -match 'needs: installer' -and $text -match 'expand-installer\.ps1' -and $text -notmatch 'build-(installer|payload)\.ps1') "$name uses the installer of that job"
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($problems.Count) { throw "$($problems.Count) checks of the build scripts failed:`n  $($problems -join "`n  ")" }
Write-Host 'the build scripts do what they should'
# The last check is of a program that fails, and CI's shell ends with the last exit code.
exit 0
