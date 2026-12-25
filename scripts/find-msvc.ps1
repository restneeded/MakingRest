# Finds the installed Windows SDK and Visual Studio 2022 C++ tools. Dot-source this file: the
# sysroot and the function ID databases must come from the same ones.
function Find-Msvc {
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
    [pscustomobject]@{ KitsRoot = $kitsRoot; KitsVersion = $kitsVersion; MsvcRoot = $msvcRoot }
}
