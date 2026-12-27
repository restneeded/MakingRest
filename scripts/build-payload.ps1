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
    'data\engine-signatures.toml', 'ghidra_scripts\makingrest\ExportSignatures.java',
    'bin\restdecomp.exe', 'licenses\upstream\restdecomp-blood-*') {
    Remove-Item -Recurse -Force (Join-Path $Stage $stale) -ErrorAction SilentlyContinue
}

function Step($text) { Write-Host "== $text" }

# 1. Repository content (data, templates, licenses, scripts, sysroot skeleton).
Step 'Staging repository payload content'
foreach ($dir in 'data', 'templates', 'licenses', 'ghidra_scripts', 'patches', 'sysroot') {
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
& (Join-Path $PSScriptRoot 'build-cheat-engine.ps1') -Root $Root -Out $builtCheat -Cache $Cache
if ($LASTEXITCODE -ne 0) { throw 'build-cheat-engine failed' }
foreach ($sub in 'cheat-engine', 'cheat-engine-driver') {
    $from = Join-Path $builtCheat $sub
    $to = Join-Path $Stage "tools\$sub"
    if (Test-Path $to) { Remove-Item -Recurse -Force $to }
    New-Item -ItemType Directory -Force $to | Out-Null
    Copy-Item -Recurse -Force (Join-Path $from '*') $to
}
$cheatStage = Join-Path $Stage 'tools\cheat-engine'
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
    'vmdisk.img', 'vmdisk.img.sig', 'cheatengine-x86_64.dbg', 'MakingRestDbk.pdb', 'MakingRestDbk.cer'
)
foreach ($name in $drop) { Remove-Item -Force (Join-Path $cheatStage $name) -ErrorAction SilentlyContinue }
Remove-Item -Recurse -Force (Join-Path $cheatStage 'win32') -ErrorAction SilentlyContinue

