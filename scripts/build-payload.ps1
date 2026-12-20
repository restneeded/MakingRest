# Stages the bundled payload and writes manifest.json.
#
#   pwsh scripts/build-payload.ps1 [-Root <repo>] [-Stage <dir>] [-Cache <dir>]
#                                  [-Wb <makingrest-wb.exe>] [-Version <x>]
#                                  [-SkipDownloads] [-AllowMissing]
#
# Downloads are cached by archive name in -Cache and verified when pins.toml records a
# SHA-256. Signing runs BEFORE the manifest is generated so manifest hashes describe the
# signed bytes.

param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Stage = '',
    [string]$Cache = '',
    [string]$Wb = '',
    [string]$Version = '',
    [switch]$SkipDownloads,
    [switch]$AllowMissing
)

$ErrorActionPreference = 'Stop'
if (-not $Stage) { $Stage = Join-Path $Root 'target\installer-stage\payload' }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
if (-not $Wb) { $Wb = Join-Path $Root 'target\release\makingrest-wb.exe' }
if (-not $Version) { $Version = '0.0.8' }
$pinsPath = Join-Path $Root 'payload\pins.toml'
$sevenZip = Join-Path $env:SystemRoot 'System32\tar.exe'
$regExe = Join-Path $env:SystemRoot 'System32\reg.exe'
New-Item -ItemType Directory -Force $Stage, $Cache | Out-Null

function Step($text) { Write-Host "== $text" }

# 1. Repository content (data, templates, licenses, scripts, sysroot skeleton).
Step 'Staging repository payload content'
foreach ($dir in 'data', 'templates', 'licenses', 'ghidra_scripts', 'patches', 'forks', 'sysroot') {
    $from = Join-Path $Root "payload\$dir"
    if (Test-Path $from) {
        $to = Join-Path $Stage $dir
        New-Item -ItemType Directory -Force $to | Out-Null
        Copy-Item -Recurse -Force (Join-Path $from '*') $to
    }
}

