# Copies the Windows SDK + MSVC headers and import/runtime libraries that the bundled
# clang/lld needs into the payload sysroot, so `makingrest-wb build` works without a
# Visual Studio or Windows SDK install on the target machine.
param(
    [string]$Out = '',
    [string]$Clang = ''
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

# Keep only headers reachable from common Windows/C++ includes. The full SDK include
# tree is ~150 MB; the closure is ~20 MB and still installs every header the bundled
# clang needs for the cheat templates and normal Win32/D3D/DMA code.
if (-not $Clang) {
    $payloadRoot = Split-Path (Split-Path $Out -Parent) -Parent
    $candidate = Join-Path $payloadRoot 'toolchains\llvm\bin\clang++.exe'
    if (Test-Path $candidate) { $Clang = $candidate }
}
if ($Clang -and (Test-Path $Clang)) {
    $clangDir = Split-Path (Split-Path $Clang -Parent) -Parent
    $clangRes = Get-ChildItem (Join-Path $clangDir 'lib\clang') -Directory -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($clangRes) {
        $includes = @(
            'windows.h', 'windowsx.h', 'winbase.h', 'winuser.h', 'wingdi.h', 'winnt.h', 'winreg.h',
            'shellapi.h', 'shlwapi.h', 'shlobj.h', 'shlobj_core.h', 'objbase.h', 'ole2.h', 'oleauto.h',
            'combaseapi.h', 'propidl.h', 'knownfolders.h', 'psapi.h', 'tlhelp32.h', 'winternl.h',
            'winver.h', 'bcrypt.h', 'wincrypt.h', 'winsock2.h', 'ws2tcpip.h', 'winhttp.h', 'wininet.h',
            'urlmon.h', 'dbghelp.h', 'imagehlp.h', 'uiautomation.h', 'd3d11.h', 'dxgi.h', 'dxgi1_2.h',
            'd3d9.h', 'd3dcompiler.h', 'd3dcommon.h', 'dinput.h', 'xinput.h', 'mmdeviceapi.h',
            'audioclient.h', 'commctrl.h', 'richedit.h', 'dwmapi.h', 'versionhelpers.h',
            'processthreadsapi.h', 'synchapi.h', 'handleapi.h', 'fileapi.h', 'memoryapi.h',
            'errhandlingapi.h', 'libloaderapi.h', 'sysinfoapi.h', 'profileapi.h', 'consoleapi.h',
            'io.h', 'fcntl.h', 'direct.h', 'sys/stat.h', 'tchar.h', 'intrin.h', 'wtypes.h', 'guiddef.h',
            'initguid.h', 'lmcons.h', 'lmapibuf.h', 'iptypes.h', 'iphlpapi.h', 'mmsystem.h',
            'setupapi.h', 'cfgmgr32.h', 'devguid.h', 'regstr.h', 'sddl.h', 'aclapi.h', 'accctrl.h',
            'securitybaseapi.h', 'ntsecapi.h', 'wtsapi32.h', 'userenv.h', 'shcore.h', 'objidl.h',
            'unknwn.h', 'strsafe.h', 'sal.h', 'cstdio', 'cstdlib', 'cstring', 'cstdint', 'cstddef',
            'cwchar', 'cmath', 'ctime', 'cstdarg', 'cctype', 'cerrno', 'cassert', 'climits', 'cfloat',
            'string', 'vector', 'algorithm', 'memory', 'functional', 'unordered_map', 'map', 'set',
            'deque', 'queue', 'array', 'span', 'optional', 'variant', 'tuple', 'utility', 'limits',
            'type_traits', 'filesystem', 'fstream', 'sstream', 'iostream', 'iomanip', 'atomic',
            'thread', 'mutex', 'chrono', 'numeric', 'iterator', 'new', 'exception', 'stdexcept',
            'typeinfo', 'bitset', 'regex', 'random', 'charconv', 'compare', 'source_location',
            'concepts', 'coroutine', 'format', 'ranges', 'stop_token', 'semaphore', 'latch',
            'barrier', 'syncstream', 'expected', 'mdspan', 'print', 'stacktrace', 'bit',
            'numbers', 'ratio', 'locale', 'codecvt', 'strstream', 'streambuf', 'ios',
            'iosfwd', 'istream', 'ostream', 'list', 'forward_list', 'unordered_set',
            'scoped_allocator', 'shared_mutex', 'condition_variable', 'future', 'any',
            'string_view', 'system_error', 'cstdbool', 'cinttypes', 'cuchar', 'cwctype',
            'clocale', 'csetjmp', 'csignal', 'cfenv', 'complex', 'valarray', 'execution',
            'memory_resource'
        )
        $probe = Join-Path ([IO.Path]::GetTempPath()) ('mr-sysroot-' + [guid]::NewGuid() + '.cpp')
        $dep = "$probe.d"
        $present = $includes | Where-Object { Test-Path (Join-Path $includeOut ($_ -replace '/', '\')) }
        Set-Content -Path $probe -Value (($present | ForEach-Object { "#include <$_>" }) -join "`n") -Encoding ascii
        & $Clang --target=x86_64-pc-windows-msvc -std=c++20 -nostdinc -isystem $includeOut -isystem (Join-Path $clangRes.FullName 'include') -M -MF $dep $probe | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'could not compute the sysroot header closure with the bundled clang' }
        $depText = (Get-Content $dep -Raw) -replace "\\\r?\n", ' '
        $prefix = $includeOut.TrimEnd('\').ToLowerInvariant() + '\'
        $keep = @{}
        foreach ($token in ($depText -split '\s+')) {
            if (-not $token) { continue }
            $path = $token -replace '\\ ', ' '
            if ($path.ToLowerInvariant().StartsWith($prefix)) { $keep[$path.ToLowerInvariant()] = $true }
        }
        Get-ChildItem $includeOut -Recurse -File | Where-Object { -not $keep.ContainsKey($_.FullName.ToLowerInvariant()) } | Remove-Item -Force
        $removed = $true
        while ($removed) {
            $removed = $false
            $dirs = Get-ChildItem $includeOut -Recurse -Directory | Sort-Object { $_.FullName.Length } -Descending
            foreach ($dir in $dirs) {
                if (@(Get-ChildItem $dir.FullName -Force).Count -eq 0) {
                    Remove-Item -Force $dir.FullName
                    $removed = $true
                }
            }
        }
        Remove-Item -Force $probe, $dep -ErrorAction SilentlyContinue
    }
}

Write-Host "sysroot staged at $Out"
