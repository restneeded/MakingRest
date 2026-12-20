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
if (-not $Version) { $Version = '1.0.0' }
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
    $cheatStage = Join-Path $Stage 'tools\cheat-engine'
    if (Test-Path $cheatStage) {
        $drop = @(
            'Cheat Engine.exe', 'cheatengine-i386.exe', 'cheatengine-i386.exe.sig',
            'cheatengine-x86_64.exe', 'cheatengine-x86_64.exe.sig',
            'cheatengine-x86_64-SSE4-AVX2.exe', 'cheatengine-x86_64-SSE4-AVX2.exe.sig',
            'gtutorial-i386.exe', 'gtutorial-x86_64.exe', 'Tutorial-x86_64.exe',
            'Tutorial-i386.cepack', 'unins000.exe', 'unins000.dat', 'unins000.msg',
            'windowsrepair.exe', 'ceregreset.exe', 'Kernelmoduleunloader.exe',
            'DotNetDataCollector32.exe', 'DotNetDataCollector64.exe', 'CheatEngine.chm',
            'allochook-i386.dll', 'ced3d10hook.dll', 'ced3d9hook.dll', 'd3dhook.dll',
            'libipt-32.dll', 'libmikmod32.dll', 'lua53-32.dll', 'luaclient-i386.dll',
            'vehdebug-i386.dll', 'winhook-i386.dll', 'dbk32.cepack',
            'tcc32-32.dll', 'tcc32-64.dll', 'tcc64-32.dll', 'tcc64-arm64.dll',
            'tcc32-arm64.dll', 'tcc32-32-linux.dll', 'tcc32-64-linux.dll',
            'tcc32-arm-linux.dll', 'tcc32-arm64-linux.dll', 'tcc64-32-linux.dll',
            'tcc64-64-linux.dll', 'tcc64-arm-linux.dll', 'tcc64-arm64-linux.dll',
            'vmdisk.img', 'vmdisk.img.sig'
        )
        foreach ($name in $drop) { Remove-Item -Force (Join-Path $cheatStage $name) -ErrorAction SilentlyContinue }
        Remove-Item -Recurse -Force (Join-Path $cheatStage 'win32') -ErrorAction SilentlyContinue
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

function Find-7Zip {
    $candidates = @()
    $cmd = Get-Command 7z.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates += @(
        (Join-Path $env:ProgramFiles '7-Zip\7z.exe'),
        (Join-Path ${env:ProgramFiles(x86)} '7-Zip\7z.exe'),
        'C:\Program Files\7-Zip\7z.exe'
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path $candidate)) { return $candidate }
    }
    throw '7-Zip (7z.exe) is needed to unpack raw .xz payload archives'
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
    if ($id -eq 'rea') {
        # npm packs rea-agents with its bundled dependencies under package/node_modules.
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ('mr-extract-' + [guid]::NewGuid())
        New-Item -ItemType Directory -Force $tmp | Out-Null
        & $sevenZip -xf $archive -C $tmp
        if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $archive" }
        $pkg = Join-Path $tmp 'package'
        if (-not (Test-Path $pkg)) { throw "$archive has no package folder" }
        $reaTarget = Join-Path $Stage 'tools\rea\node_modules\rea-agents'
        if (Test-Path $reaTarget) { Remove-Item -Recurse -Force $reaTarget }
        New-Item -ItemType Directory -Force $reaTarget | Out-Null
        Copy-Item -Recurse -Force (Join-Path $pkg '*') $reaTarget
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
        continue
    }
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
        } elseif ($id -eq 'llvm') {
            # Unpack only the compiler, linker, and resource directory. Running the NSIS
            # installer silently is slower and can run bundled third-party offers.
            $zip7 = Find-7Zip
            if (Test-Path $target) { Remove-Item -Recurse -Force $target }
            New-Item -ItemType Directory -Force $target | Out-Null
            $major = ($pin.version -split '\.')[0]
            & $zip7 x -y "-o$target" $archive 'bin\clang++.exe' 'bin\lld-link.exe' "lib\clang\$major\include\*" "lib\clang\$major\lib\windows\clang_rt.builtins-x86_64.lib" | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to extract $archive" }
        } else {
            # Other NSIS installers support /S /D=<dir> for a silent unpack.
            Step "Extracting $id with its installer"
            $proc = Start-Process -FilePath $archive -ArgumentList @('/S', "/D=$target") -Wait -PassThru
            if ($proc.ExitCode -ne 0) { throw "$id installer exited $($proc.ExitCode)" }
        }
    } elseif ($ext -eq '.xz') {
        # Raw single-file xz (for example frida-inject.exe.xz); bsdtar needs a tar stream.
        $zip7 = Find-7Zip
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ('mr-extract-' + [guid]::NewGuid())
        New-Item -ItemType Directory -Force $tmp | Out-Null
        & $zip7 x -y "-o$tmp" $archive | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to extract $archive" }
        $file = Get-ChildItem $tmp -File | Select-Object -First 1
        if (-not $file) { throw "$archive produced no file" }
        if ($pin.kind -eq 'file') {
            Copy-Item -Force $file.FullName $target
        } else {
            New-Item -ItemType Directory -Force $target | Out-Null
            Copy-Item -Force $file.FullName (Join-Path $target (Split-Path -Leaf $pin.entry))
        }
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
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
    if ($id -eq 'llvm') {
        # Ship only the driver, linker, and clang resource directory the build helper uses;
        # the full LLVM install is over 2 GB of extra tools, docs, and python bindings.
        $llvmBin = Join-Path $target 'bin'
        Get-ChildItem $llvmBin -File | Where-Object { $_.Name -notin @('clang++.exe', 'lld-link.exe') } | Remove-Item -Force
        foreach ($sub in 'include', 'libexec', 'share') {
            Remove-Item -Recurse -Force (Join-Path $target $sub) -ErrorAction SilentlyContinue
        }
        $llvmLib = Join-Path $target 'lib'
        if (Test-Path $llvmLib) {
            Get-ChildItem $llvmLib -Force | Where-Object { $_.Name -ne 'clang' } | Remove-Item -Recurse -Force
        }
    }
    if ($id -eq 'ghidra') {
        # Keep headless decompilation and xrefs, drop bundled documentation, sample
        # language type data, optional extensions, and unused debugger agent data.
        foreach ($rel in 'docs', 'Ghidra\Debug\Debugger-agent-dbgeng', 'Ghidra\Features\Base\data\typeinfo\golang') {
            Remove-Item -Recurse -Force (Join-Path $target $rel) -ErrorAction SilentlyContinue
        }
        Get-ChildItem (Join-Path $target 'Ghidra\Features\FunctionID\data') -Filter '*.fidbf' -ErrorAction SilentlyContinue | Remove-Item -Force
        Get-ChildItem (Join-Path $target 'Extensions\Ghidra') -Filter '*.zip' -ErrorAction SilentlyContinue | Remove-Item -Force
    }
    if ($id -eq 'jdk') {
        foreach ($rel in 'lib\src.zip', 'lib\ct.sym') { Remove-Item -Force (Join-Path $target $rel) -ErrorAction SilentlyContinue }
    }
    if ($id -eq 'node') {
        Remove-Item -Recurse -Force (Join-Path $target 'node_modules') -ErrorAction SilentlyContinue
    }
    if ($id -eq 'x64dbg') {
        foreach ($rel in 'release\x32', 'release\translations', 'release\themes', 'pluginsdk') {
            Remove-Item -Recurse -Force (Join-Path $target $rel) -ErrorAction SilentlyContinue
        }
    }
    if ($id -eq 'dnspyex') {
        $langs = 'cs', 'de', 'es', 'es-ES', 'fa', 'fr', 'hu', 'it', 'pt-BR', 'pt-PT', 'ru', 'tr', 'uk', 'vi', 'zh-CN'
        foreach ($lang in $langs) { Remove-Item -Recurse -Force (Join-Path $target "bin\$lang") -ErrorAction SilentlyContinue }
    }
}

# 4. Sysroot headers and import libs from the installed Windows SDK + MSVC tools.
Step 'Staging the Windows x64 sysroot'
$sysrootOut = Join-Path $Stage 'sysroot\win-x64'
$sysrootScript = Join-Path $PSScriptRoot 'build-sysroot.ps1'
& (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $sysrootScript -Out $sysrootOut
if ($LASTEXITCODE -ne 0) { throw 'build-sysroot failed' }

# 5. Sign payload executables before hashing.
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

# 6. Manifest last, so every hash describes the final staged bytes.
Step 'Writing payload manifest'
$manifestArgs = @('payload', 'manifest', '--pins', $pinsPath, '--stage', $Stage, '--out', (Join-Path $Stage 'manifest.json'), '--version', $Version)
if ($AllowMissing) { $manifestArgs += '--allow-missing' }
& $Wb @manifestArgs
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload manifest failed' }
Write-Host "payload staged at $Stage"