# 3. Pins as JSON, then download/extract every non-built row with a URL.
$pinsJson = & $Wb payload pins --pins $pinsPath
if ($LASTEXITCODE -ne 0) { throw 'makingrest-wb payload pins failed' }
$pins = $pinsJson | ConvertFrom-Json
foreach ($id in 'makingrest-wb', 'makingrest-agent', 'dma-templates') {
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

function Get-Sha256($path) {
    if (-not (Test-Path $path)) { return $null }
    return (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
}

function Test-DownloadCache($id, $pin, $path) {
    if (-not (Test-Path $path)) { return $false }
    $length = (Get-Item $path).Length
    if ($length -ne [uint64]$pin.size) {
        Write-Warning "$id cached archive size mismatch: expected $($pin.size), got $length"
        return $false
    }
    $actual = Get-Sha256 $path
    if ($actual -ne $pin.sha256.ToLower()) {
        Write-Warning "$id cached archive hash mismatch: expected $($pin.sha256), got $actual"
        return $false
    }
    return $true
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
    throw '7-Zip (7z.exe) is needed to unpack .xz and .7z payload archives'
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
    if (-not (Test-DownloadCache $id $pin $archive)) {
        if (Test-Path $archive) { Remove-Item -Force $archive }
        Step "Downloading $id ($archiveName)"
        $downloadArgs = @{ Uri = $pin.url; OutFile = $archive; UseBasicParsing = $true }
        if ($pin.url -match '^https://api\.github\.com/') {
            $downloadArgs.Headers = @{ Accept = 'application/octet-stream'; 'X-GitHub-Api-Version' = '2022-11-28' }
        }
        Invoke-WebRequest @downloadArgs
    }
    if (-not (Test-DownloadCache $id $pin $archive)) {
        throw "$id downloaded archive size or SHA-256 mismatch"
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
    if ($id -eq 'jdk') {
        foreach ($rel in 'lib\src.zip', 'lib\ct.sym') { Remove-Item -Force (Join-Path $target $rel) -ErrorAction SilentlyContinue }
    }
    if ($id -eq 'dnspyex') {
        $langs = 'cs', 'de', 'es', 'es-ES', 'fa', 'fr', 'hu', 'it', 'pt-BR', 'pt-PT', 'ru', 'tr', 'uk', 'vi', 'zh-CN'
        foreach ($lang in $langs) { Remove-Item -Recurse -Force (Join-Path $target "bin\$lang") -ErrorAction SilentlyContinue }
        Remove-Item -Force (Join-Path $target 'dnSpy.exe') -ErrorAction SilentlyContinue
    }
}

# Ghidra only runs headless here, for decompilation, xrefs and the function IDs below. Drop its
# documentation, optional extensions, Go type data, debugger, server, Python bridge, and the
# program comparison features. The modules left do not use these. A reused stage has them trimmed too.
$ghidra = Join-Path $Stage $pins.entries.ghidra.path
foreach ($rel in 'docs', 'server', 'Ghidra\Debug', 'Ghidra\Features\Base\data\typeinfo\golang',
    'Ghidra\Features\BSim', 'Ghidra\Features\BSimFeatureVisualizer', 'Ghidra\Features\GhidraServer',
    'Ghidra\Features\PyGhidra', 'Ghidra\Features\VersionTracking', 'Ghidra\Features\VersionTrackingBSim') {
    $unused = Join-Path $ghidra $rel
    if (Test-Path $unused) { Remove-Item -Recurse -Force $unused }
}
Get-ChildItem (Join-Path $ghidra 'Extensions\Ghidra') -Filter '*.zip' -ErrorAction SilentlyContinue | Remove-Item -Force

# Ghidra's function ID databases name the Visual C++ runtime inside a program. They end with
# 2019, so one for the Visual Studio of the sysroot is made of its static libraries. There is
# none for MinGW, so those are made of its libraries. Another GCC compiles most functions to
# other code, and so does the same one with other options, so there are several:
# - Up to 14 those of mingw-builds, which Rust distributes for its GNU target in small archives.
# - For 15 and 16 those of MSYS2, which deletes old packages, but the SDK of Git for Windows is
#   a repository with the files in them. And those of mingw-builds itself.
# All of these stay available. Databases with the same name are one, which has a function that is
# the same in several libraries once. Only hashes and names of the functions end up in the
# payload. Making the databases takes minutes and is cached. Then only the release libraries are
# kept. Both take the extracted Ghidra and JDK.
$minGwLibraries = @(
    @{ name = 'mingw6'; arch = 'x64'; archive = 'rust-mingw-1.45.0-x86_64-pc-windows-gnu.tar.xz'; size = 4401628
       sha256 = 'b88f64ee659df98434c024d7d47659a4649fcdd41956f71077c9652f7829ba14' }
    @{ name = 'mingw6'; arch = 'x86'; archive = 'rust-mingw-1.45.0-i686-pc-windows-gnu.tar.xz'; size = 4175660
       sha256 = '05dfa3e4ba44d448d446acd55f7d81bafcf3b786f5d7359c94eceb60b0484e59' }
    @{ name = 'mingw12'; arch = 'x64'; archive = 'rust-mingw-1.76.0-x86_64-pc-windows-gnu.tar.xz'; size = 4889740
       sha256 = 'a0d577150deefe8989a4f6f0ef47f4900ad8ea664507e2bab0d89301b39d60d8' }
    @{ name = 'mingw12'; arch = 'x86'; archive = 'rust-mingw-1.76.0-i686-pc-windows-gnu.tar.xz'; size = 4840252
       sha256 = '2abcb775a285a8c0bed0c7e425b435b27e8f98024909a0435b38e38f02b1f8d6' }
    @{ name = 'mingw14'; arch = 'x64'; archive = 'rust-mingw-1.92.0-x86_64-pc-windows-gnu.tar.xz'; size = 5471412
       sha256 = '2487737162915cf6f5addec5e3c472ed89e801bf163c6f6733d87806af44294e' }
    @{ name = 'mingw14'; arch = 'x86'; archive = 'rust-mingw-1.92.0-i686-pc-windows-gnu.tar.xz'; size = 5479208
       sha256 = '28b310203eeb6b9783edca5068167598bcbf6f0206a9015d19de539dfea359de' }
    @{ name = 'mingw16'; arch = 'x64'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-64/a180b0a9429550f1b8154e57304536779b78f152/mingw64/lib'
       gcc = 'gcc/x86_64-w64-mingw32/15.2.0'; sha256 = '71fd8599b4b30fa6ad464f5d3dc4278fec2d2e480098cd279c6ce3a5d470a2a3' }
    @{ name = 'mingw16'; arch = 'x86'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-32/822858ae4ad19bee9b7d28be4dc2ae2f8c68ad97/mingw32/lib'
       gcc = 'gcc/i686-w64-mingw32/15.2.0'; sha256 = 'c354d7cd061535b2131ee3381a03c89e0225b8cc74de7c7c964ca9824029a5e9' }
    @{ name = 'mingw16'; arch = 'x64'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-64/66f282cf2a60c1719162b8bfd89c54592dc673a9/ucrt64/lib'
       gcc = 'gcc/x86_64-w64-mingw32/16.2.0'; sha256 = '6d3008148fb1da0daa2b7ed5b09b5167b3ecf7e886f3618258f1c4d12065c84a' }
    @{ name = 'mingw16'; arch = 'x86'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-32/1ea5a6da6ab85611dd6bdaa0c01eea68a936978f/mingw32/lib'
       gcc = 'gcc/i686-w64-mingw32/16.2.0'; sha256 = '46e976cdca56e342cb976f9c73a09475c49720347dec37600957a521dd10f883' }
    @{ name = 'mingw16'; arch = 'x64'; archive = 'x86_64-15.2.0-release-posix-seh-msvcrt-rt_v13-rev1.7z'; size = 103355261
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/15.2.0-rt_v13-rev1'
       sha256 = 'cd21f5b1fd07ca87aa02c6c48537eb8791a441393ca03f1b88ebce53987512c1' }
    @{ name = 'mingw16'; arch = 'x86'; archive = 'i686-15.2.0-release-posix-dwarf-msvcrt-rt_v13-rev1.7z'; size = 103657914
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/15.2.0-rt_v13-rev1'
       sha256 = '5ca81788dfede89c76d0ce0b55d73aa305c1583a974c4036c238d94d00bffb37' }
    @{ name = 'mingw16'; arch = 'x64'; archive = 'x86_64-16.2.0-release-posix-seh-ucrt-rt_v14-rev1.7z'; size = 107890935
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/16.2.0-rt_v14-rev1'
       sha256 = '26788998d615856a915e1eeacb0854fce87bc608fa9a0c16f96bcbfdcf3415c0' }
    @{ name = 'mingw16'; arch = 'x86'; archive = 'i686-16.2.0-release-posix-dwarf-ucrt-rt_v14-rev1.7z'; size = 109438620
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/16.2.0-rt_v14-rev1'
       sha256 = 'f060413ae25d008797a50670b3a5c44055ab3e99af9bbe595135e29c71f9ac6a' }
)
$minGwFiles = 'libgcc.a', 'libgcc_eh.a', 'libstdc++.a', 'libmingw32.a', 'libmingwex.a', 'libmsvcrt.a', 'libpthread.a'
# The archives for Rust have no startup code, and only one C runtime.
$minGwMoreFiles = 'libucrt.a', 'crt2.o', 'dllcrt2.o'
# The files of a commit of Git for Windows. They are pinned together, by the hash of their hashes.
function Get-SdkLibraries($Pin) {
    $repository, $commit = $Pin.url.Split('/')[4, 5]
    $folder = Join-Path $Cache "$repository-$($commit.Substring(0, 12))"
    $files = @($minGwFiles + $minGwMoreFiles | ForEach-Object { Join-Path $folder $_ })
    foreach ($attempt in 'cached', 'downloaded') {
        if ($attempt -eq 'downloaded') {
            New-Item -ItemType Directory -Force $folder | Out-Null
            foreach ($file in $files) {
                $leaf = Split-Path -Leaf $file
                $path = if ($leaf.StartsWith('libgcc')) { "$($Pin.gcc)/$leaf" } else { $leaf.Replace('+', '%2B') }
                Invoke-WebRequest -Uri "$($Pin.url)/$path" -OutFile $file -UseBasicParsing
            }
        }
        $hashes = @($files | ForEach-Object { Get-Sha256 $_ }) -join ','
        $sha = [Security.Cryptography.SHA256]::Create()
        $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($hashes))).Replace('-', '')
        if ($hash -eq $Pin.sha256) { return $files }
    }
    throw "the libraries of $($Pin.url) do not have the pinned hash"
}
function Get-ArchiveLibraries($Pin) {
    $archive = Join-Path $Cache $Pin.archive
    $url = if ($Pin.url) { $Pin.url } else { 'https://static.rust-lang.org/dist' }
    if (-not (Test-DownloadCache $Pin.name $Pin $archive)) {
        Invoke-WebRequest -Uri "$url/$($Pin.archive)" -OutFile $archive -UseBasicParsing
        if (-not (Test-DownloadCache $Pin.name $Pin $archive)) { throw "$($Pin.archive) size or SHA-256 mismatch" }
    }
    $names = if ($Pin.url) { $minGwFiles + $minGwMoreFiles } else { $minGwFiles }
    $folder = Join-Path $Cache "libraries-$($Pin.sha256.Substring(0, 12))"
    Remove-Item -Recurse -Force $folder -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $folder | Out-Null
    # Not with the tar of Windows: that of Windows Server 2022 cannot read these on its own, and
    # hangs with the xz it finds in the PATH.
    $zip7 = Find-7Zip
    $packed = $archive
    if ($archive.EndsWith('.tar.xz')) {
        & $zip7 x -y "-o$folder" $archive | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to extract $archive" }
        $packed = Join-Path $folder ([IO.Path]::GetFileNameWithoutExtension($archive))
    }
    & $zip7 x -y -r "-o$folder" $packed @names | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to extract $packed" }
    if ($packed -ne $archive) { Remove-Item -Force $packed }
    foreach ($name in $names) {
        $library = @(Get-ChildItem $folder -Recurse -File | Where-Object { $_.Name -eq $name })
        if ($library.Count -ne 1) { throw "$($Pin.archive) has no $name" }
        $library[0].FullName
    }
}
$functionIds = Join-Path $Stage 'tools\ghidra\Ghidra\Features\FunctionID\data'
function Invoke-FunctionIdScript([string]$Script, [string[]]$Arguments, [string]$Done) {
    $project = Join-Path ([IO.Path]::GetTempPath()) ('mr-fid-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Force $project | Out-Null
    $previousJava = $env:JAVA_HOME
    $env:JAVA_HOME = Join-Path $Stage 'tools\jdk'
    try {
        $log = & {
            $ErrorActionPreference = 'Continue'
            & (Join-Path $Stage 'tools\ghidra\support\analyzeHeadless.bat') $project ids -preScript $Script @Arguments -scriptPath (Join-Path $PSScriptRoot 'ghidra') 2>&1 | ForEach-Object { "$_" }
        }
    } finally {
        $env:JAVA_HOME = $previousJava
        Remove-Item -Recurse -Force $project -ErrorAction SilentlyContinue
    }
    $log | Select-String -CaseSensitive '> (TRIMMED|BUILT) (.*?)( \(GhidraScript\))?\s*$' | ForEach-Object {
        Write-Host "  $($_.Matches[0].Groups[1].Value.ToLowerInvariant()) $($_.Matches[0].Groups[2].Value)"
    }
    # Ghidra exits with 0 even when a script fails.
    if (-not ($log | Select-String -Quiet -CaseSensitive "> $Done")) {
        throw "$Script failed:`n$($log | Select-Object -Last 30 | Out-String)"
    }
}
# Adds a database, made of the libraries `$List` returns unless one of the same `$Inputs` is cached.
function Add-FunctionIds([string]$Name, [string]$Arch, [string[]]$Inputs, [scriptblock]$List) {
    Step "Making the $Name function ID database for $Arch"
    $script = Get-FileHash -Algorithm SHA256 (Join-Path $PSScriptRoot 'ghidra\BuildFunctionIds.java')
    $hashes = @($pins.entries.ghidra.sha256, $script.Hash) + $Inputs
    $sha = [Security.Cryptography.SHA256]::Create()
    $key = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($hashes -join ','))).Replace('-', '').Substring(0, 16)
    $cached = Join-Path $Cache "${Name}_$Arch-$key.fidbf"
    if (-not (Test-Path $cached)) {
        # Paths with parentheses do not survive analyzeHeadless.bat, so they go in a file.
        $file = Join-Path $Cache "${Name}_$Arch-libraries.txt"
        [IO.File]::WriteAllLines($file, [string[]](& $List))
        Invoke-FunctionIdScript 'BuildFunctionIds.java' @($functionIds, $Name, $Arch, $file) 'BUILT ALL'
        Move-Item -Force (Join-Path $Cache "${Name}_$Arch.fidbf") $cached
    }
    Copy-Item -Force $cached (Join-Path $functionIds "${Name}_$Arch.fidbf")
}
if (Test-Path $functionIds) {
    if (-not $SkipDownloads) {
        . (Join-Path $PSScriptRoot 'find-msvc.ps1')
        $msvc = Find-Msvc
        foreach ($arch in 'x64', 'x86') {
            $msvcLib = Join-Path $msvc.MsvcRoot "lib\$arch"
            $libraries = @('libcmt', 'libvcruntime', 'libcpmt', 'libconcrt' | ForEach-Object { Join-Path $msvcLib "$_.lib" })
            $libraries += Join-Path $msvc.KitsRoot "Lib\$($msvc.KitsVersion.Name)\ucrt\$arch\libucrt.lib"
            foreach ($library in $libraries) {
                if (-not (Test-Path $library)) { throw "$library was not found; install the Visual Studio 2022 C++ build tools" }
            }
            $hashes = @($libraries | ForEach-Object { (Get-FileHash -Algorithm SHA256 $_).Hash })
            Add-FunctionIds 'vs2022' $arch $hashes { $libraries }
        }
        foreach ($group in $minGwLibraries | Group-Object { "$($_.name) $($_.arch)" }) {
            Add-FunctionIds $group.Group[0].name $group.Group[0].arch @($group.Group | ForEach-Object { $_.sha256 }) {
                foreach ($pin in $group.Group) {
                    if ($pin.archive) { Get-ArchiveLibraries $pin } else { Get-SdkLibraries $pin }
                }
            }
        }
        Step 'Trimming the function ID databases'
        Invoke-FunctionIdScript 'TrimFunctionIds.java' @($functionIds) 'TRIMMED ALL'
    }
    foreach ($name in @('vs2019_x64', 'vs2019_x86', 'vs2022_x64', 'vs2022_x86') + @($minGwLibraries | ForEach-Object { "$($_.name)_$($_.arch)" })) {
        if (-not (Test-Path (Join-Path $functionIds "$name.fidbf"))) {
            throw "$functionIds has no $name.fidbf; stage the payload without -SkipDownloads"
        }
    }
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
$cheatLicense = Join-Path $Stage 'tools\cheat-engine\license.txt'
if (Test-Path $cheatLicense) {
    New-Item -ItemType Directory -Force (Join-Path $licenseStage 'cheat-engine') | Out-Null
    Copy-Item -Force $cheatLicense (Join-Path $licenseStage 'cheat-engine\license.txt')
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
    $cheat = Join-Path $Stage 'tools\cheat-engine\makingrest-ce.exe'
    if (Test-Path $cheat) { $candidates += Get-Item $cheat }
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
