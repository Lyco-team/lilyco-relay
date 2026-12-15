<#
.SYNOPSIS
    lilyco-relay 一键安装 / 升级脚本 (Windows PowerShell 7+)

.DESCRIPTION
    克隆源码（含 ysm-web 编译依赖）→ 构建 relay-proxy → 构建同源前端 →
    生成配置与 env → 可选注册为计划任务自启动 → 健康检查。

    Windows 下私有网关的 --init-private 需要 Unix 0700 目录权限，故本脚本默认
    使用 public 模式（config/gateway.toml + RELAY_PROXY_BIND）。私有网关请在
    Linux/macOS 上使用 install.sh，或用 WSL2。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 `
        -Mode public -Port 8091 -HubUrl "http://127.0.0.1:57900/v1" -HubKey "xxx"

.NOTES
    详细文档见 docs/GETTING_STARTED.md。遵循 lyco_dev：显式开关、零信任、可回滚。
#>
[CmdletBinding()]
param(
    [string]$RepoUrl   = "https://github.com/Lyco-team/lilyco-relay.git",
    [string]$YsmUrl    = "https://github.com/lilyco-42/ysm-web.git",
    [string]$RepoDir   = "$HOME\.local\src\lilyco-relay",
    [string]$InstallDir = "$HOME\.local\share\lilyco-relay",
    [string]$BinDir    = "$HOME\.local\bin",
    [ValidateSet("public", "private")][string]$Mode = "public",
    [int]$Port = 8091,
    [string]$HubUrl = "",
    [string]$HubKey = "",
    [string]$HubKeyEnv = "LILYCO_HUB_KEY",
    [string]$ApiKey = "",
    [string]$ModelId = "free:a7a-chat",
    [string]$UpstreamModel = "workbuddy-cn/hy4flash-free",
    [int]$ModelSyncLimit = 1000,
    [switch]$SkipWeb,
    [switch]$RegisterTask,   # 注册为登录时自启动的计划任务
    [switch]$WhatIf
)

$ErrorActionPreference = "Stop"
function Log  { param($m) Write-Host "[lilyco-relay] $m" -ForegroundColor Green }
function Warn { param($m) Write-Host "[lilyco-relay] $m" -ForegroundColor Yellow }
function Die  { param($m) Write-Error "[lilyco-relay] $m"; exit 1 }

function Assert-Cmd([string]$name) {
    if (-not (Get-Command $name -ErrorAction SilentlyContinue)) { Die "缺少命令: $name" }
}

Log "模式=$Mode 端口=$Port 源码=$RepoDir"
Assert-Cmd git
Assert-Cmd curl

# ---------- 1. 源码 ----------
Log "[1/5] 准备源码..."
if (-not (Test-Path "$RepoDir\.git")) {
    New-Item -ItemType Directory -Force -Path (Split-Path $RepoDir) | Out-Null
    git clone --depth 1 $RepoUrl $RepoDir
} else {
    Log "源码已存在，拉取更新..."
    Push-Location $RepoDir; git pull --ff-only; Pop-Location
}
$YsmDir = Join-Path (Split-Path $RepoDir) "ysm-web"
if (-not (Test-Path "$YsmDir\.git")) {
    Log "克隆编译依赖 ysm-web -> $YsmDir"
    git clone --depth 1 $YsmUrl $YsmDir
}

# ---------- 2. 构建 ----------
Log "[2/5] 构建 relay-proxy（可能需要几分钟）..."
Push-Location $RepoDir
try {
    if ($WhatIf) { Log "[WHATIF] cargo build --locked --release -p relay-proxy" }
    else { cargo build --locked --release -p relay-proxy }
} finally { Pop-Location }
$binSrc = Join-Path $RepoDir "target\release\relay-proxy.exe"
if (-not (Test-Path $binSrc)) { Die "构建失败，找不到二进制: $binSrc" }
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
Copy-Item -Force $binSrc (Join-Path $BinDir "relay-proxy.exe")
Log "二进制已安装: $BinDir\relay-proxy.exe"

# ---------- 3. 前端 ----------
if (-not $SkipWeb) {
    Log "[3/5] 构建同源前端..."
    Push-Location (Join-Path $RepoDir "web")
    try {
        if (Get-Command pnpm -ErrorAction SilentlyContinue) {
            pnpm install --frozen-lockfile
            $env:VITE_RELAY_API = ""
            pnpm exec vite build --base=/
        } elseif (Get-Command npm -ErrorAction SilentlyContinue) {
            npm install
            $env:VITE_RELAY_API = ""
            npx vite build --base=/
        } else { Die "需要 pnpm 或 npm（或用 -SkipWeb 跳过）" }
    } finally { Pop-Location }
    $webDir = Join-Path $InstallDir "web_dist"
    New-Item -ItemType Directory -Force -Path $webDir | Out-Null
    Copy-Item -Force -Recurse (Join-Path $RepoDir "web\dist\*") $webDir
    Log "前端已安装: $webDir"
} else { Log "[3/5] 跳过前端" }

# ---------- 4. 配置 ----------
Log "[4/5] 生成配置..."
$instanceDir = Join-Path $InstallDir "instance"
New-Item -ItemType Directory -Force -Path $instanceDir | Out-Null
Copy-Item -Force -Recurse (Join-Path $RepoDir "config\i18n") (Join-Path $instanceDir "i18n")

$gateway = @"
[server]
bind = "0.0.0.0:$Port"
public_url = "http://127.0.0.1:$Port"
portal_verify_url = "http://127.0.0.1:1/disabled"
admin_key_env = "LILYCO_RELAY_UNUSED_ADMIN"

[storage]
db_path = "$($instanceDir -replace '\\','/' )/personal.db"
i18n_dir = "$($instanceDir -replace '\\','/' )/i18n"
models_file = "$($instanceDir -replace '\\','/' )/models.toml"
default_lang = "zh"

[risk]
max_rpm_per_ip = 600
max_auth_fail_per_ip = 10
lockout_secs = 900
max_credits_per_req = 500

[security]
trusted_proxies = []
blocked_ips = []
require_paid_wallet = true
affiliate_rate_bps = 0
"@
Set-Content -Path (Join-Path $instanceDir "gateway.toml") -Value $gateway -Encoding UTF8

$hubBase = if ($HubUrl) { $HubUrl } else { "http://127.0.0.1:57900/v1" }
$models = @"
[[channels]]
id = "upstream-hub"
provider = "openai_compat"
base_url = "$hubBase"
api_key_env = "$HubKeyEnv"
weight = 100
enabled = true

[[models]]
id = "$ModelId"
channel_id = "upstream-hub"
upstream_model = "$UpstreamModel"
input_per_m = 0
output_per_m = 0
allow_free = true
capabilities = ["tools", "json_schema"]
"@
Set-Content -Path (Join-Path $instanceDir "models.toml") -Value $models -Encoding UTF8

# env 文件（Windows 下由脚本读取后设为进程环境）
$envLines = @()
if ($HubKey) { $envLines += "$HubKeyEnv=$HubKey" }
$envLines += "RELAY_CONFIG=$($instanceDir -replace '\\','/')/gateway.toml"
$envLines += "RELAY_PROXY_BIND=0.0.0.0:$Port"
$envLines += "RELAY_MODEL_SYNC_LIMIT=$ModelSyncLimit"
if (-not $SkipWeb) { $envLines += "RELAY_WEB_DIR=$($webDir -replace '\\','/')" }
$envFile = Join-Path $instanceDir "relay.env"
Set-Content -Path $envFile -Value $envLines -Encoding UTF8
Log "配置已生成: $instanceDir"

if ($Mode -eq "private") {
    Warn "Windows 不支持私有网关 --init-private（需 Unix 0700 目录权限）。已用 public 配置代替。"
    Warn "如需私有网关，请在 Linux/macOS/WSL2 上使用 install.sh。"
}

# ---------- 5. 自启动 / 运行 ----------
if ($RegisterTask) {
    Log "[5/5] 注册登录自启动计划任务..."
    $taskName = "lilyco-relay"
    # 生成独立 .cmd 启动器：用 for /f 读取 env（eol=# 跳过注释，delims== 保留值中的 =）
    $launcher = Join-Path $instanceDir "start-relay.cmd"
    $exeLine = Join-Path $BinDir "relay-proxy.exe"
    $cmdBody = @(
        "@echo off"
        "for /f `"usebackq eol=# tokens=1,* delims=`=`" %%A in (`"$envFile`") do set `"%%A=%%B`""
        "`"$exeLine`" --private `"$instanceDir`""
    )
    Set-Content -Path $launcher -Value $cmdBody -Encoding ASCII
    $trigger = New-ScheduledTaskTrigger -AtLogOn
    $action = New-ScheduledTaskAction -Execute "cmd.exe" -Argument "/c `"$launcher`""
    if (-not $WhatIf) {
        Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Force | Out-Null
        Log "计划任务已注册: $taskName（启动器: $launcher）"
    } else { Log "[WHATIF] 注册任务 -> $launcher" }
} else {
    Log "[5/5] 未注册自启动（默认）。手动运行："
    Log "  `$env:RELAY_CONFIG = '$($instanceDir -replace '\\','/')/gateway.toml'"
    Log "  `$env:RELAY_PROXY_BIND = '0.0.0.0:$Port'"
    if ($HubKey) { Log "  `$env:$HubKeyEnv = '...'" }
    Log "  & '$BinDir\relay-proxy.exe'"
}

# ---------- 健康检查 ----------
if (-not $WhatIf) {
    Log "启动后健康检查: http://127.0.0.1:$Port/api/v1/health"
    try {
        $r = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/v1/health" -TimeoutSec 5
        Log "健康检查通过: $($r | ConvertTo-Json -Compress)"
    } catch {
        Warn "健康检查未通过（服务可能未启动）。请手动运行上述命令。"
    }
}

Write-Host ""
Log "========== 安装完成 =========="
Write-Host "  源码:    $RepoDir"
Write-Host "  二进制:  $BinDir\relay-proxy.exe"
Write-Host "  配置:    $instanceDir"
if (-not $SkipWeb) { Write-Host "  前端:    $webDir" }
Write-Host "  页面:    http://<本机IP>:$Port/"
Write-Host "  API Base:http://<本机IP>:$Port/v1"
Write-Host "  文档:    $RepoDir\docs\GETTING_STARTED.md"
