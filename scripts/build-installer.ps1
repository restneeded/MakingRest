# Builds the per user Windows installer for MakingRest and the DMA helper installer.
#
#   pwsh scripts/build-installer.ps1
#
# Steps: build the CLI, helper, workbench, app, and static-CRT DMA agent in release,
# stage the bundled payload, then let the Tauri CLI build the app and wrap it in an NSIS
# installer. The final two files land in target\installer-output:
#   MakingRest_<version>_x64-setup.exe             desktop app + CLI + workbench + payload
#   MakingRest_DMA_Helper_<version>_x64-setup.exe  self-installing agent for the game PC
#
# Signing is off for now. To sign later, set MAKINGREST_SIGN_COMMAND to a command Tauri can
# run on each file, with %1 where the file path goes, for example:
#   signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /sha1 <thumbprint> "%1"
# The script then passes it to Tauri as bundle.windows.signCommand, which signs the app,
# the bundled CLI, and the installer itself.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$app = Join-Path $root 'crates\makingrest-app'
$ui = Join-Path $app 'ui'

function Step($text) { Write-Host "`n== $text" }
function Check($what) { if ($LASTEXITCODE -ne 0) { throw "$what failed with exit code $LASTEXITCODE" } }
# Windows PowerShell 5.1 turns a native program's stderr into errors when output is
# redirected, and cargo and npm print progress on stderr. Native calls go through this so
# only their exit code decides success.
function Native { $ErrorActionPreference = 'Continue'; $exe, $rest = $args; & $exe @rest 2>&1 | ForEach-Object { "$_" } }

Push-Location $root
try {
    $versionLine = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "([^"]+)"' | Select-Object -First 1
    if (-not $versionLine) { throw 'workspace version missing from Cargo.toml' }
    $version = $versionLine.Matches[0].Groups[1].Value
    Write-Host "MakingRest $version"

    Step 'Building the CLI, helper, workbench, and agent'
    Native cargo build --release --locked -p makingrest-cli -p makingrest-helper -p makingrest-workbench -p makingrest-remote
    Check 'cargo build'
    Native cargo build --release --locked -p makingrest-access --bin makingrest-xhunter2-bridge
    Check 'cargo build xhunter2 bridge'

    # The CLI is copied aside before Tauri builds the app, so nothing the app build writes
    # into target\release can end up in the installer in its place.
    $stage = Join-Path $root 'target\installer-stage'
    New-Item -ItemType Directory -Force $stage | Out-Null
    foreach ($exe in 'makingrest.exe', 'makingrest-helper.exe') {
        Copy-Item -Force (Join-Path $root "target\release\$exe") (Join-Path $stage $exe)
    }

    # The agent ships with the static CRT so no VC runtime is needed on the game PC.
    Step 'Building the agent with the static CRT'
    Native cargo rustc --release --locked -p makingrest-remote --bin makingrest-agent '--' -C target-feature=+crt-static
    Check 'cargo rustc makingrest-agent'

    Step 'Staging the bundled payload'
    & (Join-Path $root 'scripts\build-payload.ps1') -Root $root -Wb (Join-Path $root 'target\release\makingrest-wb.exe') -Version $version
    if ($LASTEXITCODE -ne 0) { throw 'build-payload failed' }

    Step 'Installing front end packages'
    Push-Location $ui
    Native npm ci --no-audit --no-fund
    Check 'npm ci'
    Pop-Location

    $configs = @('--config', (Join-Path $app 'tauri.installer.conf.json'))
    $signConfig = $null
    if ($env:MAKINGREST_SIGN_COMMAND) {
        Step 'Signing is on'
        $signConfig = Join-Path ([IO.Path]::GetTempPath()) 'makingrest-sign.conf.json'
        @{ bundle = @{ windows = @{ signCommand = $env:MAKINGREST_SIGN_COMMAND } } } |
            ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 $signConfig
        $configs += @('--config', $signConfig)
    }

    Step 'Building the app and the installer'
    Push-Location $app
    Native (Join-Path $ui 'node_modules\.bin\tauri.cmd') build --ci @configs
    Check 'tauri build'
    Pop-Location
    if ($signConfig) { Remove-Item $signConfig -ErrorAction SilentlyContinue }

    $installer = Get-ChildItem (Join-Path $root 'target\release\bundle\nsis') -Filter '*-setup.exe' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $installer) { throw 'the installer was not produced' }
    $agent = Join-Path $root 'target\release\makingrest-agent.exe'
    if (-not (Test-Path $agent)) { throw 'the DMA helper was not produced' }

    # Keep the two delivered installers together and nothing else.
    $outDir = Join-Path $root 'target\installer-output'
    if (Test-Path $outDir) { Remove-Item -Recurse -Force $outDir }
    New-Item -ItemType Directory -Force $outDir | Out-Null
    $installerOut = Join-Path $outDir "MakingRest_${version}_x64-setup.exe"
    $agentOut = Join-Path $outDir "MakingRest_DMA_Helper_${version}_x64-setup.exe"
    Copy-Item -Force $installer.FullName $installerOut
    Copy-Item -Force $agent $agentOut

    Step 'Checking what the installer holds'
    & (Join-Path $root 'scripts\test-packaging.ps1') -Stage $stage -Installer $installerOut

    $installerHash = (Get-FileHash $installerOut -Algorithm SHA256).Hash.ToLower()
    $agentHash = (Get-FileHash $agentOut -Algorithm SHA256).Hash.ToLower()
    Step 'Done'
    Write-Host "installer  $installerOut"
    Write-Host ("  size     {0:N0} bytes" -f (Get-Item $installerOut).Length)
    Write-Host "  sha256   $installerHash"
    Write-Host "dma helper $agentOut"
    Write-Host ("  size     {0:N0} bytes" -f (Get-Item $agentOut).Length)
    Write-Host "  sha256   $agentHash"
}
finally {
    Pop-Location
}
