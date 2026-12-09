# Adds a folder to, or removes it from, the current user's PATH.
#
# The value is read and written raw, so entries such as %USERPROFILE%\bin stay unexpanded,
# and it is written back as REG_EXPAND_SZ. Nothing outside HKCU\Environment is touched,
# so no admin rights are needed. Other programs see the change in new windows.
param(
    [Parameter(Mandatory = $true)][ValidateSet('Add', 'Remove')][string]$Action,
    [Parameter(Mandatory = $true)][string]$Dir
)

$ErrorActionPreference = 'Stop'
$Dir = $Dir.TrimEnd('\')
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
try {
    $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $entries = @($raw -split ';' | Where-Object { $_ -ne '' })
    $kept = @($entries | Where-Object { $_.TrimEnd('\') -ine $Dir })
    if ($Action -eq 'Add') { $kept += $Dir }
    $new = $kept -join ';'
    if ($new -ne $raw) {
        $key.SetValue('Path', $new, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    }
}
finally {
    $key.Close()
}

# Setting and clearing a throwaway variable through .NET broadcasts WM_SETTINGCHANGE, so
# Explorer and new terminals pick up the new PATH without a sign out.
[Environment]::SetEnvironmentVariable('MAKINGREST_PATH_REFRESH', '1', 'User')
[Environment]::SetEnvironmentVariable('MAKINGREST_PATH_REFRESH', $null, 'User')
