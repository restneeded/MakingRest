# Puts together the RenderDoc capture reader: the replay DLLs of a RenderDoc release and
# scripts/renderdoc/render_capture.cpp, compiled against the headers of the same release.
#
#   pwsh scripts/build-renderdoc.ps1 -Out <dir> [-Root <repo>] [-Cache <dir>] [-WriteFixture]
#
# The release is the download of the renderdoc row in payload/pins.toml, and its source is pinned
# below. Both are checked against their exact size and SHA-256. It needs the Visual Studio 2022 C++
# tools and a Windows SDK.
#
# The result has to list fixtures/renderdoc/markers.rdc as it is in markers.json, and describe a draw
# of transforms.rdc as it is in transforms.json, and two of camera.rdc, with what their vertex shader
# read, as they are in camera-1.json and camera-2.json, and tell what became of draws of pixel.rdc at
# one pixel as it is in pixel-*.json. It is then kept in -Cache, under a name that
# changes with any of these inputs. -WriteFixture captures the files that are missing again with
# scripts/renderdoc/make_fixture.cpp, and writes what the reader makes of each.

param(
    [Parameter(Mandatory)][string]$Out,
    [string]$Root = '',
    [string]$Cache = '',
    [switch]$WriteFixture
)

$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
. (Join-Path $PSScriptRoot 'downloads.ps1')
. (Join-Path $PSScriptRoot 'find-msvc.ps1')
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$inputs = Join-Path $PSScriptRoot 'renderdoc'
$fixtures = Join-Path $Root 'fixtures\renderdoc'

# The row is read here, so this also runs before makingrest-wb is built.
$row = [regex]::Match(
    [IO.File]::ReadAllText((Join-Path $Root 'payload\pins.toml')),
    '(?ms)^\[entries\.renderdoc\]\s*$(.*?)(?=^\[|\z)').Groups[1].Value
function Get-PinValue([string]$Name) {
    $match = [regex]::Match($row, "(?m)^$Name = `"?([^`"\r\n]+)`"?\s*$")
    if (-not $match.Success) { throw "the renderdoc pin has no $Name" }
    return $match.Groups[1].Value
}

# The commit that the release was built from. render_capture checks that the DLL says the same.
$commit = 'b0e1370309f7d7bf986a73830446ca39d9b8c1fd'
$pins = [ordered]@{
    renderdoc = [pscustomobject]@{
        url = Get-PinValue 'url'
        archive = Get-PinValue 'archive'
        sha256 = Get-PinValue 'sha256'
        size = Get-PinValue 'size'
    }
    source = [pscustomobject]@{
        url = "https://github.com/baldurk/renderdoc/archive/$commit.zip"
        archive = "renderdoc-$commit.zip"
        sha256 = 'd9e075f57618b6b2922467bfb8e7412e53bbd9de16bfd649c0711d81c7871118'
        size = 58833957
    }
}

# What the result depends on, without line endings that Git may have changed.
$text = "$($pins.renderdoc.sha256)`n"
foreach ($file in (Get-Item $PSCommandPath), (Get-Item (Join-Path $inputs 'render_capture.cpp')), (Get-Item (Join-Path $inputs 'renderdoc.def'))) {
    $text += "$($file.Name)`n" + [IO.File]::ReadAllText($file.FullName).Replace("`r`n", "`n")
}
$sha = [Security.Cryptography.SHA256]::Create()
$key = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)) | ForEach-Object { $_.ToString('x2') })
$built = Join-Path $Cache "renderdoc-$($key.Substring(0, 16))"

