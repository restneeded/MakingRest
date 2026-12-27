# Pinned downloads, for the build scripts to dot-source. An archive is used only when it has the
# exact size and SHA-256 of its pin, whether it was cached or just downloaded.

function Get-Sha256($path) {
    if (-not (Test-Path $path)) { return $null }
    return (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
}

function Test-DownloadCache($id, $pin, $path) {
    if (-not (Test-Path $path)) { return $false }
    $length = (Get-Item $path).Length
    if ($length -ne [uint64]$pin.size) {
        Write-Warning "$id cached archive size mismatch: expected $($pin.size), got $length"
        return $false
    }
    $actual = Get-Sha256 $path
    if ($actual -ne $pin.sha256.ToLower()) {
        Write-Warning "$id cached archive hash mismatch: expected $($pin.sha256), got $actual"
        return $false
    }
    return $true
}

# Leaves the archive of a pin at $path, and downloads it only when it is not there already.
function Save-Download($id, $pin, $url, $path) {
    if (Test-DownloadCache $id $pin $path) { return }
    if (Test-Path $path) { Remove-Item -Force $path }
    Write-Host "== Downloading $id ($(Split-Path -Leaf $path))"
    # Windows PowerShell spends most of a download on drawing its progress.
    $ProgressPreference = 'SilentlyContinue'
    $download = @{ Uri = $url; OutFile = $path; UseBasicParsing = $true }
    if ($url -match '^https://api\.github\.com/') {
        $download.Headers = @{ Accept = 'application/octet-stream'; 'X-GitHub-Api-Version' = '2022-11-28' }
    }
    Invoke-WebRequest @download
    if (-not (Test-DownloadCache $id $pin $path)) { throw "$id downloaded archive size or SHA-256 mismatch" }
}

function Find-7Zip {
    $candidates = @()
    $cmd = Get-Command 7z.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates += @(
        (Join-Path $env:ProgramFiles '7-Zip\7z.exe'),
        (Join-Path ${env:ProgramFiles(x86)} '7-Zip\7z.exe'),
        'C:\Program Files\7-Zip\7z.exe'
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path $candidate)) { return $candidate }
    }
    throw '7-Zip (7z.exe) is needed to unpack .xz and .7z payload archives'
}
