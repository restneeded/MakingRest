# Makes the function ID databases with which the bundled Ghidra names the C++ runtime in a program.
#
#   pwsh scripts/build-function-ids.ps1 [-Names vs2022,mingw16] [-Cache <dir>] [-Parallel <n>]
#                                       [-Ghidra <dir> -Jdk <dir> [-Install]]
#   pwsh scripts/build-function-ids.ps1 [-Names ...] -Plan
#   pwsh scripts/build-function-ids.ps1 [-Names ...] -LibrariesOnly
#
# Ghidra's own databases end with Visual Studio 2019, so vs2022 is made of the static libraries
# of the Visual Studio the sysroot is from. Those for MinGW are made of the libraries in
# function-id-libraries.ps1. Only hashes and names of functions end up in a database.
#
# Making them takes minutes each, so a database is cached under a key of all that goes into it:
# the pinned Ghidra, BuildFunctionIds.java, and the libraries. Those that are not cached are made
# at the same time, as many as the memory and processors allow or -Parallel says. When one fails,
# the others are still finished and cached before this script fails.
#
# -Plan only returns the databases with their keys. -LibrariesOnly only downloads the pinned
# MinGW libraries, for the live Ghidra tests. -Install puts the databases into -Ghidra and trims
# them all. -Ghidra has to be freshly extracted; without it the pinned one is unpacked for the
# time of the build.

param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Cache = '',
    [string[]]$Names = @(),
    [string]$Ghidra = '',
    [string]$Jdk = '',
    [int]$Parallel = 0,
    [switch]$Install,
    [switch]$Plan,
    [switch]$LibrariesOnly,
    [string]$LibraryPins = (Join-Path $PSScriptRoot 'function-id-libraries.ps1')
)

$ErrorActionPreference = 'Stop'
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
# With pwsh -File, a list is one string.
$Names = @($Names | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ([bool]$Ghidra -ne [bool]$Jdk) { throw 'pass both -Ghidra and -Jdk, or neither' }
if ($Install -and -not $Ghidra) { throw '-Install needs -Ghidra and -Jdk' }
. (Join-Path $PSScriptRoot 'downloads.ps1')
New-Item -ItemType Directory -Force $Cache | Out-Null
$Cache = (Resolve-Path $Cache).Path
$scripts = Join-Path $PSScriptRoot 'ghidra'
# Everything unfinished goes here. It is in the cache for a finished database to be moved.
$work = Join-Path $Cache ('building-' + [guid]::NewGuid().ToString('N').Substring(0, 12))

# --- What there is to make ---

$minGwFiles = 'libgcc.a', 'libgcc_eh.a', 'libstdc++.a', 'libmingw32.a', 'libmingwex.a', 'libmsvcrt.a', 'libpthread.a'
# The archives for Rust have no startup code, and only one C runtime.
$minGwMoreFiles = 'libucrt.a', 'crt2.o', 'dllcrt2.o'

function Get-TextHash([string]$Text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($Text))).Replace('-', '')
}

# A download of pins.toml. The workbench reads that file for build-payload.ps1, but is not built
# yet where only the databases are made.
function Get-Pin([string]$Id) {
    $pin = @{}
    $inside = $false
    foreach ($line in Get-Content (Join-Path $Root 'payload\pins.toml')) {
        if ($line -match '^\s*\[') { $inside = $line.Trim() -eq "[entries.$Id]" }
        elseif ($inside -and $line -match '^\s*(url|archive|sha256|size)\s*=\s*"?([^"]+?)"?\s*$') { $pin[$Matches[1]] = $Matches[2] }
    }
    foreach ($field in 'url', 'archive', 'sha256', 'size') {
        if (-not $pin[$field]) { throw "payload\pins.toml has no $field for $Id" }
    }
    $pin
}

