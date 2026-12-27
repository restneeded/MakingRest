# Adds a folder to, or removes it from, the current user's PATH.
#
# The value is read and written raw, so entries such as %USERPROFILE%\bin stay unexpanded,
# and it is written back as REG_EXPAND_SZ. Nothing outside HKCU\Environment is touched,
# so no admin rights are needed. Other programs see the change in new windows.
param(
    [Parameter(Mandatory = $true)][ValidateSet('Add', 'Remove')][string]$Action,
    [Parameter(Mandatory = $true)][string]$Dir,
    # Under HKCU. Tests give another one.
    [string]$KeyName = 'Environment'
)

$ErrorActionPreference = 'Stop'
$Dir = $Dir.TrimEnd('\')
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($KeyName, $true)
try {
    $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $entries = @($raw -split ';' | Where-Object { $_ -ne '' })
    $kept = @($entries | Where-Object { $_.TrimEnd('\') -ine $Dir })
    # An update finds the folder already there. Then nothing is written or announced, as every
    # announcement makes Explorer redraw the desktop.
    if ($Action -eq 'Add' -and $kept.Count -lt $entries.Count) { return }
    if ($Action -eq 'Add') { $kept += $Dir }
    $new = $kept -join ';'
    if ($new -eq $raw) { return }
    $key.SetValue('Path', $new, [Microsoft.Win32.RegistryValueKind]::ExpandString)
}
finally {
    $key.Close()
}

if ($KeyName -ne 'Environment') { return }
# Setting and clearing a throwaway variable through .NET broadcasts WM_SETTINGCHANGE, so
# Explorer and new terminals pick up the new PATH without a sign out.
[Environment]::SetEnvironmentVariable('MAKINGREST_PATH_REFRESH', '1', 'User')
[Environment]::SetEnvironmentVariable('MAKINGREST_PATH_REFRESH', $null, 'User')
