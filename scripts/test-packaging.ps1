# Checks that the release ships Ghidra and its JDK, and nothing of RestDecomp.
#
#   pwsh scripts/test-packaging.ps1 [-Root <repo>] [-Stage <installer stage>]
#                                   [-Installer <main setup.exe>] [-Agent <DMA helper setup.exe>]
#
# Without -Installer and -Agent only the stage is checked. build-installer.ps1 passes all of
# them. The main installer is listed with 7-Zip, so this reads what it really holds.

param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot),
    [string]$Stage = '',
    [string]$Installer = '',
    [string]$Agent = ''
)

$ErrorActionPreference = 'Stop'
if (-not $Stage) { $Stage = Join-Path $Root 'target\installer-stage' }
$Stage = (Resolve-Path $Stage).Path.TrimEnd('\')
$unwanted = 'restdecomp|(^|[\\/])blood'
$problems = New-Object System.Collections.Generic.List[string]

# 1. The staged files, which are also what a run uses.
$staged = @(Get-ChildItem $Stage -Recurse -File -Force | ForEach-Object { $_.FullName.Substring($Stage.Length + 1) })
$staged -match $unwanted | ForEach-Object { $problems.Add("the stage has $_") }

$ghidra = 'payload\tools\ghidra'
$required = @(
    "$ghidra\support\analyzeHeadless.bat"
    "$ghidra\support\launch.bat"
    "$ghidra\support\launch.properties"
    "$ghidra\Ghidra\Features\Base\lib\Base.jar"
    "$ghidra\Ghidra\Features\Decompiler\lib\Decompiler.jar"
    "$ghidra\Ghidra\Features\Decompiler\os\win_x86_64\decompile.exe"
    "$ghidra\Ghidra\Features\MicrosoftDemangler\lib\MicrosoftDemangler.jar"
    "$ghidra\Ghidra\Framework\SoftwareModeling\lib\SoftwareModeling.jar"
    "$ghidra\Ghidra\Processors\x86\data\languages\x86-64.sla"
    'payload\tools\jdk\bin\java.exe'
)
$required += 'vs2019', 'vs2022', 'mingw6', 'mingw12', 'mingw14', 'mingw16' | ForEach-Object {
    "$ghidra\Ghidra\Features\FunctionID\data\${_}_x64.fidbf"
    "$ghidra\Ghidra\Features\FunctionID\data\${_}_x86.fidbf"
}
$scripts = @(Get-ChildItem (Join-Path $Root 'payload\ghidra_scripts\makingrest') -Filter '*.java' -File)
if ($scripts.Count -eq 0) { $problems.Add('the repository has no Ghidra scripts') }
$required += $scripts | ForEach-Object { "payload\ghidra_scripts\makingrest\$($_.Name)" }
$required | Where-Object { $staged -notcontains $_ } | ForEach-Object { $problems.Add("the stage lacks $_") }

# 2. The manifest, which is how a run finds its tools, and the notices.
$manifest = Get-Content -Raw (Join-Path $Stage 'payload\manifest.json') | ConvertFrom-Json
$ids = @($manifest.entries.PSObject.Properties | ForEach-Object { $_.Name })
foreach ($id in 'ghidra', 'jdk') {
    if ($ids -notcontains $id) { $problems.Add("the manifest lacks $id") }
}
foreach ($file in 'manifest.json', 'licenses\MakingRest-NOTICE.txt') {
    if (Select-String -Quiet -Path (Join-Path $Stage "payload\$file") -Pattern 'restdecomp') {
        $problems.Add("$file names RestDecomp")
    }
}

# 3. The main installer: nothing of RestDecomp, and every staged file of Ghidra and the JDK.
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
    @($packed) -match $unwanted | ForEach-Object { $problems.Add("the installer has $_") }
    $expected = @($staged | Where-Object { $_ -match '^payload\\(tools\\(ghidra|jdk)|ghidra_scripts)\\' })
    $missing = @($expected | Where-Object { -not $packed.Contains($_) })
    if ($missing.Count) {
        $problems.Add("the installer lacks $($missing.Count) of $($expected.Count) Ghidra and JDK files, such as $($missing[0])")
    }
    Write-Host "installer   $($packed.Count) entries, with $($expected.Count - $missing.Count) of $($expected.Count) Ghidra and JDK files"
}

# 4. The DMA helper is one program, not an archive, so its bytes are searched.
if ($Agent) {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes((Resolve-Path $Agent).Path))
    if ($text -match 'restdecomp') { $problems.Add('the DMA helper names RestDecomp') }
    Write-Host "dma helper  $($text.Length) bytes searched"
}

if ($problems.Count) { throw "packaging is wrong:`n  $($problems -join "`n  ")" }
Write-Host "stage       $($staged.Count) files, with Ghidra and the JDK and without RestDecomp"