$sources = New-Object System.Collections.Generic.List[object]
if (-not $Names -or $Names -contains 'vs2022') {
    if (-not $LibrariesOnly) {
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
            $sources.Add(@{ name = 'vs2022'; arch = $arch; inputs = $hashes; libraries = $libraries; pins = @() })
        }
    }
}
foreach ($group in & $LibraryPins | Group-Object { "$($_.name) $($_.arch)" }) {
    $first = $group.Group[0]
    if ($Names -and $Names -notcontains $first.name) { continue }
    $sources.Add(@{ name = $first.name; arch = $first.arch; inputs = @($group.Group | ForEach-Object { $_.sha256 }); libraries = @(); pins = $group.Group })
}
foreach ($name in $Names) {
    if ($name -ne 'vs2022' -and -not @($sources | Where-Object { $_.name -eq $name }).Count) { throw "there is no function ID database called $name" }
}

# --- The libraries ---

# The files of a commit of Git for Windows. They are pinned together, by the hash of their hashes.
function Get-SdkLibraries($Pin) {
    $repository, $commit = $Pin.url.Split('/')[4, 5]
    $folder = Join-Path $Cache "$repository-$($commit.Substring(0, 12))"
    $files = @($minGwFiles + $minGwMoreFiles | ForEach-Object { Join-Path $folder $_ })
    foreach ($attempt in 'cached', 'downloaded') {
        if ($attempt -eq 'downloaded') {
            Write-Host "== Downloading $repository-$($commit.Substring(0, 12))"
            $ProgressPreference = 'SilentlyContinue'
            New-Item -ItemType Directory -Force $folder | Out-Null
            foreach ($file in $files) {
                $leaf = Split-Path -Leaf $file
                $path = if ($leaf.StartsWith('libgcc')) { "$($Pin.gcc)/$leaf" } else { $leaf.Replace('+', '%2B') }
                Invoke-WebRequest -Uri "$($Pin.url)/$path" -OutFile $file -UseBasicParsing
            }
        }
        if ((Get-TextHash (@($files | ForEach-Object { Get-Sha256 $_ }) -join ',')) -eq $Pin.sha256) { return $files }
    }
    throw "the libraries of $($Pin.url) do not have the pinned hash"
}

function Save-Archive($Pin) {
    $archive = Join-Path $Cache $Pin.archive
    $url = if ($Pin.url) { $Pin.url } else { 'https://static.rust-lang.org/dist' }
    Save-Download $Pin.name $Pin "$url/$($Pin.archive)" $archive
    $archive
}

