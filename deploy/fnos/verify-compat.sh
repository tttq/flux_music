#!/bin/bash
# 在 fnOS 上安装/升级 Flux Music，并验证飞牛音乐协议兼容层。
#
# 用法（在 NAS 上执行）：
#   bash verify-compat.sh /tmp/flux_music-1.0.5-fnos-x86.fpk [本地端口]
#
# 端口默认 3080（FPK 的 service_port）。脚本做三件事：
#   1. 用 appcenter-cli 安装 FPK；
#   2. 等待服务就绪并打印 /api/health；
#   3. 打兼容层接口：/api/v1/sys/config（公开）与 /api/v1/track/list（应 401）。

set -uo pipefail

FPK="${1:-}"
PORT="${2:-3080}"
BASE="http://127.0.0.1:${PORT}"

if [ -z "$FPK" ]; then
  echo "用法：bash verify-compat.sh <xxx.fpk> [端口]" >&2
  exit 1
fi

echo "==> 安装 $FPK"
if command -v appcenter-cli >/dev/null 2>&1; then
  appcenter-cli install-fpk "$FPK" || echo "（appcenter-cli 返回非 0，继续检查服务状态）"
else
  echo "未找到 appcenter-cli，请改用飞牛应用中心「手动安装」" >&2
  exit 1
fi

echo "==> 等待服务就绪"
for _ in $(seq 1 40); do
  if curl -fsS "${BASE}/api/health" >/dev/null 2>&1; then
    break
  fi
  sleep 2
done

echo "==> /api/health"
curl -fsS "${BASE}/api/health" || echo "服务未就绪" >&2
echo

echo "==> 兼容层：GET /api/v1/sys/config（公开）"
curl -fsS "${BASE}/api/v1/sys/config" || echo "兼容层未启用或未就绪" >&2
echo

echo "==> 兼容层：GET /api/v1/track/list（未带令牌，应为 401 + 120001）"
curl -s -o /tmp/fn_compat_unauth.json -w "HTTP %{http_code}\n" "${BASE}/api/v1/track/list"
cat /tmp/fn_compat_unauth.json
echo

echo "==> 兼容层：GET /music/api/v1/sys/config（带 /music 前缀的等价入口）"
curl -fsS "${BASE}/music/api/v1/sys/config" || echo "前缀改写未生效" >&2
echo

echo "完成。手机端在「飞牛音乐」App 里填 http://<NAS_IP>:${PORT} 即可连接。"
