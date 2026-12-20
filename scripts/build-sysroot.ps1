# Copies the Windows SDK + MSVC headers and import/runtime libraries that the bundled
# clang/lld needs into the payload sysroot, so `makingrest-wb build` works without a
# Visual Studio or Windows SDK install on the target machine.
param(
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
if (-not $Out) {
    $root = Split-Path -Parent $PSScriptRoot
    $Out = Join-Path $root 'target\installer-stage\payload\sysroot\win-x64'
}
$includeOut = Join-Path $Out 'include'
$libOut = Join-Path $Out 'lib'
New-Item -ItemType Directory -Force $includeOut, $libOut | Out-Null

$kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
if (-not (Test-Path $kitsRoot)) { $kitsRoot = Join-Path $env:ProgramFiles 'Windows Kits\10' }
$kitsVersion = $null
if (Test-Path (Join-Path $kitsRoot 'Include')) {
    $kitsVersion = Get-ChildItem (Join-Path $kitsRoot 'Include') -Directory -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Name -match '^\d+\.\d+\.\d+\.\d+$' -and
            (Test-Path (Join-Path $kitsRoot "Lib\$($_.Name)\um\x64")) -and
            (Test-Path (Join-Path $kitsRoot "Lib\$($_.Name)\ucrt\x64"))
        } |
        Sort-Object Name -Descending | Select-Object -First 1
}
if (-not $kitsVersion) { throw 'Windows SDK 10 headers and x64 libs were not found' }

$vsRoots = @(
    (Join-Path $env:ProgramFiles 'Microsoft Visual Studio\2022'),
    (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\2022')
) | Where-Object { $_ -and (Test-Path $_) }
$msvcRoot = $null
foreach ($vsRoot in $vsRoots) {
    $candidate = Get-ChildItem $vsRoot -Directory -ErrorAction SilentlyContinue | ForEach-Object {
        Get-ChildItem (Join-Path $_.FullName 'VC\Tools\MSVC') -Directory -ErrorAction SilentlyContinue
    } | Sort-Object Name -Descending | Select-Object -First 1
    if ($candidate) { $msvcRoot = $candidate.FullName; break }
}
if (-not $msvcRoot) { throw 'MSVC tools were not found; install the Visual Studio 2022 C++ build tools' }

function Copy-Merge($From, $To) {
    if (-not (Test-Path $From)) { return }
    Copy-Item -Path (Join-Path $From '*') -Destination $To -Recurse -Force
}

Copy-Merge (Join-Path $msvcRoot 'include') $includeOut
Copy-Merge (Join-Path $kitsVersion.FullName 'ucrt') $includeOut
Copy-Merge (Join-Path $kitsVersion.FullName 'shared') $includeOut
Copy-Merge (Join-Path $kitsVersion.FullName 'um') $includeOut

$msvcLib = Join-Path $msvcRoot 'lib\x64'
$ucrtLib = Join-Path $kitsRoot "Lib\$($kitsVersion.Name)\ucrt\x64"
$sdkLib = Join-Path $kitsRoot "Lib\$($kitsVersion.Name)\um\x64"
$libs = @(
    @($msvcLib, @(
        'libcmt.lib', 'libvcruntime.lib', 'msvcrt.lib', 'vcruntime.lib', 'oldnames.lib',
        'libcpmt.lib', 'libconcrt.lib', 'legacy_stdio_definitions.lib'
    )),
    @($ucrtLib, @('ucrt.lib', 'libucrt.lib')),
    @($sdkLib, @(
        'kernel32.lib', 'user32.lib', 'gdi32.lib', 'advapi32.lib', 'shell32.lib', 'ole32.lib',
        'oleaut32.lib', 'uuid.lib', 'winmm.lib', 'ws2_32.lib', 'bcrypt.lib', 'ntdll.lib',
        'crypt32.lib', 'comctl32.lib', 'comdlg32.lib', 'psapi.lib', 'version.lib',
        'shlwapi.lib', 'setupapi.lib', 'cfgmgr32.lib', 'dwmapi.lib', 'd3d11.lib',
        'dxgi.lib', 'dxguid.lib', 'd3dcompiler.lib', 'xinput.lib', 'dinput8.lib',
        'imm32.lib', 'opengl32.lib', 'winspool.lib', 'userenv.lib', 'shcore.lib',
        'd3d9.lib', 'gdiplus.lib'
    ))
)
foreach ($pair in $libs) {
    $from = $pair[0]
    foreach ($name in $pair[1]) {
        $path = Join-Path $from $name
        if (Test-Path $path) { Copy-Item -Force $path (Join-Path $libOut $name) }
    }
}
Write-Host "sysroot staged at $Out"
