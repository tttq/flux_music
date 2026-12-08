# 飞牛音乐协议兼容层 · 端到端验证脚本

两个 PowerShell 脚本，用来模拟官方「飞牛音乐」客户端的调用序列，验证兼容层的行为。

## 准备

1. 准备一份配置（示例）：

```toml
[basic]
bind_address = "127.0.0.1:3399"
encrypt_key = "0123456789abcdef0123456789abcdef"

[auth]
username = "admin"
password = "test-password-123"
session_hours = 24

[paths]
download_root = "D:/tmp/fn_e2e/music"
data_dir = "D:/tmp/fn_e2e/data"
database_path = "D:/tmp/fn_e2e/data/music.db"

[fn_music_server]
enabled = true
nas_oauth = false
```

2. 启动一次应用（会建库并执行迁移），然后用 `sqlite3` 往 `music_index` 塞一行，指向一个真实存在的音频文件：

```sql
INSERT OR REPLACE INTO music_index
 (song_key,quality,platform,track_id,title,artist,album,path,file_size,ext,duration_secs,source,created_at,updated_at)
VALUES ('sunnytest','lossless','local','','Sunny Day','Test Artist','Test Album',
        'D:/tmp/fn_e2e/music/Test Artist/Test Album/Sunny Day.flac',2048,'flac',269,'scan',
        datetime('now'),datetime('now'));
```

3. 重启应用，让内存索引加载这条记录。

> 注意：Windows 自带的 `sqlite3.exe` 按系统 ANSI 代码页写字符串，中文会变成非法 UTF-8，
> 导致应用启动时报 `invalid utf-8 sequence`。测试数据请用纯 ASCII。

## 运行

```powershell
# 基础流程：登录、系统配置、曲库、专辑、艺术家、歌单增删改、收藏、鉴权失败
powershell -NoProfile -ExecutionPolicy Bypass -File tests/fn_music_api/e2e_basic.ps1

# 流与鉴权：Range 流、/music 前缀改写、UTF-8 中文、事件上报、播放历史、Bearer 鉴权
powershell -NoProfile -ExecutionPolicy Bypass -File tests/fn_music_api/e2e_stream_auth.ps1
```

脚本里的地址、账号密码与 `config.toml` 对应；改端口时同步修改脚本顶部的 `$base`。

## 预期结果

- 登录返回 `{"code":0,"data":{"userToken":"…","user":{…}}}`，客户端把 `userToken` 放进 `music-token` Cookie。
- 曲库接口返回 `{code,msg,data:{list:[…],total,sort,hasMore}}`，条目含 `guid/title/album/artists/audioSpec/duration` 等官方字段。
- `/music/api/v1/**` 与 `/api/v1/**` 返回一致（内部改写）。
- 音频流对 `Range: bytes=0-99` 返回 `206` + `Content-Range: bytes 0-99/<size>`。
- 无令牌访问返回 HTTP `401` 且包络 `code = 120001`。
