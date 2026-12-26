# Builds RestDecomp, the native analyzer in native\restdecomp, with a pinned Blood compiler.
#
#   pwsh scripts/build-restdecomp.ps1 [-Root <repo>] [-Out <restdecomp.exe>] [-Cache <dir>]
#                                     [-Llvm <dir>] [-Test]
#
# Blood compiles through clang. It takes the LLVM the payload already pins: from -Llvm, the
# staged payload, or the installed one. Linking needs the Visual Studio 2022 C++ build tools.
# Nothing is installed: Blood is unpacked under -Cache, and its own cache is in the temp folder.

param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Out = '',
    [string]$Cache = '',
    [string]$Llvm = '',
    [switch]$Test
)

$ErrorActionPreference = 'Stop'
if (-not $Out) { $Out = Join-Path $Root 'target\restdecomp\restdecomp.exe' }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
$source = Join-Path $Root 'native\restdecomp'

$blood = @{
    version = '0.0.23'
    archive = 'blood-0.0.23-windows-x86_64.zip'
    size = 119491657
    sha256 = '5db3eb5c56217271f373b0000e5e6f8943a2eb22bf043af9d9da8aa95a2869dc'
}
$blood.url = "https://github.com/anomalyco/blood/releases/download/v$($blood.version)/$($blood.archive)"

# 1. clang, from the payload.
$places = @($Llvm) + @(
    (Join-Path $Root 'target\installer-stage\payload\toolchains\llvm'),
    $(if ($env:MAKINGREST_ROOT) { Join-Path $env:MAKINGREST_ROOT 'payload\toolchains\llvm' }),
    $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'MakingRest\payload\toolchains\llvm' })
)
if ($Llvm) { $places = @($Llvm) }
$clang = $places | Where-Object { $_ } | ForEach-Object { Join-Path $_ 'bin\clang++.exe' } |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $clang) {
    throw 'no payload LLVM was found; pass -Llvm <dir with bin\clang++.exe>, stage the payload, or install MakingRest'
}

# 2. Blood, checked on every build: the archive is the pin, and the folder is made from it.
function Test-BloodArchive($path) {
    (Test-Path $path) -and (Get-Item $path).Length -eq $blood.size -and
        (Get-FileHash $path -Algorithm SHA256).Hash -eq $blood.sha256
}
New-Item -ItemType Directory -Force $Cache | Out-Null
$archive = Join-Path $Cache $blood.archive
if (-not (Test-BloodArchive $archive)) {
    Write-Host "== Downloading Blood $($blood.version)"
    Remove-Item -Force $archive -ErrorAction SilentlyContinue
    Invoke-WebRequest -Uri $blood.url -OutFile $archive -UseBasicParsing
    if (-not (Test-BloodArchive $archive)) { throw "$($blood.archive) size or SHA-256 mismatch" }
}
$folder = Join-Path $Cache "blood-$($blood.sha256.Substring(0, 12))"
$done = Join-Path $folder 'extracted.txt'
if (-not (Test-Path $done)) {
    Remove-Item -Recurse -Force $folder -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $folder | Out-Null
    & (Join-Path $env:SystemRoot 'System32\tar.exe') -xf $archive -C $folder
    if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $archive" }
    Set-Content -Path $done -Value $blood.sha256
}
$compiler = Get-ChildItem $folder -Recurse -Filter 'blood.exe' | Select-Object -First 1
if (-not $compiler) { throw "$archive has no blood.exe" }

# 3. Check, test and build. Blood reports progress on stderr, which is not a failure.
function Invoke-Blood {
    $ErrorActionPreference = 'Continue'
    & $compiler.FullName @args 2>&1 | ForEach-Object { "$_" } | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "blood $($args -join ' ') failed with $LASTEXITCODE" }
}
$settings = @{
    BLOOD_CC = $clang
    # Blood refuses a cache inside a checkout.
    BLOOD_CACHE_DIR = Join-Path ([IO.Path]::GetTempPath()) 'makingrest-blood-cache'
    BLOOD_TOOLCHAIN_AUTO = '0'
    BLOOD_DAEMON = '0'
}
$before = @{}
foreach ($name in $settings.Keys) {
    $before[$name] = [Environment]::GetEnvironmentVariable($name)
    [Environment]::SetEnvironmentVariable($name, $settings[$name])
}
New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
$Out = [IO.Path]::GetFullPath($Out)
Push-Location $source
try {
    Write-Host "== Building RestDecomp with Blood $($blood.version) and $clang"
    # Gets the dependency package.lock pins, at its commit and hash, unless it is cached.
    Invoke-Blood pkg fetch
    Invoke-Blood check
    if ($Test) { Invoke-Blood test --frozen }
    Remove-Item -Force $Out -ErrorAction SilentlyContinue
    Invoke-Blood build restdecomp.main --release --frozen -o $Out
} finally {
    Pop-Location
    foreach ($name in $before.Keys) { [Environment]::SetEnvironmentVariable($name, $before[$name]) }
}
if (-not (Test-Path $Out)) { throw "blood built no $Out" }

# 4. It must start and read a real file: itself.
$info = & $Out info $Out | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $info.file_size -ne (Get-Item $Out).Length) { throw "$Out does not run" }
Write-Host ("restdecomp  {0}  {1:N0} bytes" -f $Out, (Get-Item $Out).Length)
