# Fetches, patches, and builds the stealth Cheat Engine 7.5 fork into
# target\payload-build\cheat-engine. The upstream source archive is pinned by commit,
# size, and SHA-256; only the x64 Lazarus build mode is accepted.
#
# Required local tools: Lazarus/FPC 2.2.6 (lazbuild.exe) and the Visual Studio 2022
# x64 Windows kernel-mode driver toolset (MSBuild.exe). CI installs the pinned Lazarus
# 2.2.6 toolchain before invoking this script.
param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Out = '',
    [string]$Cache = ''
)
$ErrorActionPreference = 'Stop'
if (-not $Out) { $Out = Join-Path $Root 'target\payload-build\cheat-engine' }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }

$commit = '59930b596dabbd83e37191e4a58e72f09a9beb75'
$archiveName = "cheat-engine-$commit.zip"
$archiveUrl = "https://github.com/cheat-engine/cheat-engine/archive/$commit.zip"
$archiveSize = 15304970
$archiveSha256 = '7d81bde4cc234f98255bd3f30bbe55d58b213f857b9d63beec525b6df8bf08ee'
$buildRoot = Join-Path $Root 'target\payload-build'
$extract = Join-Path $buildRoot 'cheat-engine-source'
$archive = Join-Path $Cache $archiveName

function Step($text) { Write-Host "== $text" }
function Edit-Text($path, $old, $new) {
    $text = [IO.File]::ReadAllText($path)
    if (-not $text.Contains($old)) { throw "expected Cheat Engine patch input missing in $path" }
    [IO.File]::WriteAllText($path, $text.Replace($old, $new), [Text.UTF8Encoding]::new($false))
}
function Test-Archive($path) {
    if (-not (Test-Path $path)) { return $false }
    if ((Get-Item $path).Length -ne $archiveSize) { return $false }
    return (Get-FileHash $path -Algorithm SHA256).Hash.ToLower() -eq $archiveSha256
}
function Find-MSBuild {
    $command = Get-Command MSBuild.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $installation = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($installation) {
            $candidate = Join-Path $installation 'MSBuild\Current\Bin\MSBuild.exe'
            if (Test-Path $candidate) { return $candidate }
        }
    }
    throw 'MSBuild.exe with the Visual Studio 2022 x64 C++ tools is needed to build MakingRestDbk.'
}
function Prepare-WDKToolset($msbuildPath) {
    $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
    if (-not (Test-Path $kitsRoot)) { $kitsRoot = Join-Path $env:ProgramFiles 'Windows Kits\10' }
    $wdkVersion = Get-ChildItem (Join-Path $kitsRoot 'build') -Directory -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Name -match '^\d+\.\d+\.\d+\.\d+$' -and
            (Test-Path (Join-Path $kitsRoot "Include\$($_.Name)\km\ntddk.h"))
        } |
        Sort-Object Name -Descending | Select-Object -First 1
    if (-not $wdkVersion) { throw 'the Windows Driver Kit with its km headers is needed to build MakingRestDbk' }
    $vcTargets = (Join-Path ([IO.Path]::GetFullPath((Join-Path (Split-Path -Parent $msbuildPath) '..\..'))) 'Microsoft\VC\v170') + '\'
    $platform = Join-Path $buildRoot 'wdk-toolset\Platforms\x64'
    $toolset = Join-Path $platform 'PlatformToolsets\WindowsKernelModeDriver10.0'
    New-Item -ItemType Directory -Force $toolset | Out-Null
    Copy-Item -Force (Join-Path $vcTargets 'Platforms\x64\Platform.Common.props') (Join-Path $platform 'Platform.Common.props')
    foreach ($name in 'Platform.props', 'Platform.targets') {
        $text = [IO.File]::ReadAllText((Join-Path $vcTargets "Platforms\x64\$name")).Replace('$(VCTargetsPath)', $vcTargets)
        [IO.File]::WriteAllText((Join-Path $platform $name), $text)
    }
    $props = @"
<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <PropertyGroup>
    <IsKernelModeToolset>true</IsKernelModeToolset>
    <VCTargetsPath>$vcTargets</VCTargetsPath>
    <WDKContentRoot>$kitsRoot\</WDKContentRoot>
    <WDKBuildFolder>$($wdkVersion.Name)</WDKBuildFolder>
    <KM_IncludePath>$kitsRoot\Include\$($wdkVersion.Name)\km</KM_IncludePath>
    <CRT_IncludePath>$kitsRoot\Include\$($wdkVersion.Name)\km\crt</CRT_IncludePath>
    <KIT_SHARED_IncludePath>$kitsRoot\Include\$($wdkVersion.Name)\shared</KIT_SHARED_IncludePath>
    <KIT_SHARED_INC_PATH_WDK>$kitsRoot\Include\$($wdkVersion.Name)\shared</KIT_SHARED_INC_PATH_WDK>
    <KMDF_INC_PATH>$kitsRoot\Include\wdf\kmdf\</KMDF_INC_PATH>
    <DDK_INC_PATH>$kitsRoot\Include\$($wdkVersion.Name)\km\</DDK_INC_PATH>
    <DDK_LibraryPath_DDKPlatform>$kitsRoot\Lib\$($wdkVersion.Name)\km\x64</DDK_LibraryPath_DDKPlatform>
    <KMDF_LIB_PATH>$kitsRoot\Lib\wdf\kmdf\x64\</KMDF_LIB_PATH>
  </PropertyGroup>
  <Import Project="$kitsRoot\build\$($wdkVersion.Name)\WindowsDriver.Default.props" />
  <Import Project="$vcTargets\Platforms\x64\PlatformToolsets\v143\Toolset.props" />
  <Import Project="$kitsRoot\build\$($wdkVersion.Name)\x64\ImportAfter\WDK.x64.WindowsKernelModeDriver.Platform.props" />
