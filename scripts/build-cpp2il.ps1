# Builds Cpp2IL from its pinned source, because no release has dll_il_recovery.
#
#   pwsh scripts/build-cpp2il.ps1 -Out <dir> [-Root <repo>] [-Cache <dir>] [-UpdateLocks]
#
# The source is the download of the cpp2il row in payload/pins.toml, and the .NET SDK is pinned
# below. Both are checked against their exact size and SHA-256. NuGet packages are restored in
# locked mode from scripts/cpp2il/*.lock.json, which hold their hashes. Everything is unpacked
# in a temporary folder, so an installed SDK or the user's NuGet settings change nothing.
#
# The result is kept in -Cache, under a name that changes with any of these inputs.
# -UpdateLocks writes the lock files again, for a new source commit.

param(
    [Parameter(Mandatory)][string]$Out,
    [string]$Root = '',
    [string]$Cache = '',
    [switch]$UpdateLocks
)

$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
. (Join-Path $PSScriptRoot 'downloads.ps1')
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$inputs = Join-Path $PSScriptRoot 'cpp2il'
$projects = 'Cpp2IL', 'Cpp2IL.Core', 'LibCpp2IL', 'StableNameDotNet', 'WasmDisassembler'

$sdk = [pscustomobject]@{
    url = 'https://builds.dotnet.microsoft.com/dotnet/Sdk/10.0.405/dotnet-sdk-10.0.405-win-x64.zip'
    sha256 = 'd88229e853e254122027af63a802d62bbc70e3e83779b1a7adfebb00def9c794'
    size = 303609984
}

# The row is read here, so this also runs before makingrest-wb is built.
$row = [regex]::Match(
    [IO.File]::ReadAllText((Join-Path $Root 'payload\pins.toml')),
    '(?ms)^\[entries\.cpp2il\]\s*$(.*?)(?=^\[|\z)').Groups[1].Value
function Get-PinValue([string]$Name) {
    $match = [regex]::Match($row, "(?m)^$Name = `"?([^`"\r\n]+)`"?\s*$")
    if (-not $match.Success) { throw "the cpp2il pin has no $Name" }
    return $match.Groups[1].Value
}
$source = [pscustomobject]@{
    url = Get-PinValue 'url'
    archive = Get-PinValue 'archive'
    sha256 = Get-PinValue 'sha256'
    size = Get-PinValue 'size'
}
if ($source.url -notmatch '/([0-9a-f]{40})$') { throw "the cpp2il source is not pinned to a commit: $($source.url)" }
$commit = $Matches[1]

# What the build depends on, without line endings that Git may have changed.
$text = "$($source.sha256)`n$($sdk.sha256)`n"
foreach ($file in @(Get-Item $PSCommandPath) + @(Get-ChildItem $inputs -File | Sort-Object Name)) {
    $text += "$($file.Name)`n" + [IO.File]::ReadAllText($file.FullName).Replace("`r`n", "`n")
}
$sha = [Security.Cryptography.SHA256]::Create()
$key = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)) | ForEach-Object { $_.ToString('x2') })
$built = Join-Path $Cache "cpp2il-$($key.Substring(0, 16))"

# A plain null becomes an empty text here, which newer .NET versions do not take as unset.
function Set-EnvironmentValue([string]$Name, $Value) {
    if ($null -eq $Value) { $Value = [NullString]::Value }
    [Environment]::SetEnvironmentVariable($Name, $Value)
}
function Invoke-Dotnet([string]$What, [string[]]$Arguments) {
    & $dotnet @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Cpp2IL $What failed with $LASTEXITCODE" }
}

