# 飞牛音乐协议兼容层端到端验证脚本（Windows PowerShell）
$ErrorActionPreference = 'Stop'
$base = 'http://127.0.0.1:3399'

function Sha256Hex([string]$text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($text)
    ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('x2') }) -join ''
}

function Show([string]$title, $value) {
    Write-Host ""
    Write-Host "=== $title ===" -ForegroundColor Cyan
    if ($value -is [string]) { Write-Host $value } else { Write-Host ($value | ConvertTo-Json -Depth 8 -Compress) }
}

# 1. 登录（官方客户端会先做 SHA-256）
$hash = Sha256Hex 'test-password-123'
$loginBody = @{ username = 'admin'; password = $hash; deviceId = 'e2e-device-0001' } | ConvertTo-Json -Compress
$login = Invoke-RestMethod -Uri "$base/api/v1/user/password-login" -Method Post -Body $loginBody -ContentType 'application/json' -SessionVariable sess
Show 'POST /api/v1/user/password-login' $login
$token = $login.data.userToken
if (-not $token) { throw '登录失败：没有拿到 userToken' }
$headers = @{ }  # Cookie 由 -WebSession $sess 自动携带

# 2. 系统配置
Show 'GET /api/v1/sys/config' (Invoke-RestMethod -Uri "$base/api/v1/sys/config" -Headers $headers -WebSession $sess)

# 3. 曲库
$tracks = Invoke-RestMethod -Uri "$base/api/v1/track/list?page=1&size=50&sort=title,asc" -Headers $headers -WebSession $sess
Show 'GET /api/v1/track/list' $tracks
$guid = $tracks.data.list[0].guid

# 4. /music 前缀改写
$rewritten = Invoke-RestMethod -Uri "$base/music/api/v1/track/list?page=1&size=50" -Headers $headers -WebSession $sess
Show 'GET /music/api/v1/track/list（内部改写）' @{ code = $rewritten.code; total = $rewritten.data.total; first = $rewritten.data.list[0].title }

# 5. 专辑 / 艺术家 / 搜索
Show 'GET /api/v1/album/list' (Invoke-RestMethod -Uri "$base/api/v1/album/list" -Headers $headers -WebSession $sess)
Show 'GET /api/v1/artist/list' (Invoke-RestMethod -Uri "$base/api/v1/artist/list" -Headers $headers -WebSession $sess)
Show 'GET /api/v1/search/suggest?q=晴' (Invoke-RestMethod -Uri "$base/api/v1/search/suggest?q=%E6%99%B4" -Headers $headers -WebSession $sess)

# 6. 歌单增删查
$created = Invoke-RestMethod -Uri "$base/api/v1/playlist/create" -Method Post -Headers $headers -WebSession $sess -ContentType 'application/json' -Body (@{ name = 'E2E 测试歌单' } | ConvertTo-Json -Compress)
Show 'POST /api/v1/playlist/create' $created
$playlistGuid = $created.data.guid
$added = Invoke-RestMethod -Uri "$base/api/v1/playlist/add-track" -Method Post -Headers $headers -WebSession $sess -ContentType 'application/json' -Body (@{ guid = $playlistGuid; trackGUIDs = @($guid) } | ConvertTo-Json -Compress)
Show 'POST /api/v1/playlist/add-track' $added
Show 'GET /api/v1/playlist/detail' (Invoke-RestMethod -Uri "$base/api/v1/playlist/detail?guid=$playlistGuid" -Headers $headers -WebSession $sess)
Show 'GET /api/v1/track/playlist-detail/list' (Invoke-RestMethod -Uri "$base/api/v1/track/playlist-detail/list?playlistGUID=$playlistGuid" -Headers $headers -WebSession $sess)

# 7. 收藏
Invoke-RestMethod -Uri "$base/api/v1/favorite-track/create" -Method Post -Headers $headers -WebSession $sess -ContentType 'application/json' -Body (@{ trackGUID = $guid } | ConvertTo-Json -Compress) | Out-Null
Show 'GET /api/v1/favorite-track/list' (Invoke-RestMethod -Uri "$base/api/v1/favorite-track/list" -Headers $headers -WebSession $sess)

# 8. 音频流（Range）
$stream = Invoke-WebRequest -Uri "$base/api/v1/track/stream?guid=$guid" -Headers ($headers + @{ Range = 'bytes=0-99' }) -UseBasicParsing
Show 'GET /api/v1/track/stream（Range 0-99）' @{
    status = $stream.StatusCode
    contentType = $stream.Headers['Content-Type']
    contentRange = $stream.Headers['Content-Range']
    acceptRanges = $stream.Headers['Accept-Ranges']
    bytes = $stream.RawContentStream.Length
}
Show 'GET /api/v1/track/audio-info' (Invoke-RestMethod -Uri "$base/api/v1/track/audio-info?guid=$guid" -Headers $headers -WebSession $sess)

# 9. 播放事件与历史
Invoke-RestMethod -Uri "$base/api/v1/event/report" -Method Post -Headers $headers -WebSession $sess -ContentType 'application/json' -Body (@{ events = @(@{ eventType = 'track_play'; occurredAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); payload = @{ trackGUID = $guid } }) } | ConvertTo-Json -Depth 5 -Compress) | Out-Null
Show 'GET /api/v1/play-history/list' (Invoke-RestMethod -Uri "$base/api/v1/play-history/list" -Headers $headers -WebSession $sess)

# 10. 未登录应当 401 + 120001
try {
    Invoke-RestMethod -Uri "$base/api/v1/track/list" -Headers @{ Cookie = 'music-token=bogus' } | Out-Null
    Show '未登录访问' '没有报错（异常）'
} catch {
    $resp = $_.Exception.Response
    $reader = New-Object System.IO.StreamReader($resp.GetResponseStream())
    Show '未登录访问（期望 401 / 120001）' @{ status = [int]$resp.StatusCode; body = $reader.ReadToEnd() }
}

# 11. 登出
Show 'POST /api/v1/user/logout' (Invoke-RestMethod -Uri "$base/api/v1/user/logout" -Method Post -Headers $headers -WebSession $sess)

Write-Host ""
Write-Host '全部步骤完成' -ForegroundColor Green