# 2. Built workspace binaries.
Step 'Staging built binaries'
New-Item -ItemType Directory -Force (Join-Path $Stage 'bin') | Out-Null
foreach ($exe in 'makingrest-wb.exe', 'makingrest-agent.exe') {
    $from = Join-Path $Root "target\release\$exe"
    if (Test-Path $from) {
        Copy-Item -Force $from (Join-Path $Stage "bin\$exe")
    } elseif (-not $AllowMissing) {
        throw "missing $from; build makingrest-workbench and makingrest-remote first"
    }
}
$builtCheat = Join-Path $Root 'target\payload-build\cheat-engine'
if (Test-Path $builtCheat) {
    foreach ($sub in 'cheat-engine', 'cheat-engine-driver') {
        $from = Join-Path $builtCheat $sub
        if (Test-Path $from) {
            $to = Join-Path $Stage ("tools\" + $(if ($sub -eq 'cheat-engine') { 'cheat-engine' } else { 'cheat-engine-driver' }))
            New-Item -ItemType Directory -Force $to | Out-Null
            Copy-Item -Recurse -Force (Join-Path $from '*') $to
        }
    }
}

# 3. Pins as JSON, then download/extract every non-built row with a URL.
$pinsJson = & $Wb payload pins --pins $pinsPath
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload pins failed' }
$pins = $pinsJson | ConvertFrom-Json

function Get-Sha256($path) {
    if (-not (Test-Path $path)) { return $null }
    return (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
}

function Strip-Prefix($dir, $count) {
    $current = $dir
    for ($i = 0; $i -lt [int]$count; $i++) {
        $entries = @(Get-ChildItem -Force $current)
        if ($entries.Count -eq 1 -and $entries[0].PSIsContainer) {
            $current = $entries[0].FullName
        } else {
            break
        }
    }
    return $current
}

foreach ($prop in $pins.entries.PSObject.Properties) {
    $id = $prop.Name
    $pin = $prop.Value
    if ($pin.built) { continue }
    if (-not $pin.url) { continue }
    $target = Join-Path $Stage $pin.path
    if ($SkipDownloads) { continue }
    $archiveName = if ($pin.archive) { $pin.archive } else { Split-Path -Leaf $pin.url }
    $archive = Join-Path $Cache $archiveName
    if (-not (Test-Path $archive)) {
        Step "Downloading $id ($archiveName)"
        Invoke-WebRequest -Uri $pin.url -OutFile $archive -UseBasicParsing
    }
    if ($pin.sha256) {
        $actual = Get-Sha256 $archive
        if ($actual -ne $pin.sha256.ToLower()) { throw "$id archive hash mismatch: expected $($pin.sha256), got $actual" }
    }
    New-Item -ItemType Directory -Force (Split-Path -Parent $target) | Out-Null
    $ext = [IO.Path]::GetExtension($archiveName).ToLower()
    if ($ext -eq '.zip') {
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ('mr-extract-' + [guid]::NewGuid())
        Expand-Archive -Path $archive -DestinationPath $tmp -Force
        $src = Strip-Prefix $tmp $pin.strip
        if ($pin.kind -eq 'file') {
            Copy-Item -Force (Join-Path $src '*') $target
        } else {
            if (Test-Path $target) { Remove-Item -Recurse -Force $target }
            New-Item -ItemType Directory -Force $target | Out-Null
            Copy-Item -Recurse -Force (Join-Path $src '*') $target
        }
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    } elseif ($ext -eq '.exe') {
        if ($pin.kind -eq 'file') {
            Copy-Item -Force $archive $target
        } else {
            # LLVM's NSIS installer supports /S /D=<dir> for a silent unpack.
            Step "Extracting $id with its installer"
            $proc = Start-Process -FilePath $archive -ArgumentList @('/S', "/D=$target") -Wait -PassThru
            if ($proc.ExitCode -ne 0) { throw "$id installer exited $($proc.ExitCode)" }
        }
    } else {
        # .tar.xz / .tar.gz / .xz / .gz: bsdtar in System32 handles all of these.
        if ($pin.kind -eq 'file') {
            Copy-Item -Force $archive $target
        } else {
            New-Item -ItemType Directory -Force $target | Out-Null
            & $sevenZip -xf $archive -C $target
            if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $archive" }
            if ([int]$pin.strip -gt 0) {
                $inner = Strip-Prefix $target $pin.strip
                if ($inner -ne $target) {
                    Get-ChildItem -Force $inner | Move-Item -Destination $target -Force
                }
            }
        }
    }
}

# 4. Sign payload executables before hashing.
if ($env:MAKINGREST_SIGN_COMMAND) {
    Step 'Signing payload executables'
    $candidates = @()
    $candidates += Get-ChildItem (Join-Path $Stage 'bin') -Filter '*.exe' -ErrorAction SilentlyContinue
    $cheat = Join-Path $Stage 'tools\cheat-engine\makingrest-ce.exe'
    if (Test-Path $cheat) { $candidates += Get-Item $cheat }
    foreach ($file in $candidates) {
        $cmd = $env:MAKINGREST_SIGN_COMMAND.Replace('%1', '"' + $file.FullName + '"')
        & (Join-Path $env:SystemRoot 'System32\cmd.exe') /c $cmd
        if ($LASTEXITCODE -ne 0) { throw "signing $($file.FullName) failed with $LASTEXITCODE" }
    }
}

# 5. Manifest last, so every hash describes the final staged bytes.
Step 'Writing payload manifest'
$manifestArgs = @('payload', 'manifest', '--pins', $pinsPath, '--stage', $Stage, '--out', (Join-Path $Stage 'manifest.json'), '--version', $Version)
if ($AllowMissing) { $manifestArgs += '--allow-missing' }
& $Wb @manifestArgs
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload manifest failed' }
Write-Host "payload staged at $Stage"
