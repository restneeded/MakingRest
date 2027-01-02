# Stages the bundled payload and writes manifest.json.
#
#   pwsh scripts/build-payload.ps1 [-Root <repo>] [-Stage <dir>] [-Cache <dir>]
#                                  [-Wb <makingrest-wb.exe>] [-Version <x>]
#                                  [-SkipDownloads] [-AllowMissing]
#
# Downloads are cached by archive name in -Cache and always verified against the exact
# size and SHA-256 in pins.toml. -SkipDownloads reuses extracted pin assets while refreshing
# built content and removing retired paths. Signing runs BEFORE manifest generation.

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
if (-not $Version) {
    $versionLine = Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version = "([^"]+)"' | Select-Object -First 1
    if (-not $versionLine) { throw 'workspace version missing from Cargo.toml' }
    $Version = $versionLine.Matches[0].Groups[1].Value
}
$pinsPath = Join-Path $Root 'payload\pins.toml'
$sevenZip = Join-Path $env:SystemRoot 'System32\tar.exe'
$regExe = Join-Path $env:SystemRoot 'System32\reg.exe'
# Start from a clean stage so tools removed from the payload (REA, Node) cannot survive
# in a reused stage folder.
if (-not $SkipDownloads -and (Test-Path $Stage)) { Remove-Item -Recurse -Force $Stage }
New-Item -ItemType Directory -Force $Stage, $Cache | Out-Null
foreach ($stale in 'tools\rea', 'tools\node', 'lib\lief', 'lib\capstone', 'tools\x64dbg',
    'data\engine-signatures.toml') {
    Remove-Item -Recurse -Force (Join-Path $Stage $stale) -ErrorAction SilentlyContinue
}

function Step($text) { Write-Host "== $text" }

# 1. Repository content (data, templates, licenses, scripts, sysroot skeleton).
Step 'Staging repository payload content'
foreach ($dir in 'data', 'templates', 'licenses', 'patches', 'sysroot') {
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
foreach ($exe in 'makingrest-wb.exe', 'makingrest-agent.exe', 'makingrest-xhunter2-bridge.exe') {
    $from = Join-Path $Root "target\release\$exe"
    if (Test-Path $from) {
        Copy-Item -Force $from (Join-Path $Stage "bin\$exe")
    } elseif (-not $AllowMissing) {
        throw "missing $from; build makingrest-workbench and makingrest-remote first"
    }
}

# 3. Pins as JSON, then download/extract every non-built row with a URL.
$pinsJson = & $Wb payload pins --pins $pinsPath
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload pins failed' }
$pins = $pinsJson | ConvertFrom-Json
foreach ($id in 'makingrest-wb', 'makingrest-agent', 'makingrest-xhunter2-bridge', 'dma-templates') {
    $pin = $pins.entries.$id
    if ($pin -and $pin.version -and $pin.version -ne $Version) {
        throw "$id built pin version $($pin.version) does not match workspace $Version"
    }
}
foreach ($prop in $pins.entries.PSObject.Properties) {
    $pin = $prop.Value
    if ($pin.built -or -not $pin.url) { continue }
    if (-not $pin.sha256 -or $pin.sha256 -notmatch '^[0-9a-fA-F]{64}$') {
        throw "$($prop.Name) download pin needs a SHA-256"
    }
    if ($null -eq $pin.size -or [uint64]$pin.size -le 0) {
        throw "$($prop.Name) download pin needs an exact byte size"
    }
    if ($pin.url -match '(-latest(\.zip)?$|/Beta/|/refs/tags/|/master/|/main/)') {
        throw "$($prop.Name) download URL is not immutable: $($pin.url)"
    }
}

. (Join-Path $PSScriptRoot 'downloads.ps1')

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
    Save-Download $id $pin $pin.url $archive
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
    if ($id -eq 'dnspyex') {
        $langs = 'cs', 'de', 'es', 'es-ES', 'fa', 'fr', 'hu', 'it', 'pt-BR', 'pt-PT', 'ru', 'tr', 'uk', 'vi', 'zh-CN'
        foreach ($lang in $langs) { Remove-Item -Recurse -Force (Join-Path $target "bin\$lang") -ErrorAction SilentlyContinue }
        Remove-Item -Force (Join-Path $target 'dnSpy.exe') -ErrorAction SilentlyContinue
    }
}

