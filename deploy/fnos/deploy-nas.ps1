# 飞牛 NAS 部署脚本：把 FPK 传到 NAS 并安装，然后验证飞牛音乐协议兼容层。
#
# 用法（Windows PowerShell，需要 SSH 免密可用）：
#   .\deploy-nas.ps1 -NasHost 192.168.1.3 -Fpk ..\..\dist\fnos\flux_music-1.0.5-fnos-x86.fpk
#
# 免密前置：在 NAS 上执行一次
#   mkdir -p ~/.ssh && echo 'ssh-ed25519 AAAA... flux-music-deploy' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys

param(
    [string]$NasHost = '192.168.1.3',
    [int]$SshPort = 2221,
    [string]$User = 'root',
    [string]$KeyFile = "$env:USERPROFILE\.ssh\id_ed25519_fnos",
    [Parameter(Mandatory = $true)][string]$Fpk,
    [string]$RemoteDir = '/tmp',
    [string]$ServicePort = '3080'
)

$ErrorActionPreference = 'Stop'
$ssh = "ssh -i `"$KeyFile`" -p $SshPort -o StrictHostKeyChecking=accept-new -o BatchMode=yes $User@$NasHost"
$scp = "scp -i `"$KeyFile`" -P $SshPort -o StrictHostKeyChecking=accept-new -o BatchMode=yes"

if (-not (Test-Path $Fpk)) { throw "找不到 FPK：$Fpk" }

Write-Host "==> NAS 架构与系统信息" -ForegroundColor Cyan
& Invoke-Expression "$ssh 'uname -m; cat /etc/fnos-release 2>/dev/null | head -3; ls /vol*/@appcenter 2>/dev/null | head'"

$name = Split-Path $Fpk -Leaf
Write-Host "==> 上传 $name" -ForegroundColor Cyan
& Invoke-Expression "$scp `"$Fpk`" ${User}@${NasHost}:${RemoteDir}/"
& Invoke-Expression "$scp `"$PSScriptRoot\verify-compat.sh`" ${User}@${NasHost}:${RemoteDir}/"

Write-Host "==> 安装并验证" -ForegroundColor Cyan
& Invoke-Expression "$ssh 'bash ${RemoteDir}/verify-compat.sh ${RemoteDir}/$name $ServicePort'"
