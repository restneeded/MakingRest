# Unpacks a built main installer without installing it, for the live tests to run what ships.
#
#   pwsh scripts/expand-installer.ps1 -Out <dir> [-From <installer or its folder>]
#
# The folder is laid out like an installation, so it can be MAKINGREST_ROOT. It has to be new or
# empty. All of the payload is checked against its manifest. It needs 7-Zip.

param(
    [Parameter(Mandatory = $true)][string]$Out,
    [string]$From = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\installer-output')
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'downloads.ps1')

$installer = @(Get-Item $From)
if ($installer[0].PSIsContainer) {
    $installer = @(Get-ChildItem $From -Filter '*-setup.exe' | Where-Object { $_.Name -notmatch 'DMA_Helper' })
    if ($installer.Count -ne 1) { throw "expected one main installer in $From, found $($installer.Count)" }
}
if ((Test-Path $Out) -and @(Get-ChildItem -Force $Out).Count) { throw "$Out is not empty" }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

Write-Host "== Unpacking $($installer[0].Name)"
& (Find-7Zip) x -y "-o$Out" $installer[0].FullName | Out-Null
if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to extract $($installer[0].FullName)" }

$wb = Join-Path $Out 'payload\bin\makingrest-wb.exe'
foreach ($file in $wb, (Join-Path $Out 'payload\manifest.json')) {
    if (-not (Test-Path $file)) { throw "the installer has no $($file.Substring($Out.Length + 1))" }
}
$before = $env:MAKINGREST_ROOT
$env:MAKINGREST_ROOT = $Out
try {
    $result = & {
        $ErrorActionPreference = 'Continue'
        & $wb payload verify-all 2>&1 | ForEach-Object { "$_" }
    }
    if ($LASTEXITCODE -ne 0) { throw "the payload does not match its manifest:`n$($result | Out-String)" }
} finally {
    $env:MAKINGREST_ROOT = $before
}
Write-Host "unpacked to $Out"
