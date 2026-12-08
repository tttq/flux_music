# 兼容层端到端验证（第二部分）：Range 流、UTF-8 中文、事件上报、鉴权失败
$ErrorActionPreference = 'Stop'
$base = 'http://127.0.0.1:3399'
$out = 'D:\project\flux_music\.tmp_e2e'

function Sha256Hex([string]$text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    ($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text)) | ForEach-Object { $_.ToString('x2') }) -join ''
}

# 登录并拿到令牌
$hash = Sha256Hex 'test-password-123'
$body = [System.Text.Encoding]::UTF8.GetBytes((@{ username = 'admin'; password = $hash; deviceId = 'e2e-device-0002' } | ConvertTo-Json -Compress))
$login = Invoke-RestMethod -Uri "$base/api/v1/user/password-login" -Method Post -Body $body -ContentType 'application/json; charset=utf-8'
$token = $login.data.userToken
$auth = @{ Authorization = "Bearer $token" }
Write-Host "登录成功，userToken 长度 $($token.Length)"

# 1. 中文歌单名（UTF-8 字节发送）
$name = '飞牛音乐测试歌单'
$body = [System.Text.Encoding]::UTF8.GetBytes((@{ name = $name } | ConvertTo-Json -Compress))
$created = Invoke-RestMethod -Uri "$base/api/v1/playlist/create" -Method Post -Body $body -ContentType 'application/json; charset=utf-8' -Headers $auth
Write-Host "创建歌单：code=$($created.code) name=$($created.data.name) guid=$($created.data.guid)"
$guid = (Invoke-RestMethod -Uri "$base/api/v1/track/list" -Headers $auth).data.list[0].guid

# 2. Range 流（curl 发送 Range 头）
Write-Host ""
Write-Host "=== GET /api/v1/track/stream（Range: bytes=0-99）==="
$curl = & curl.exe -s -D - -o "$out\stream.bin" -H "Cookie: music-token=$token" -H "Range: bytes=0-99" "$base/api/v1/track/stream?guid=$guid"
($curl | Select-String -Pattern 'HTTP/|content-type|content-range|accept-ranges|content-length') -join ' | '
Write-Host "实际收到字节数：$((Get-Item "$out\stream.bin").Length)"

Write-Host ""
Write-Host "=== GET /music/api/v1/track/stream（改写前缀 + Range）==="
$curl = & curl.exe -s -D - -o "$out\stream2.bin" -H "Cookie: music-token=$token" -H "Range: bytes=0-49" "$base/music/api/v1/track/stream?guid=$guid"
($curl | Select-String -Pattern 'HTTP/|content-range') -join ' | '
Write-Host "实际收到字节数：$((Get-Item "$out\stream2.bin").Length)"

# 3. 音频信息
Write-Host ""
Write-Host "=== GET /api/v1/track/audio-info ==="
Write-Host ((Invoke-RestMethod -Uri "$base/api/v1/track/audio-info?guid=$guid" -Headers $auth | ConvertTo-Json -Compress))

# 4. 事件上报 -> 播放历史
$evt = @{ events = @(@{ eventType = 'track_play'; occurredAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); payload = @{ trackGUID = $guid } }) } | ConvertTo-Json -Depth 5 -Compress
Invoke-RestMethod -Uri "$base/api/v1/event/report" -Method Post -Body ([System.Text.Encoding]::UTF8.GetBytes($evt)) -ContentType 'application/json; charset=utf-8' -Headers $auth | Out-Null
Write-Host ""
Write-Host "=== GET /api/v1/play-history/list ==="
$history = Invoke-RestMethod -Uri "$base/api/v1/play-history/list" -Headers $auth
Write-Host "历史条数：$($history.data.total)，首条：$($history.data.list[0].title)"

# 5. Bearer 头也能识别
Write-Host ""
Write-Host "=== Authorization: Bearer 代替 Cookie ==="
$me = Invoke-RestMethod -Uri "$base/api/v1/user/me" -Headers $auth
Write-Host "user/me：code=$($me.code) name=$($me.data.name) role=$($me.data.role)"

# 6. 未登录
Write-Host ""
Write-Host "=== 无令牌访问（期望 401 / 120001）==="
& curl.exe -s -o "$out\unauth.json" -w "HTTP %{http_code}`n" "$base/api/v1/track/list"
Write-Host (Get-Content "$out\unauth.json" -Raw)

# 7. 登出
Write-Host ""
Write-Host "=== POST /api/v1/user/logout ==="
$logout = Invoke-RestMethod -Uri "$base/api/v1/user/logout" -Method Post -Headers $auth
Write-Host "code=$($logout.code)"
Write-Host ""
Write-Host "第二部分完成" -ForegroundColor Green
