# Puts together the Unity asset decoder: an embedded Python, UnityPy, and scripts/unitypy.
#
#   pwsh scripts/build-unitypy.ps1 -Out <dir> [-Root <repo>] [-Cache <dir>]
#
# UnityPy is the download of the unitypy row in payload/pins.toml: its source at one commit. What
# it needs to run is pinned below. Each is checked against its exact size and SHA-256. Nothing is
# compiled or installed, and no Python of this PC is used.
#
# scripts/unitypy/test_unity_assets.py has to pass with the result, which is then kept in -Cache,
# under a name that changes with any of these inputs.

param(
    [Parameter(Mandatory)][string]$Out,
    [string]$Root = '',
    [string]$Cache = ''
)

$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
if (-not $Cache) { $Cache = Join-Path $Root 'target\payload-cache' }
. (Join-Path $PSScriptRoot 'downloads.ps1')
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$inputs = Join-Path $PSScriptRoot 'unitypy'
$fixtures = Join-Path $Root 'fixtures\unity'

# The row is read here, so this also runs before makingrest-wb is built.
$row = [regex]::Match(
    [IO.File]::ReadAllText((Join-Path $Root 'payload\pins.toml')),
    '(?ms)^\[entries\.unitypy\]\s*$(.*?)(?=^\[|\z)').Groups[1].Value
function Get-PinValue([string]$Name) {
    $match = [regex]::Match($row, "(?m)^$Name = `"?([^`"\r\n]+)`"?\s*$")
    if (-not $match.Success) { throw "the unitypy pin has no $Name" }
    return $match.Groups[1].Value
}
$url = Get-PinValue 'url'
if ($url -notmatch '/([0-9a-f]{40})\.zip$') { throw "the UnityPy source is not pinned to a commit: $url" }
$commit = $Matches[1]

$pins = [ordered]@{
    unitypy = [pscustomobject]@{
        url = $url
        archive = Get-PinValue 'archive'
        sha256 = Get-PinValue 'sha256'
        size = Get-PinValue 'size'
    }
    # The TypeTrees of every Unity version. The source only has a Git LFS pointer to it.
    typetrees = [pscustomobject]@{
        url = "https://media.githubusercontent.com/media/K0lb3/UnityPy/$commit/UnityPy/resources/lzma.tpk"
        archive = "UnityPy-$commit-lzma.tpk"
        sha256 = '992f93470c19f43805cd443ce6b74c9d79e5d12ebae1c9b77112de73e909478c'
        size = 207719
    }
    python = [pscustomobject]@{
        url = 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip'
        archive = 'python-3.12.10-embed-amd64.zip'
        sha256 = '4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3'
        size = 11133606
    }
    tpk_ar = [pscustomobject]@{
        url = 'https://files.pythonhosted.org/packages/fa/02/654a73cbd323970b5c1551881968dbadec1d697984fff5fdd33b66764dfc/tpk_ar-0.2.4.tar.gz'
        archive = 'tpk_ar-0.2.4.tar.gz'
        sha256 = 'd64897e5a0bcddd58e8a7d4dd922f372da984a0f98bc3b460ec869aab906ee78'
        size = 10796
    }
    lz4 = [pscustomobject]@{
        url = 'https://files.pythonhosted.org/packages/a5/0b/a54cd7406995ab097fceb907c7eb13a6ddd49e0b231e448f1a81a50af65c/lz4-4.4.5-cp312-cp312-win_amd64.whl'
        archive = 'lz4-4.4.5-cp312-cp312-win_amd64.whl'
        sha256 = '713a777de88a73425cf08eb11f742cd2c98628e79a8673d6a52e3c5f0c116f33'
        size = 99497
    }
    brotli = [pscustomobject]@{
        url = 'https://files.pythonhosted.org/packages/3e/82/b7f6c56393f2224ff4108cf1cc255921be1c0ae5962163edbe367c8a55bc/brotli-1.2.1-cp312-cp312-win_amd64.whl'
        archive = 'brotli-1.2.1-cp312-cp312-win_amd64.whl'
        sha256 = 'f5342b8256476554b4045db8b7bf4dc4044d0405485f220f0cd80764bc0d7faf'
        size = 371081
    }
    attrs = [pscustomobject]@{
        url = 'https://files.pythonhosted.org/packages/92/bc/6d77147126e7a81d55e070bd81afc89fdfaf515864afa20c1c63c4b9188b/attrs-26.2.0-py3-none-any.whl'
        archive = 'attrs-26.2.0-py3-none-any.whl'
        sha256 = '8ce5fc34601b12750c76ec11f80e940ae90a292b2f881d7f20a2a5a7a6a5f410'
        size = 70706
    }
}

# What the result depends on, without line endings that Git may have changed.
$text = "$($pins.unitypy.sha256)`n"
foreach ($file in (Get-Item $PSCommandPath), (Get-Item (Join-Path $inputs 'unity_assets.py')), (Get-Item (Join-Path $inputs 'test_unity_assets.py'))) {
    $text += "$($file.Name)`n" + [IO.File]::ReadAllText($file.FullName).Replace("`r`n", "`n")
}
$sha = [Security.Cryptography.SHA256]::Create()
$key = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)) | ForEach-Object { $_.ToString('x2') })
$built = Join-Path $Cache "unitypy-$($key.Substring(0, 16))"

