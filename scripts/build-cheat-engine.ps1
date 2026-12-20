# Builds the stealth Cheat Engine fork into target\payload-build\cheat-engine.
#
# The fork lives under payload\forks\cheat-engine (Cheat Engine 7.5 with the
# MakingRestBridge.pas named-pipe bridge, neutral process/window/PE names, and the
# renamed MakingRestDbk driver). Requires Lazarus/FPC on the build machine.
param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Source = '',
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
if (-not $Source) { $Source = Join-Path $Root 'payload\forks\cheat-engine' }
if (-not $Out) { $Out = Join-Path $Root 'target\payload-build\cheat-engine' }
if (-not (Test-Path (Join-Path $Source 'Cheat Engine\cheatengine.lpi'))) {
    throw "Cheat Engine fork source missing at $Source. Place the patched 7.5 tree there (see payload\forks\cheat-engine\README.md) and rebuild."
}
$lazbuild = Get-Command lazbuild.exe -ErrorAction SilentlyContinue
if (-not $lazbuild) { throw 'lazbuild.exe (Lazarus) is needed to build the stealth Cheat Engine fork.' }
New-Item -ItemType Directory -Force (Join-Path $Out 'cheat-engine'), (Join-Path $Out 'cheat-engine-driver') | Out-Null
Push-Location $Source
try {
    & $lazbuild.Source 'Cheat Engine\cheatengine.lpi'
    if ($LASTEXITCODE -ne 0) { throw "lazbuild failed with $LASTEXITCODE" }
    $built = Get-ChildItem (Join-Path $Source 'Cheat Engine') -Recurse -Filter 'makingrest-ce.exe' | Select-Object -First 1
    if (-not $built) { $built = Get-ChildItem (Join-Path $Source 'Cheat Engine') -Recurse -Filter 'cheatengine-x86_64.exe' | Select-Object -First 1 }
    if (-not $built) { throw 'could not find the built CE executable' }
    Copy-Item -Force $built.FullName (Join-Path $Out 'cheat-engine\makingrest-ce.exe')
    foreach ($dir in 'DBKKernel', 'lua') {
        $from = Join-Path $Source $dir
        if (Test-Path $from) { Copy-Item -Recurse -Force $from (Join-Path $Out 'cheat-engine') }
    }
    $inf = Join-Path $Source 'DBKKernel\DBK64.inf'
    if (Test-Path $inf) { Copy-Item -Force $inf (Join-Path $Out 'cheat-engine-driver\makingrest-dbk.inf') }
    $sys = Get-ChildItem (Join-Path $Source 'DBKKernel') -Recurse -Filter '*.sys' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($sys) { Copy-Item -Force $sys.FullName (Join-Path $Out 'cheat-engine-driver\makingrest-dbk.sys') }
} finally {
    Pop-Location
}
Write-Host "stealth Cheat Engine staged at $Out"