# Built rows whose source is pinned. They are kept like downloads.
if (-not $SkipDownloads) {
    Step 'Building Cpp2IL'
    & (Join-Path $PSScriptRoot 'build-cpp2il.ps1') -Root $Root -Cache $Cache -Out (Join-Path $Stage $pins.entries.cpp2il.path)
    Step 'Putting together UnityPy'
    & (Join-Path $PSScriptRoot 'build-unitypy.ps1') -Root $Root -Cache $Cache -Out (Join-Path $Stage $pins.entries.unitypy.path)
    Step 'Building the RenderDoc capture reader'
    & (Join-Path $PSScriptRoot 'build-renderdoc.ps1') -Root $Root -Cache $Cache -Out (Join-Path $Stage $pins.entries.renderdoc.path)
}

# Debug symbols are never runtime dependencies, and the harness does not use GUI-only
# binaries. This runs after the downloads so freshly extracted tools are pruned too.
Get-ChildItem $Stage -Recurse -File -Include *.pdb,*.dbg,*.cer -ErrorAction SilentlyContinue | Remove-Item -Force
Remove-Item -Force (Join-Path $Stage 'tools\zircon\zircon-gui.exe') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $Stage 'tools\die\die.exe') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $Stage 'tools\die\diel.exe') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $Stage 'tools\dnspyex\dnSpy.exe') -ErrorAction SilentlyContinue

# 4. Aggregate upstream notices after pruning. Binary-only releases use the pinned
# notices checked into payload/licenses/upstream; every downloaded row must have one.
Step 'Checking and aggregating third-party notices'
$licenseStage = Join-Path $Stage 'licenses'
Copy-Item -Force (Join-Path $Root 'LICENSE') (Join-Path $licenseStage 'MakingRest-LICENSE.txt')
Copy-Item -Force (Join-Path $Root 'NOTICE') (Join-Path $licenseStage 'MakingRest-NOTICE.txt')
foreach ($prop in $pins.entries.PSObject.Properties) {
    $id = $prop.Name
    $pin = $prop.Value
    if ($pin.built -or -not $pin.url) { continue }
    $target = Join-Path $Stage $pin.path
    $found = @()
    if ((Test-Path $target) -and (Get-Item $target).PSIsContainer) {
        $targetRoot = (Get-Item $target).FullName.TrimEnd('\')
        $found = @(Get-ChildItem $targetRoot -Recurse -File -ErrorAction SilentlyContinue | Where-Object {
            $_.Name -match 'license|licence|copying|notice|eula|copyright'
        })
        if ($found.Count -gt 0) {
            Remove-Item -Recurse -Force (Join-Path $licenseStage $id) -ErrorAction SilentlyContinue
            foreach ($file in $found) {
                $relative = $file.FullName.Substring($targetRoot.Length).TrimStart('\')
                $destination = Join-Path (Join-Path $licenseStage $id) $relative
                New-Item -ItemType Directory -Force (Split-Path -Parent $destination) | Out-Null
                Copy-Item -Force $file.FullName $destination
            }
        }
    }
    if ($found.Count -eq 0) {
        $staticNotice = @(Get-ChildItem (Join-Path $Root 'payload\licenses\upstream') -File -Filter "$id-*" -ErrorAction SilentlyContinue)
        if ($staticNotice.Count -eq 0 -and -not $AllowMissing) {
            throw "$id has no redistributed license or required pinned notice"
        }
    }
}

# 5. Sysroot headers and import libs from the installed Windows SDK + MSVC tools.
Step 'Staging the Windows x64 sysroot'
$sysrootOut = Join-Path $Stage 'sysroot\win-x64'
$sysrootScript = Join-Path $PSScriptRoot 'build-sysroot.ps1'
& (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $sysrootScript -Out $sysrootOut
if ($LASTEXITCODE -ne 0) { throw 'build-sysroot failed' }

# 6. Sign payload executables before hashing.
if ($env:MAKINGREST_SIGN_COMMAND) {
    Step 'Signing payload executables'
    $candidates = @()
    $candidates += Get-ChildItem (Join-Path $Stage 'bin') -Filter '*.exe' -ErrorAction SilentlyContinue
    foreach ($file in $candidates) {
        $cmd = $env:MAKINGREST_SIGN_COMMAND.Replace('%1', '"' + $file.FullName + '"')
        & (Join-Path $env:SystemRoot 'System32\cmd.exe') /c $cmd
        if ($LASTEXITCODE -ne 0) { throw "signing $($file.FullName) failed with $LASTEXITCODE" }
    }
}

# 7. Manifest last, so every hash describes the final staged bytes.
Step 'Writing payload manifest'
$manifestArgs = @('payload', 'manifest', '--pins', $pinsPath, '--stage', $Stage, '--out', (Join-Path $Stage 'manifest.json'), '--version', $Version)
if ($AllowMissing) { $manifestArgs += '--allow-missing' }
& $Wb @manifestArgs
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload manifest failed' }
Write-Host "payload staged at $Stage"
