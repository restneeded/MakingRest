# Checks that the release ships its analysis tools.
#
#   pwsh scripts/test-packaging.ps1 [-Root <repo>] [-Stage <installer stage>]
#                                   [-Installer <main setup.exe>]
#
# Without -Installer only the stage is checked. build-installer.ps1 passes both.
# The main installer is listed with 7-Zip, so this reads what it really holds.

param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Stage = '',
    [string]$Installer = ''
)

$ErrorActionPreference = 'Stop'
if (-not $Stage) { $Stage = Join-Path $Root 'target\installer-stage' }
$Stage = (Resolve-Path $Stage).Path.TrimEnd('\')
$problems = New-Object System.Collections.Generic.List[string]

# 1. The staged files, which are also what a run uses.
$staged = @(Get-ChildItem $Stage -Recurse -File -Force | ForEach-Object { $_.FullName.Substring($Stage.Length + 1) })

$required = @(
    'payload\tools\frida\frida-inject.exe'
    'payload\tools\il2cppdumper\Il2CppDumper.exe'
    'payload\tools\cpp2il\Cpp2IL.exe'
    'payload\tools\cpp2il\LICENSE'
    'payload\licenses\upstream\cpp2il-LICENSE.txt'
    'payload\tools\unitypy\python.exe'
    'payload\tools\unitypy\unity_assets.py'
    'payload\tools\unitypy\lib\UnityPy\resources\lzma.tpk'
    'payload\tools\unitypy\licenses\UnityPy-LICENSE.txt'
    'payload\licenses\upstream\unitypy-lz4-LICENSE.txt'
    'payload\tools\renderdoc\render_capture.exe'
    'payload\tools\renderdoc\renderdoc.dll'
    'payload\tools\renderdoc\licenses\RenderDoc-LICENSE.md'
    'payload\tools\dnspyex\dnSpy.Console.exe'
    'payload\tools\zword\zword-mcp.exe'
    'payload\tools\zword\zword.exe'
    'payload\tools\zword\LICENSE'
    'payload\tools\zword\THIRD-PARTY-NOTICES.txt'
    'payload\tools\die\diec.exe'
    'payload\tools\memprocfs\MemProcFS.exe'
    'payload\templates\external\ironshield\tvk.sys'
    'payload\templates\external\ironshield\USAGE.md'
    'payload\toolchains\llvm\bin\clang++.exe'
)
$required | Where-Object { $staged -notcontains $_ } | ForEach-Object { $problems.Add("the stage lacks $_") }

# 2. The manifest, which is how a run finds its tools.
$manifest = Get-Content -Raw (Join-Path $Stage 'payload\manifest.json') | ConvertFrom-Json
$ids = @($manifest.entries.PSObject.Properties | ForEach-Object { $_.Name })
foreach ($id in 'frida', 'il2cppdumper', 'cpp2il', 'unitypy', 'renderdoc', 'dnspyex', 'zword', 'detect-it-easy', 'memprocfs', 'llvm') {
    if ($ids -notcontains $id) { $problems.Add("the manifest lacks $id") }
}

# 3. The main installer: every staged file of the tools.
if ($Installer) {
    $zip7 = @(
        (Get-Command 7z.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source })
        (Join-Path $env:ProgramFiles '7-Zip\7z.exe')
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $zip7) { throw '7-Zip (7z.exe) is needed to list the installer' }
    $listing = @(& $zip7 l -slt -ba -sccUTF-8 $Installer)
    if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to list $Installer" }
    $packed = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in $listing) {
        if ($line.StartsWith('Path = ')) { [void]$packed.Add($line.Substring(7).Replace('/', '\')) }
    }
    $expected = @($staged | Where-Object { $_ -match '^payload\\tools\\' })
    $expected += @('payload\templates\external\ironshield\tvk.sys', 'payload\templates\external\ironshield\USAGE.md')
    $missing = @($expected | Where-Object { -not $packed.Contains($_) })
    if ($missing.Count) {
        $problems.Add("the installer lacks $($missing.Count) of $($expected.Count) tool files, such as $($missing[0])")
    }
    Write-Host "installer   $($packed.Count) entries, with $($expected.Count - $missing.Count) of $($expected.Count) tool files"
}

if ($problems.Count) { throw "packaging is wrong:`n  $($problems -join "`n  ")" }
Write-Host "stage       $($staged.Count) files, with the analysis tools"
