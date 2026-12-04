# 把一个目录加入或移出「当前用户」的 PATH（HKCU\Environment\Path），供 NSIS 安装包调用。
# 原样读写注册表里的字符串（不展开 %VAR%），保留原来的类型；只动与目标完全相同的那一项。
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [switch]$Add,
    [switch]$Remove
)
$ErrorActionPreference = "Stop"
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
try {
    $names = $key.GetValueNames()
    $exists = $names -contains "Path"
    $raw = if ($exists) { [string]$key.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) } else { "" }
    $kind = if ($exists) { $key.GetValueKind("Path") } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
    $target = $Dir.TrimEnd("\")
    $parts = @($raw -split ";" | Where-Object { $_ -ne "" })
    $same = { param($p) $p.TrimEnd("\") -ieq $target }
    if ($Add) {
        if (@($parts | Where-Object { & $same $_ }).Count -gt 0) { Write-Output "PATH 已包含 $target"; return }
        $new = if ($raw -eq "") { $target } elseif ($raw.EndsWith(";")) { "$raw$target" } else { "$raw;$target" }
        $key.SetValue("Path", $new, $kind)
        Write-Output "已加入 PATH：$target"
    } elseif ($Remove) {
        if (-not $exists) { return }
        $kept = @($raw -split ";" | Where-Object { -not ($_ -ne "" -and (& $same $_)) })
        $new = $kept -join ";"
        if ($new -ceq $raw) { Write-Output "PATH 里没有 $target"; return }
        if ($new -eq "") { $key.DeleteValue("Path") } else { $key.SetValue("Path", $new, $kind) }
        Write-Output "已移出 PATH：$target"
    } else {
        throw "需要 -Add 或 -Remove"
    }
} finally {
    $key.Close()
}
