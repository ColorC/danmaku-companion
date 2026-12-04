# 安装包实测：静默安装 → 检查文件、PATH、卸载项 → 用新 PATH 跑 dmc → 静默卸载 → 检查没有残留。
# 用法：powershell -ExecutionPolicy Bypass -File installer\test-install.ps1 -Installer <exe 或 msi> -LogDir <目录>
# 会临时改当前用户的 PATH（安装包本来就会改）；结束时如果 PATH 和安装前不一致，按安装前的原值写回并判失败。
param(
    [Parameter(Mandatory = $true)][string]$Installer,
    [Parameter(Mandatory = $true)][string]$LogDir,
    [int]$Port = 19361
)
$ErrorActionPreference = "Stop"
$Installer = (Resolve-Path $Installer).Path
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$kind = [IO.Path]::GetExtension($Installer).ToLowerInvariant()
$log = Join-Path $LogDir "test-$($kind.TrimStart('.')).log"
"" | Set-Content -Encoding UTF8 $log
function Log([string]$m) { $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $m; Write-Host $line; Add-Content -Encoding UTF8 $log $line }

$AppId = "danmaku-companion"
$InstDir = Join-Path $env:LOCALAPPDATA "Programs\$AppId"
$BinDir = Join-Path $InstDir "bin"
$DataDir = Join-Path $env:LOCALAPPDATA $AppId
$failures = New-Object System.Collections.Generic.List[string]
function Check([bool]$ok, [string]$what) { if ($ok) { Log "  通过：$what" } else { Log "  失败：$what"; $failures.Add($what) } }