if ($UpdateLocks -or -not (Test-Path (Join-Path $built 'Cpp2IL.exe'))) {
    New-Item -ItemType Directory -Force $Cache | Out-Null
    $sourceArchive = Join-Path $Cache $source.archive
    $sdkArchive = Join-Path $Cache (Split-Path -Leaf $sdk.url)
    Save-Download 'cpp2il source' $source $source.url $sourceArchive
    Save-Download '.NET SDK' $sdk $sdk.url $sdkArchive

    $work = Join-Path ([IO.Path]::GetTempPath()) ('mr-cpp2il-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
    $environment = @{
        DOTNET_ROOT = Join-Path $work 'sdk'
        DOTNET_MULTILEVEL_LOOKUP = '0'
        DOTNET_CLI_HOME = Join-Path $work 'home'
        DOTNET_CLI_TELEMETRY_OPTOUT = '1'
        DOTNET_NOLOGO = '1'
        DOTNET_GENERATE_ASPNET_CERTIFICATE = 'false'
        NUGET_PACKAGES = Join-Path $work 'packages'
        NUGET_HTTP_CACHE_PATH = Join-Path $work 'http'
        # The project publishes a single file only as its own CI does.
        GITHUB_ACTIONS = 'true'
        MSBUILDDISABLENODEREUSE = '1'
        MSBuildSDKsPath = $null
        MSBUILD_EXE_PATH = $null
    }
    $before = @{}
    try {
        foreach ($name in $environment.Keys) {
            $before[$name] = [Environment]::GetEnvironmentVariable($name)
            Set-EnvironmentValue $name $environment[$name]
        }
        New-Item -ItemType Directory -Force "$work\sdk", "$work\src", "$work\out" | Out-Null
        foreach ($pair in @($sdkArchive, 'sdk'), @($sourceArchive, 'src')) {
            & $tar -xf $pair[0] -C (Join-Path $work $pair[1])
            if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $($pair[0])" }
        }
        $dotnet = Join-Path $work 'sdk\dotnet.exe'
        $tree = Join-Path $work "src\Cpp2IL-$commit"
        $project = Join-Path $tree 'Cpp2IL\Cpp2IL.csproj'
        if (-not (Test-Path $project)) { throw "the cpp2il source has no $project" }
        $common = @(
            '-r', 'win-x64', '--disable-build-servers'
            '-p:RestorePackagesWithLockFile=true', "-p:RestoreConfigFile=$(Join-Path $inputs 'NuGet.Config')"
            '-p:SelfContained=true'
        )
        if (-not $UpdateLocks) {
            foreach ($name in $projects) {
                Copy-Item (Join-Path $inputs "$name.lock.json") (Join-Path $tree "$name\packages.lock.json")
            }
            $common += '-p:RestoreLockedMode=true'
        }
        Write-Host "== Building Cpp2IL $($commit.Substring(0, 12))"
        Push-Location $tree
        try {
            Invoke-Dotnet 'restore' (@('restore', $project) + $common)
            if ($UpdateLocks) {
                foreach ($name in $projects) {
                    Copy-Item -Force (Join-Path $tree "$name\packages.lock.json") (Join-Path $inputs "$name.lock.json")
                }
                Write-Host "lock files written to $inputs; run again without -UpdateLocks to build"
                return
            }
            Invoke-Dotnet 'build' (@('publish', $project, '-c', 'Release', '-f', 'net10.0', '-o', "$work\out", '--no-restore') + $common + @(
                    '-p:ContinuousIntegrationBuild=true', "-p:SourceRevisionId=$commit"
                    "-p:PathMap=$tree=/cpp2il"
                ))
        } finally {
            Pop-Location
        }
        $staging = "$built.partial"
        foreach ($stale in $staging, $built) {
            if (Test-Path $stale) { Remove-Item -Recurse -Force $stale }
        }
        New-Item -ItemType Directory -Force $staging | Out-Null
        Copy-Item "$work\out\Cpp2IL.exe", "$work\out\Cpp2IL.dll.config", (Join-Path $tree 'LICENSE') $staging
        Move-Item $staging $built
    } finally {
        foreach ($name in $before.Keys) { Set-EnvironmentValue $name $before[$name] }
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item (Join-Path $built '*') $Out
Write-Host "cpp2il staged at $Out"