function Get-ArchiveLibraries($Pin) {
    $archive = Save-Archive $Pin
    $names = if ($Pin.url) { $minGwFiles + $minGwMoreFiles } else { $minGwFiles }
    $folder = Join-Path $work "libraries-$($Pin.sha256.Substring(0, 12))"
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

if ($LibrariesOnly) {
    foreach ($pin in $sources | ForEach-Object { $_.pins }) {
        if ($pin.archive) { [void](Save-Archive $pin) } else { [void](Get-SdkLibraries $pin) }
    }
    return
}

# --- The keys ---

$recipe = @((Get-Pin 'ghidra').sha256, (Get-FileHash -Algorithm SHA256 (Join-Path $scripts 'BuildFunctionIds.java')).Hash)
$databases = @(foreach ($source in $sources) {
    $id = "$($source.name)_$($source.arch)"
    $key = (Get-TextHash (($recipe + $source.inputs) -join ',')).Substring(0, 16)
    $file = Join-Path $Cache "$id-$key.fidbf"
    [pscustomobject]@{ Id = $id; Name = $source.name; Arch = $source.arch; Key = $key; File = $file; Cached = Test-Path $file; Source = $source }
})
if ($Plan) { return $databases | Select-Object Id, Name, Arch, Key, File, Cached }

# --- Ghidra ---

# Runs a script in a Ghidra of its own, as a job. Ghidra lists the databases it has open in the
# settings of the user, so two that run at once would see each other's with the same settings.
function Start-GhidraScript([string]$Script, [string[]]$Arguments, [string]$Folder) {
    New-Item -ItemType Directory -Force (Join-Path $Folder 'project'), (Join-Path $Folder 'settings'), (Join-Path $Folder 'cache') | Out-Null
    Start-Job -ArgumentList $Ghidra, $Jdk, $Folder, $scripts, $Script, $Arguments -ScriptBlock {
        param($Ghidra, $Jdk, $Folder, $Scripts, $Script, $Arguments)
        $ErrorActionPreference = 'Continue'
        Set-Content -Path (Join-Path $Folder 'pid.txt') -Value $PID
        $env:JAVA_HOME = $Jdk
        $env:XDG_CONFIG_HOME = Join-Path $Folder 'settings'
        $env:XDG_CACHE_HOME = Join-Path $Folder 'cache'
        & (Join-Path $Ghidra 'support\analyzeHeadless.bat') (Join-Path $Folder 'project') ids -preScript $Script @Arguments -scriptPath $Scripts 2>&1 |
            ForEach-Object { "$_" }
    }
}

# Prints what the script of a finished job made, and returns why it failed, if it did.
function Complete-GhidraScript($Job, [string]$Script, [string]$Done) {
    $log = @(Receive-Job $Job -ErrorAction SilentlyContinue 2>&1 | ForEach-Object { "$_" })
    $log | Select-String -CaseSensitive '> (TRIMMED|BUILT) (.*?)( \(GhidraScript\))?\s*$' | ForEach-Object {
        Write-Host "  $($_.Matches[0].Groups[1].Value.ToLowerInvariant()) $($_.Matches[0].Groups[2].Value)"
    }
    # Ghidra exits with 0 even when a script fails.
    if (-not ($log | Select-String -Quiet -CaseSensitive "> $Done")) {
        "$Script failed:`n$($log | Select-Object -Last 30 | Out-String)"
    }
}

# How many Ghidras fit at once: each has a heap of up to 2 GB, and keeps about two processors busy.
function Get-ParallelLimit {
    if ($Parallel -gt 0) { return $Parallel }
    $free = (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB
    [Math]::Max(1, [Math]::Min([Math]::Floor($free / 3), [Math]::Floor([Environment]::ProcessorCount / 2)))
}

function Build-Databases($Missing) {
    foreach ($database in $Missing) {
        $folder = Join-Path $work $database.Id
        New-Item -ItemType Directory -Force $folder | Out-Null
        $libraries = @($database.Source.libraries)
        foreach ($pin in $database.Source.pins) {
            $libraries += if ($pin.archive) { Get-ArchiveLibraries $pin } else { Get-SdkLibraries $pin }
        }
        # Paths with parentheses do not survive analyzeHeadless.bat, so they go in a file.
        [IO.File]::WriteAllLines((Join-Path $folder 'libraries.txt'), [string[]]$libraries)
        $size = ($libraries | ForEach-Object { (Get-Item $_).Length } | Measure-Object -Sum).Sum
        $database | Add-Member -Force NoteProperty Size $size
    }
    # The largest first, so that it does not start when the others are done.
    $queue = New-Object System.Collections.Generic.Queue[object]
    $Missing | Sort-Object Size -Descending | ForEach-Object { $queue.Enqueue($_) }
    $limit = Get-ParallelLimit
    Write-Host "== Making $($queue.Count) function ID databases, up to $limit at once"
    $running = @{}
    $failures = New-Object System.Collections.Generic.List[string]
    try {
        while ($queue.Count -or $running.Count) {
            while ($queue.Count -and $running.Count -lt $limit) {
                $database = $queue.Dequeue()
                $folder = Join-Path $work $database.Id
                $arguments = @($data, $database.Name, $database.Arch, (Join-Path $folder 'libraries.txt'))
                $job = Start-GhidraScript 'BuildFunctionIds.java' $arguments $folder
                $running[$job.Id] = @{ job = $job; database = $database; folder = $folder; started = Get-Date }
            }
            $job = Wait-Job -Any -Job @($running.Values | ForEach-Object { $_.job })
            $build = $running[$job.Id]
            $running.Remove($job.Id)
            $id = $build.database.Id
            Write-Host ("{0} took {1:N1} minutes" -f $id, ((Get-Date) - $build.started).TotalMinutes)
            $failure = Complete-GhidraScript $job 'BuildFunctionIds.java' 'BUILT ALL'
            Remove-Job -Force $job
            $made = Join-Path $build.folder "$id.fidbf"
            if (-not $failure -and -not (Test-Path $made)) { $failure = "BuildFunctionIds.java left no $id.fidbf" }
            if ($failure) {
                Write-Host "  failed $id"
                $failures.Add("${id}: $failure")
            } else {
                Move-Item -Force $made $build.database.File
            }
        }
    } finally {
        # Only after an error here or Ctrl+C. Ending a job would leave its Java running.
        foreach ($build in $running.Values) {
            $process = Get-Content (Join-Path $build.folder 'pid.txt') -ErrorAction SilentlyContinue
            if ($process) { & (Join-Path $env:SystemRoot 'System32\taskkill.exe') /PID $process /T /F 2>&1 | Out-Null }
            Remove-Job -Force $build.job
        }
    }
    if ($failures.Count) { throw "$($failures.Count) of $($Missing.Count) function ID databases failed:`n$($failures -join "`n")" }
}

# The pinned one, as build-payload.ps1 would stage it. A staged one has the databases already.
function Expand-Tool([string]$Id) {
    $pin = Get-Pin $Id
    $archive = Join-Path $Cache $pin.archive
    Save-Download $Id $pin $pin.url $archive
    $folder = Join-Path $work $Id
    New-Item -ItemType Directory -Force $folder | Out-Null
    & (Join-Path $env:SystemRoot 'System32\tar.exe') -xf $archive -C $folder
    if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $archive" }
    (Get-ChildItem $folder -Directory | Select-Object -First 1).FullName
}

$missing = @($databases | Where-Object { -not $_.Cached })
foreach ($database in $databases | Where-Object { $_.Cached }) { Write-Host "== $($database.Id) is cached as $($database.Key)" }
if (-not $missing.Count -and -not $Install) { return }
try {
    New-Item -ItemType Directory -Force $work | Out-Null
    if (-not $Ghidra) {
        $Ghidra = Expand-Tool 'ghidra'
        $Jdk = Expand-Tool 'jdk'
    }
    # The batch files of Ghidra do not take a / in their own path.
    $Ghidra, $Jdk = $Ghidra, $Jdk | ForEach-Object { (Get-Item $_).FullName }
    $data = Join-Path $Ghidra 'Ghidra\Features\FunctionID\data'
    if (-not (Test-Path $data)) { throw "$data was not found" }
    # A build takes corrections over from every database that is there, and those have to be Ghidra's.
    foreach ($database in $databases) {
        if (Test-Path (Join-Path $data "$($database.Id).fidbf")) { throw "$data already has $($database.Id); pass a freshly extracted Ghidra" }
    }
    if ($missing.Count) { Build-Databases $missing }
    if ($Install) {
        # Not before all are made, so that none is made with another there.
        foreach ($database in $databases) { Copy-Item -Force $database.File (Join-Path $data "$($database.Id).fidbf") }
        Write-Host '== Trimming the function ID databases'
        $job = Start-GhidraScript 'TrimFunctionIds.java' @($data) (Join-Path $work 'trim')
        [void](Wait-Job $job)
        $failure = Complete-GhidraScript $job 'TrimFunctionIds.java' 'TRIMMED ALL'
        Remove-Job -Force $job
        if ($failure) { throw $failure }
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