</Project>
"@
    [IO.File]::WriteAllText((Join-Path $toolset 'Toolset.props'), $props)
    $targets = @"
<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <Import Project="$vcTargets\Platforms\x64\PlatformToolsets\v143\Toolset.targets" />
  <Import Project="$kitsRoot\build\$($wdkVersion.Name)\WindowsDriver.Common.targets" />
</Project>
"@
    [IO.File]::WriteAllText((Join-Path $toolset 'Toolset.targets'), $targets)
    return (Join-Path $buildRoot 'wdk-toolset') + '\'
}

New-Item -ItemType Directory -Force $Cache, $buildRoot | Out-Null
if (-not (Test-Archive $archive)) {
    if (Test-Path $archive) {
        Step 'Removing a stale or corrupt Cheat Engine source archive'
        Remove-Item -Force $archive
    }
    Step 'Downloading the pinned Cheat Engine 7.5 source'
    Invoke-WebRequest -Uri $archiveUrl -OutFile $archive -UseBasicParsing
}
if (-not (Test-Archive $archive)) { throw 'Cheat Engine source archive size or SHA-256 mismatch' }

$lazbuild = Get-Command lazbuild.exe -ErrorAction SilentlyContinue
if (-not $lazbuild) {
    throw 'lazbuild.exe (Lazarus/FPC 2.2.6) is needed to build the stealth Cheat Engine fork.'
}
$lazVersion = (& $lazbuild.Source --version | Out-String).Trim()
if ($lazVersion -ne '2.2.6') { throw "Lazarus 2.2.6 is required, found $lazVersion" }
$msbuild = Find-MSBuild
$wdkToolset = Prepare-WDKToolset $msbuild

if (Test-Path $extract) { Remove-Item -Recurse -Force $extract }
New-Item -ItemType Directory -Force $extract | Out-Null
Expand-Archive -Path $archive -DestinationPath $extract -Force
$source = Get-ChildItem $extract -Directory | Select-Object -First 1
if (-not $source -or -not (Test-Path (Join-Path $source.FullName 'Cheat Engine\cheatengine.lpi'))) {
    throw 'the pinned Cheat Engine source archive has an unexpected layout'
}
$source = $source.FullName

Step 'Applying the deterministic MakingRest Cheat Engine patch'
$lpr = Join-Path $source 'Cheat Engine\cheatengine.lpr'
Edit-Text $lpr "if p[1]='-' then`r`n        begin`r`n          //could be -ORIGIN" "if p[1]='-' then`r`n        begin`r`n          if uppercase(p)='--BRIDGE' then mainformvisible:=false;`r`n          //could be -ORIGIN"
Edit-Text $lpr "if uppercase(ParamStr(i))='NOAUTORUN' then  //don't load any extentions yet`r`n      noautorun:=true;" "if (uppercase(ParamStr(i))='NOAUTORUN') or (uppercase(ParamStr(i))='--BRIDGE') then`r`n      noautorun:=true;"
Edit-Text $lpr "Application.Title:='Cheat Engine 7.5';" "Application.Title:='MakingRest';"
Edit-Text (Join-Path $source 'Cheat Engine\betterControls\bettercontrols.pas') "strCheatEngine='Cheat Engine'" "strCheatEngine='MakingRest'"
$lpi = Join-Path $source 'Cheat Engine\cheatengine.lpi'
$lpiText = [IO.File]::ReadAllText($lpi).Replace('Cheat Engine 7.5', 'MakingRest').Replace('Cheat Engine', 'MakingRest')
[IO.File]::WriteAllText($lpi, $lpiText, [Text.UTF8Encoding]::new($false))
$mainLua = Join-Path $source 'Cheat Engine\bin\main.lua'
Edit-Text $mainLua 'require("defines")' "dofile(getCheatEngineDir() .. 'defines.lua')"
$bridgeLoad = "`r`n-- MakingRest: the bridge is loaded even when --bridge skips upstream autorun.`r`ndofile(getCheatEngineDir() .. 'makingrest_bridge.lua')`r`n"
[IO.File]::AppendAllText($mainLua, $bridgeLoad, [Text.UTF8Encoding]::new($false))
Copy-Item -Recurse -Force (Join-Path $Root 'payload\forks\cheat-engine\bin\*') (Join-Path $source 'Cheat Engine\bin')

