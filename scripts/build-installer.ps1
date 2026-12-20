# Builds the per user Windows installer for MakingRest.
#
#   pwsh scripts/build-installer.ps1
#
# Steps: build the CLI and the helper in release, install the app's front end packages,
# then let the Tauri CLI build the app and wrap everything in an NSIS installer. The
# installer lands in target\release\bundle\nsis.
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
    Step 'Building the CLI, helper, workbench, and agent'
    Native cargo build --release --locked -p makingrest-cli -p makingrest-helper -p makingrest-workbench -p makingrest-remote
    Check 'cargo build'

    # The CLI is copied aside before Tauri builds the app, so nothing the app build writes
    # into target\release can end up in the installer in its place.
    $stage = Join-Path $root 'target\installer-stage'
    New-Item -ItemType Directory -Force $stage | Out-Null
    foreach ($exe in 'makingrest.exe', 'makingrest-helper.exe') {
        Copy-Item -Force (Join-Path $root "target\release\$exe") (Join-Path $stage $exe)
    }

    # The agent ships with the static CRT so no VC runtime is needed on the game PC.
    Step 'Building the agent with the static CRT'
    Native cargo rustc --release --locked -p makingrest-remote --bin makingrest-agent -- -C target-feature=+crt-static
    Check 'cargo rustc makingrest-agent'

    Step 'Staging the bundled payload'
    & (Join-Path $root 'scripts\build-payload.ps1') -Root $root -Wb (Join-Path $root 'target\release\makingrest-wb.exe') -Version '1.0.0'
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
    $hash = (Get-FileHash $installer.FullName -Algorithm SHA256).Hash.ToLower()
    Step 'Done'
    Write-Host "installer $($installer.FullName)"
    Write-Host ("size      {0:N0} bytes" -f $installer.Length)
    Write-Host "sha256    $hash"
}
finally {
    Pop-Location
}