if ($WriteFixture -or -not (Test-Path (Join-Path $built 'render_capture.exe'))) {
    New-Item -ItemType Directory -Force $Cache | Out-Null
    foreach ($id in $pins.Keys) { Save-Download $id $pins[$id] $pins[$id].url (Join-Path $Cache $pins[$id].archive) }

    $work = Join-Path ([IO.Path]::GetTempPath()) ('mr-renderdoc-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
    $staging = "$built.partial"
    try {
        foreach ($id in $pins.Keys) { New-Item -ItemType Directory -Force (Join-Path $work $id) | Out-Null }
        & $tar -xf (Join-Path $Cache $pins.renderdoc.archive) -C "$work\renderdoc"
        if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $($pins.renderdoc.archive)" }
        & $tar -xf (Join-Path $Cache $pins.source.archive) -C "$work\source" "renderdoc-$commit/renderdoc/api"
        if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $($pins.source.archive)" }
        $release = @(Get-ChildItem "$work\renderdoc" -Directory)[0].FullName
        $api = "$work\source\renderdoc-$commit\renderdoc\api"

        Write-Host "== Building the RenderDoc capture reader ($(Get-PinValue 'version'))"
        foreach ($stale in $staging, $built) {
            if (Test-Path $stale) { Remove-Item -Recurse -Force $stale }
        }
        New-Item -ItemType Directory -Force "$staging\licenses", "$staging\plugins\d3d12", "$work\obj" | Out-Null
        # Only what a replay needs. The user interface, its Python, and what captures or injects stay out.
        Copy-Item "$release\renderdoc.dll", "$release\d3dcompiler_47.dll", "$release\dbghelp.dll" $staging
        Copy-Item "$release\plugins\d3d12\*" "$staging\plugins\d3d12"
        Copy-Item "$release\LICENSE.md" "$staging\licenses\RenderDoc-LICENSE.md"

        $msvc = Find-Msvc
        $bin = Join-Path $msvc.MsvcRoot 'bin\Hostx64\x64'
        $kit = Join-Path $msvc.KitsRoot "Include\$($msvc.KitsVersion)"
        $kitLib = Join-Path $msvc.KitsRoot "Lib\$($msvc.KitsVersion)"
        $includes = "$($msvc.MsvcRoot)\include", "$kit\ucrt", "$kit\um", "$kit\shared", "$kit\winrt", "$api\replay", "$api\app" |
            ForEach-Object { '/I'; $_ }
        $libs = "$($msvc.MsvcRoot)\lib\x64", "$kitLib\ucrt\x64", "$kitLib\um\x64" | ForEach-Object { "/LIBPATH:$_" }
        $flags = '/nologo', '/std:c++17', '/utf-8', '/O2', '/MT', '/EHsc', '/W3', '/Brepro', '/DRENDERDOC_PLATFORM_WIN32', "/DRENDERDOC_COMMIT=\`"$commit\`""
        if ($PSVersionTable.PSVersion.Major -ge 7) { $flags[-1] = "/DRENDERDOC_COMMIT=`"$commit`"" }

        & "$bin\lib.exe" /nologo /machine:x64 "/def:$inputs\renderdoc.def" "/out:$work\obj\renderdoc.lib" | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "lib failed with $LASTEXITCODE" }
        & "$bin\cl.exe" @flags @includes "/Fo$work\obj\" "$inputs\render_capture.cpp" /link /Brepro @libs `
            "$work\obj\renderdoc.lib" "/IMPLIB:$work\obj\render_capture.lib" "/OUT:$staging\render_capture.exe" | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "render_capture.cpp did not compile" }

        # What the reader is asked about each. What is before the dash is the name of the capture.
        $checks = [ordered]@{
            markers = '0', '200', 'all'
            transforms = 'draw', '19', '0+1', '0', 'vs', '0', '256', '0', '16', '64'
            'camera-1' = 'draw', '12', '0+1', '0', 'vs', '0', '256', '0', '16', '0', 'vsin'
            'camera-2' = 'draw', '14', '0+1', '0', 'vs', '0', '256', '0', '16', '0', 'vsin'
            'pixel-visible' = 'pixel', '24', '1', '1', '0'
            'pixel-depth' = 'pixel', '24', '5', '1', '0'
            'pixel-stencil' = 'pixel', '24', '9', '1', '0'
            'pixel-discarded' = 'pixel', '24', '13', '1', '0'
            'pixel-clipped' = 'pixel', '24', '1', '9', '0'
            'pixel-empty' = 'pixel', '24', '15', '1', '0'
            'pixel-overlap' = 'pixel', '28', '1', '1', '0'
        }
        $missing = @($checks.Keys | ForEach-Object { $_.Split('-')[0] } | Select-Object -Unique | Where-Object { -not (Test-Path (Join-Path $fixtures "$_.rdc")) })
        if ($WriteFixture -and $missing) {
            New-Item -ItemType Directory -Force $fixtures, "$work\fixture" | Out-Null
            & "$bin\cl.exe" @flags @includes "/Fo$work\obj\" "$inputs\make_fixture.cpp" /link @libs `
                ws2_32.lib d3dcompiler.lib dxguid.lib "/OUT:$work\fixture\make_fixture.exe" | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "make_fixture.cpp did not compile" }
            Copy-Item "$staging\*.dll" "$work\fixture"
            foreach ($name in $missing) {
                & "$work\fixture\make_fixture.exe" "$work\fixture\$name" $name | Out-Host
                if ($LASTEXITCODE -ne 0) { throw "make_fixture failed with $LASTEXITCODE" }
                Copy-Item @(Get-ChildItem "$work\fixture" -Filter "$name*.rdc")[0].FullName (Join-Path $fixtures "$name.rdc")
            }
        }

        foreach ($name in $checks.Keys) {
            $fixture = Join-Path $fixtures "$($name.Split('-')[0]).rdc"
            $expected = Join-Path $fixtures "$name.json"
            $request = $checks[$name]
            & "$staging\render_capture.exe" $fixture "$work\$name.json" "$work\log.txt" @request | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "render_capture failed with $LASTEXITCODE" }
            $answer = [IO.File]::ReadAllText("$work\$name.json")
            if (-not $answer.Contains('"result":')) { throw "render_capture refuses ${fixture}: $answer" }
            if ($WriteFixture) { Copy-Item -Force "$work\$name.json" $expected }
            if ($answer -cne [IO.File]::ReadAllText($expected).Replace("`r`n", "`n")) {
                throw "render_capture describes $fixture in another way than $expected has it: $answer"
            }
        }
        Move-Item $staging $built
    } finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item -Recurse (Join-Path $built '*') $Out
Write-Host "renderdoc staged at $Out"