# The Pascal loader and the separately installed driver use the same neutral service/file
# names. DBK reads its device names from these service settings, so no driver C ABI changes.
$dbkPascal = Join-Path $source 'Cheat Engine\dbk32\DBK32functions.pas'
Edit-Text $dbkPascal "servicename:='CEDRIVER73';" "servicename:='MakingRestDbk';"
Edit-Text $dbkPascal "sysfile:='dbk64.sys';" "sysfile:='makingrest-dbk.sys';"
Edit-Text $dbkPascal "sysfile:='dbk32.sys';" "sysfile:='makingrest-dbk32.sys';"
Edit-Text (Join-Path $source 'Cheat Engine\DBK64SecondaryLoader.pas') "dbk64.sys" 'makingrest-dbk.sys'
$dbkInf = Join-Path $source 'DBKKernel\DBK64.inf'
$dbkInfText = [IO.File]::ReadAllText($dbkInf).Replace('DBK64', 'MakingRestDbk').Replace('Cheat Engine', 'MakingRest')
[IO.File]::WriteAllText($dbkInf, $dbkInfText, [Text.UTF8Encoding]::new($false))
$dbkProject = Join-Path $source 'DBKKernel\DBKKernel.vcxproj'
$dbkProjectText = [IO.File]::ReadAllText($dbkProject).Replace('DBK64', 'MakingRestDbk').Replace('RELEASE;TOBESIGNED;', 'RELEASE;TOBESIGNED;_AMD64_;AMD64;').Replace('RELEASE;%', 'RELEASE;_AMD64_;AMD64;%')
$dbkProjectText = $dbkProjectText.Replace('<PropertyGroup Label="UserMacros" />', '<PropertyGroup Label="UserMacros" /><ItemDefinitionGroup><ClCompile><DisableSpecificWarnings>4996;4090;%(DisableSpecificWarnings)</DisableSpecificWarnings></ClCompile></ItemDefinitionGroup>')
[IO.File]::WriteAllText($dbkProject, $dbkProjectText, [Text.UTF8Encoding]::new($false))
$dbkInf = Join-Path $source 'DBKKernel\MakingRestDbk.inf'
Move-Item -Force (Join-Path $source 'DBKKernel\DBK64.inf') $dbkInf

Push-Location $source
try {
    Step 'Building Cheat Engine x64'
    & $lazbuild.Source '--build-mode=Release 64-Bit' 'Cheat Engine\cheatengine.lpi'
    if ($LASTEXITCODE -ne 0) { throw "lazbuild failed with $LASTEXITCODE" }
    $built = Join-Path $source 'Cheat Engine\bin\cheatengine-x86_64.exe'
    if (-not (Test-Path $built)) { throw 'the x64 Cheat Engine executable was not produced' }

    Step 'Building MakingRestDbk x64'
    & $msbuild 'DBKKernel\DBKKernel.vcxproj' '/p:Configuration=Release without sig' '/p:Platform=x64' '/p:TargetVersion=Windows10' '/p:KMDF_VERSION_MAJOR=1' '/p:KMDF_VERSION_MINOR=15' '/p:SkipPackageVerification=true' '/p:PostBuildEventUseInBuild=false' "/p:AdditionalVCTargetsPath=$wdkToolset" '/m'
    if ($LASTEXITCODE -ne 0) { throw "MakingRestDbk MSBuild failed with $LASTEXITCODE" }
    $sys = Join-Path $source 'Cheat Engine\bin\MakingRestDbk.sys'
    if (-not (Test-Path $sys)) { throw "the x64 MakingRestDbk driver was not produced at $sys" }

    if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
    New-Item -ItemType Directory -Force (Join-Path $Out 'cheat-engine'), (Join-Path $Out 'cheat-engine-driver') | Out-Null
    Copy-Item -Recurse -Force (Join-Path $source 'Cheat Engine\bin\*') (Join-Path $Out 'cheat-engine')
    Copy-Item -Force $built (Join-Path $Out 'cheat-engine\makingrest-ce.exe')
    Copy-Item -Force $sys (Join-Path $Out 'cheat-engine-driver\makingrest-dbk.sys')
    Copy-Item -Force $dbkInf (Join-Path $Out 'cheat-engine-driver\makingrest-dbk.inf')
    Copy-Item -Force (Join-Path $Root 'payload\forks\cheat-engine\license.txt') (Join-Path $Out 'cheat-engine\license.txt')
} finally {
    Pop-Location
}

foreach ($required in 'cheat-engine\makingrest-ce.exe', 'cheat-engine\makingrest_bridge.lua', 'cheat-engine\lua\json.lua', 'cheat-engine-driver\makingrest-dbk.inf', 'cheat-engine-driver\makingrest-dbk.sys') {
    if (-not (Test-Path (Join-Path $Out $required))) { throw "Cheat Engine staging is missing $required" }
}
Write-Host "stealth Cheat Engine staged at $Out"