function Get-RawUserPath {
    $k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment")
    try {
        if ($k.GetValueNames() -notcontains "Path") { return @{ Exists = $false; Value = ""; Kind = "" } }
        return @{ Exists = $true; Value = [string]$k.GetValue("Path", "", "DoNotExpandEnvironmentNames"); Kind = [string]$k.GetValueKind("Path") }
    } finally { $k.Close() }
}
function Get-ArpEntries {
    $roots = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall"
    @(Get-ChildItem $roots -ErrorAction SilentlyContinue | ForEach-Object { Get-ItemProperty $_.PSPath } |
      Where-Object { $_.DisplayName -eq "弹幕伴玩" -or $_.PSChildName -eq $AppId } | ForEach-Object { $_.PSChildName })
    # 当前用户安装的 MSI 不写上面那个键，「应用」列表从 Windows Installer 登记里读
    Get-ChildItem "HKCU:\Software\Microsoft\Installer\Products" -ErrorAction SilentlyContinue |
      Where-Object { (Get-ItemProperty $_.PSPath).ProductName -eq "弹幕伴玩" } | ForEach-Object { "msi:$($_.PSChildName)" }
}
function Snapshot([string]$tag) {
    $p = Get-RawUserPath
    $s = [ordered]@{
        tag = $tag
        path_exists = $p.Exists; path_kind = $p.Kind; path_len = $p.Value.Length
        path_sha256 = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash([Text.Encoding]::UTF8.GetBytes($p.Value))).Replace("-", "")
        path_has_bin = ($p.Value -split ";" | Where-Object { $_.TrimEnd("\") -ieq $BinDir }).Count -gt 0
        install_dir_exists = Test-Path $InstDir
        install_files = if (Test-Path $InstDir) { @(Get-ChildItem -Recurse -File $InstDir).Count } else { 0 }
        arp_entries = @(Get-ArpEntries)
        hkcu_app_key = Test-Path "HKCU:\Software\$AppId"
        data_dir_entries = if (Test-Path $DataDir) { @(Get-ChildItem -Force $DataDir | ForEach-Object Name) } else { $null }
    }
    $json = $s | ConvertTo-Json -Compress
    Log "快照[$tag] $json"
    return $s
}

$origPath = Get-RawUserPath
Log "安装包：$Installer"
$before = Snapshot "安装前"
if ($before.install_dir_exists -or $before.arp_entries.Count -gt 0) { throw "安装前已存在安装目录或卸载项，先手动卸载再测" }

try {
    # ---- 安装 ----
    if ($kind -eq ".exe") {
        $p = Start-Process -FilePath $Installer -ArgumentList "/S" -PassThru -Wait
    } else {
        $p = Start-Process -FilePath "msiexec.exe" -ArgumentList @("/i", "`"$Installer`"", "/qn", "/norestart", "/l*v", "`"$(Join-Path $LogDir 'msi-install.log')`"") -PassThru -Wait
    }
    Log "安装进程退出码：$($p.ExitCode)"
    Check ($p.ExitCode -eq 0) "安装退出码为 0"
    $after = Snapshot "安装后"
    Check $after.install_dir_exists "安装目录存在：$InstDir"
    foreach ($f in "bin\dmc.exe", "bin\dmc-console.exe", "bin\dmc-align.exe", "bin\DirectML.dll", "maa-plugin\dmc_maa_plugin.dll",
                   "browser-ext\manifest.json", "browser-ext\dist\danmaku-companion.user.js",
                   "examples\demo-original-story\manifest.json", "examples\bucket-template\bucket.json",
                   "scripts\download-ocr-models.ps1", "README.md") {
        Check (Test-Path (Join-Path $InstDir $f)) "文件存在：$f"
    }
    Check $after.path_has_bin "用户 PATH 包含 $BinDir"
    Check ($after.arp_entries.Count -ge 1) "「应用」列表里有卸载项（$($after.arp_entries -join ', ')）"

    # ---- 用注册表里的新 PATH 跑 dmc（模拟新开的终端）----
    $machinePath = [Environment]::GetEnvironmentVariable("Path", "Machine")
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $env:Path = "$machinePath;$userPath"
    $resolved = (Get-Command dmc -ErrorAction SilentlyContinue).Source
    Log "新 PATH 下 dmc 解析到：$resolved"
    Check ($resolved -and $resolved.StartsWith($BinDir, [StringComparison]::OrdinalIgnoreCase)) "dmc 从安装目录解析"
    $tmpData = Join-Path $LogDir "dmc-data-$($kind.TrimStart('.'))"
    $ver = (& dmc --version 2>&1 | Out-String).Trim()
    Log "dmc --version → $ver"
    Check ($ver -match "\d+\.\d+\.\d+") "dmc --version 有输出"
    $demo = Join-Path $InstDir "examples\demo-original-story"
    $replay = (& dmc --data-dir $tmpData replay (Join-Path $demo "demo-events.jsonl") --pack $demo --dry-run 2>&1 | Out-String)
    $last = ($replay.Trim() -split "`n")[-1]
    Log "dmc replay --dry-run 末行：$last"
    Check ($replay -match "产出 30 个动作") "示例包回放产出 30 个动作"

    $ws = Start-Process -FilePath (Join-Path $BinDir "dmc.exe") -ArgumentList @("--data-dir", "`"$tmpData`"", "web-sync", "--data", "`"$demo`"", "--port", "$Port") -PassThru -WindowStyle Hidden
    Log "dmc web-sync 已启动，PID $($ws.Id)"
    $health = $null
    for ($i = 0; $i -lt 30 -and -not $health; $i++) {
        Start-Sleep -Milliseconds 300
        try { $health = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/v1/health" -TimeoutSec 2 } catch { }
    }
    Log ("web-sync /v1/health → " + ($health | ConvertTo-Json -Compress -Depth 4))
    Check ($null -ne $health) "dmc web-sync 在 127.0.0.1:$Port 应答"
    Stop-Process -Id $ws.Id -ErrorAction SilentlyContinue
    $ws.WaitForExit(5000) | Out-Null
    Log "已结束 web-sync（PID $($ws.Id)）"

    # ---- 卸载 ----
    if ($kind -eq ".exe") {
        $u = Start-Process -FilePath (Join-Path $InstDir "uninstall.exe") -ArgumentList "/S" -PassThru -Wait
        Log "卸载程序退出码：$($u.ExitCode)"
        # NSIS 卸载程序会把自己复制到临时目录再运行，等安装目录消失
        for ($i = 0; $i -lt 60 -and (Test-Path $InstDir); $i++) { Start-Sleep -Milliseconds 500 }
    } else {
        $u = Start-Process -FilePath "msiexec.exe" -ArgumentList @("/x", "`"$Installer`"", "/qn", "/norestart", "/l*v", "`"$(Join-Path $LogDir 'msi-uninstall.log')`"") -PassThru -Wait
        Log "卸载退出码：$($u.ExitCode)"
    }
    Check ($u.ExitCode -eq 0) "卸载退出码为 0"
    $gone = Snapshot "卸载后"
    Check (-not $gone.install_dir_exists) "安装目录已删除"
    Check (-not $gone.path_has_bin) "PATH 里已没有 $BinDir"
    Check ($gone.path_sha256 -eq $before.path_sha256 -and $gone.path_kind -eq $before.path_kind) "用户 PATH 与安装前逐字一致（类型 $($gone.path_kind)）"
    Check ($gone.arp_entries.Count -eq 0) "卸载项已删除"
    Check (-not $gone.hkcu_app_key) "HKCU\Software\$AppId 已删除"
    Check (-not (Test-Path (Join-Path $env:LOCALAPPDATA "Programs\$AppId"))) "Programs 下没有残留目录"
    Check ((ConvertTo-Json $gone.data_dir_entries) -eq (ConvertTo-Json $before.data_dir_entries)) "用户数据目录 $DataDir 与安装前相同（安装包不碰它）"
} finally {
    $now = Get-RawUserPath
    if ($now.Value -cne $origPath.Value -or $now.Kind -ne $origPath.Kind) {
        $k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
        if ($origPath.Exists) { $k.SetValue("Path", $origPath.Value, [Microsoft.Win32.RegistryValueKind]$origPath.Kind) } else { $k.DeleteValue("Path", $false) }
        $k.Close()
        Log "警告：PATH 与安装前不一致，已按原值写回"
        $failures.Add("PATH 需要手动写回")
    }
}
if ($failures.Count -eq 0) { Log "结论：全部通过"; exit 0 } else { Log "结论：$($failures.Count) 项失败：$($failures -join '；')"; exit 1 }