if (-not (Test-Path (Join-Path $built 'unity_assets.py'))) {
    New-Item -ItemType Directory -Force $Cache | Out-Null
    foreach ($id in $pins.Keys) { Save-Download $id $pins[$id] $pins[$id].url (Join-Path $Cache $pins[$id].archive) }

    $work = Join-Path ([IO.Path]::GetTempPath()) ('mr-unitypy-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
    $staging = "$built.partial"
    try {
        foreach ($id in $pins.Keys) {
            if ($id -eq 'typetrees') { continue }
            New-Item -ItemType Directory -Force (Join-Path $work $id) | Out-Null
            & $tar -xf (Join-Path $Cache $pins[$id].archive) -C (Join-Path $work $id)
            if ($LASTEXITCODE -ne 0) { throw "tar failed to extract $($pins[$id].archive)" }
        }
        Write-Host "== Putting together UnityPy $($commit.Substring(0, 12))"
        foreach ($stale in $staging, $built) {
            if (Test-Path $stale) { Remove-Item -Recurse -Force $stale }
        }
        $lib = Join-Path $staging 'lib'
        $licenses = Join-Path $staging 'licenses'
        New-Item -ItemType Directory -Force $lib, $licenses | Out-Null
        Copy-Item -Recurse "$work\python\*" $staging
        # It reads files that can be anything, and needs no TLS or database for that. tpk_ar imports
        # urllib, which needs _socket.
        foreach ($name in '_ssl.pyd', 'libssl-3.dll', '_sqlite3.pyd', 'sqlite3.dll') {
            Remove-Item -Force (Join-Path $staging $name)
        }
        $source = "$work\unitypy\UnityPy-$commit"
        Copy-Item -Recurse "$source\UnityPy", "$work\tpk_ar\tpk_ar-0.2.4\tpk_ar", "$work\lz4\lz4", "$work\attrs\attr", "$work\attrs\attrs" $lib
        Copy-Item "$work\brotli\brotli.py", "$work\brotli\_brotli.cp312-win_amd64.pyd" $lib
        Copy-Item -Force (Join-Path $Cache $pins.typetrees.archive) "$lib\UnityPy\resources\lzma.tpk"
        Copy-Item "$source\LICENSE" "$licenses\UnityPy-LICENSE.txt"
        Copy-Item "$work\tpk_ar\tpk_ar-0.2.4\LICENSE" "$licenses\tpk_ar-LICENSE.txt"
        Copy-Item "$work\lz4\lz4-4.4.5.dist-info\licenses\LICENSE" "$licenses\lz4-LICENSE.txt"
        Copy-Item "$work\brotli\brotli-1.2.1.dist-info\licenses\LICENSE" "$licenses\brotli-LICENSE.txt"
        Copy-Item "$work\attrs\attrs-26.2.0.dist-info\licenses\LICENSE" "$licenses\attrs-LICENSE.txt"
        Copy-Item (Join-Path $inputs 'unity_assets.py') $staging

        & "$staging\python.exe" -I -B (Join-Path $inputs 'test_unity_assets.py') $staging $fixtures | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "the Unity asset decoder failed its test with $LASTEXITCODE" }
        Move-Item $staging $built
    } finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item -Recurse (Join-Path $built '*') $Out
Write-Host "unitypy staged at $Out"
