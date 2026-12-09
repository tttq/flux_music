# Flux Music

Flux Music 是一个用 Rust + Topcoat 构建的音乐批量下载与歌单管理系统。它支持网易云音乐、QQ 音乐官方接口，以及 LX Music 自定义音源；提供账号管理、账号歌单/分享歌单导入、Cron 定时任务和完整的下载队列。

## 功能

- **多平台下载**：网易云音乐、QQ 音乐、LX 自定义音源，统一音质分级与自动降级。
- **音源管理**：导入 LX 脚本前先校验能否初始化；支持选择 `.js` 文件后自动解析名称/版本/作者/音质并生成 ID，自动健康检查、快速/完整手动测试、版本历史、回滚、禁用与同步锁。仓库同步默认按 4 路并行下载并健康检查，可在系统设置调整 1–8 路；音源列表与一键测试统一为可用优先、按评分从高到低，未测试/不可用/已禁用音源置底。
- **首次使用指引**：首次登录后自动弹出 4 步向导，依次确认音乐库目录、并行同步音源、登录账号/导入歌单、搜索下载；关闭后仍可从侧栏“使用指引”重新打开。
- **账号管理**：支持 QQ 音乐 / 网易云扫码、微信服务端二维码扫码，也可粘贴 Cookie 后自动读取昵称、头像和会员等级；每个平台一个“当前登录账号”下拉框，不再需要优先级或手动填写会员。
- **账号歌单**：读取当前登录账号“我创建的”和“我收藏的”歌单，展示封面、作者、曲目数、收藏标记。
- **分享歌单导入**：支持网易云/QQ 音乐分享链接、`平台:ID`、纯数字 ID，一行一个；也支持网易云 CSV。
- **歌单详情与下载**：按 HollyMusic 风格展示歌单卡片和歌曲表，支持整单加入下载队列、删除本地歌单。
- **网页播放与在线试听**：歌单内逐首播放或“播放全部”，搜索结果也可直接点 ▶ 在线播放，不必先下载。播放顺序为本地已下载文件优先，其次 QQ 音乐 VIP、网易云 VIP，再尝试跨平台匿名音源，最后 LX 音源兜底；某首无法取链时会自动跳过继续下一首，不会让“播放全部”卡在第一首。服务端代理音频 Range 流，并在播放期间缓存音频，后续下载可直接复用。当前歌曲缓存完成后会自动预加载队列后面 3 首，减少下一首的等待和卡顿。底部播放器支持进度、音量、上一首/下一首和自动续播。
- **网页歌单搜索**：搜索页提供“单曲 / 歌单”切换；歌单模式按名称搜索本地歌单和 QQ 音乐 / 网易云在线歌单，在线结果可一键导入，导入后即可播放和下载。歌单搜索优先当前平台，失败时自动跨平台兜底。
- **飞牛音乐 App 在线搜索**：官方 App 的搜索词在本地音乐库没有命中时，会自动改查 QQ 音乐 / 网易云在线歌曲，不再直接显示“没有找到相关结果”。搜索联想优先返回 QQ 音乐联想接口命中的原曲，减少翻唱和 UGC 干扰；在线结果可直接在 App 内播放、拖动进度，歌词、封面和标准音质的 HLS 回落均已适配。QQ 音乐 VIP 或已下架曲目仍需在服务端登录对应会员账号后才能播放。
- **手机端适配**：390–430px 手机浏览器下，歌单卡片自动排成两列，任务/歌曲/账号等数据表改为逐行卡片，表单控件使用 16px 字号避免 iOS 聚焦缩放，并处理顶部和底部播放器的安全区。
- **下载任务管理**：支持暂停/继续/取消、失败任务一键重试、多选删除任务记录，以及「删除已完成」「删除失败」批量操作；页面提供「刷新进度」按钮，同时每 4 秒自动刷新。已完成记录只清除列表，不删除已下载音频；失败记录会连同失败信息和未完成缓存一起清除。单次下载超过 10 分钟会自动丢弃半成品、重新解析音源并换源重试，所有可用音源都失败才标记失败。单曲解析会并行探测多个 LX 音源，指定音质一旦命中就立即开始下载；修改并发任务数无需重启。
- **后台运行**：下载任务在服务端进程内执行，不依赖浏览器页面保持打开；Windows 发行包的 `start.bat` 默认用 `--background` 启动，关闭控制台或桌面窗口后仍继续下载，`stop.bat` 可停止后台进程。Linux/macOS 可用 `start-background.sh` 或 `flux_music --background`；fnOS 安装包本身已用 `setsid` 后台运行。
- **远程音乐库**：音乐库位于 WebDAV、rclone、网盘 FUSE 等远程挂载盘时，下载、分片合并和标签写入先在本机应用数据目录完成，再顺序复制到音乐库，避免远程盘不支持随机 seek 导致 `Illegal seek`。
- **同步进度**：音源仓库同步、账号歌单刷新和手动音源测试在后台运行，页面右上角实时显示百分比与阶段，完成后自动刷新；音源同步会并行执行并显示已完成数量。
- **定时任务**：每日推荐、官方榜单、歌单同步、音源更新；每日推荐可按平台创建多条，互不覆盖。
- **音乐库**：默认按 `艺术家/专辑` 落盘，文件默认直接以歌名命名；同一首歌跨平台、跨榜单只保留一份。下载前按“歌曲 + 音质”查询持久化音乐索引，命中即完成任务；每个任务使用本机独立缓存，发布到远程音乐库后只清理自己的缓存。歌单详情显示“本地”标记，并自动生成/刷新 `Playlists/<歌单名>.m3u` 给 Navidrome、Jellyfin；飞牛音乐不扫描 M3U，可在系统设置启用飞牛音乐 API 同步，自动创建并更新飞牛原生歌单；运行在飞牛系统时地址留空会自动使用本机 127.0.0.1:5666。
- **音乐索引维护**：系统设置支持「清除音乐索引」「扫描并重构音乐索引」「立即同步歌单文件」。清除不删除音频、歌单或任务；重构会递归扫描下载根目录并按标签重建索引。
- **分片下载**：服务器支持 HTTP Range 时，新下载会拆成最多 4 片并行获取，完成后按顺序合并；服务器忽略 Range 时自动回退单流，旧 `.part` 文件仍可断点续传。
- **fnOS 首次启动引导**：新安装的飞牛 FPK 不再要求先去「应用设置」保存。直接打开 Web 即进入 `/setup` 引导页，填写音乐库存储路径与管理员账号密码，保存后写入应用实际加载的 `config.toml`；该文件已有存储路径和账号密码时跳过引导。飞牛「应用设置」只保留配置文件路径，存储路径与账号密码在 Web 启动引导或登录后的「系统设置」中修改。
- **飞牛音乐协议兼容层（服务端）**：内置官方「飞牛音乐」(`/api/v1/**`) 协议，可用官方手机 App / 桌面客户端直连本服务——在客户端里填 `http://<本机地址>:3080`（或 `http://<本机地址>:3080/music`），账号密码用本应用 `[auth]` 里的账号密码。支持曲库/专辑/艺术家浏览、搜索、歌单增删改、收藏、播放历史、音频流（支持 Range）与临时令牌；飞牛系统上还可开启「飞牛账号一键登录」。详见 [飞牛音乐协议兼容层](#飞牛音乐协议兼容层)。
- **本地优先**：SQLite 存储，路径、数据库、缓存、日志全部可配置。

下载完成后只写入音乐库或缓存，不再调用外部媒体库或通知服务；媒体库兼容通过标准目录、标签和 M3U 完成。

## 快速开始

要求 Rust 1.87+。

```bash
cp config.example.toml config.toml
# 修改 encrypt_key、下载目录和数据库路径
cargo run --release -- --config config.toml
```

打开 <http://127.0.0.1:3080>。首次启动会自动建库、导入内置音源仓库配置，并进入登录初始化页面。

关闭浏览器页面不会停止下载：任务由服务端 Tokio 进程执行，重新打开页面会从数据库恢复任务状态。若希望关闭启动窗口后仍继续运行，使用后台模式：

```bash
# Windows：双击 start.bat，或手动执行
flux_music.exe --config config.toml --background
# 停止后台进程
flux_music.exe --config config.toml --stop

# Linux/macOS
./flux_music --config config.toml --background
```

后台模式会脱离当前终端/控制台，并把启动阶段的标准错误写入数据目录的 `logs/background-start.log`；运行日志仍写入 `logs/flux_music.log.*`。`--stop` 通过数据目录下的 `flux_music.pid` 停止对应进程。

也可以直接用环境变量覆盖：

```bash
MUSIC_DL_BIND_ADDRESS=0.0.0.0:3080 \
MUSIC_DL_DOWNLOAD_ROOT=/music \
MUSIC_DL_DATA_DIR=/data \
cargo run --release
```

配置优先级：命令行 > `MUSIC_DL_*` 环境变量 > TOML > 内置默认值。

## 账号

账号页提供三种登录方式：

1. **QQ 音乐扫码**：用 QQ 手机版扫描页面二维码，确认后自动完成 QQ Connect 授权并保存 `uin` + `qm_keyst`。
2. **网易云扫码**：用网易云音乐 App 扫描页面二维码，确认后自动保存 Cookie。
3. **微信扫码**：账号页内直接显示微信官方二维码，服务端直连 `open.weixin.qq.com` 完成 `qrconnect`，扫码确认后自动读取 QQ 音乐 Cookie。

微信扫码不再依赖本机 Edge/Chrome，也不要求运行环境有图形桌面，部署在 NAS 等无桌面服务器时同样可用。二维码过期后点“重新生成”即可，不需要返回账号页。

QQ 音乐网页端目前只提供 QQ / 微信登录，没有公开的手机号短信登录接口；手机号登录需要 QQ 音乐开放平台 SDK 资质，当前版本不提供。

也可以从浏览器开发者工具复制对应站点的完整 `Cookie` 请求头，在“账号管理”选择平台、填写可选备注后保存。保存时服务端读取平台资料，自动写入昵称、头像、会员等级和会员标签。同一平台有多个账号时，用“当前登录账号”下拉框切换；下载、账号歌单刷新都使用当前账号。

Cookie 使用 AES-GCM 加密后存入 SQLite。修改 `encrypt_key` 会导致已保存 Cookie 无法解密，需要重新录入。

## 歌单

### 账号歌单

“歌单管理 → 账号歌单”按平台展示当前账号，点击“刷新该平台”读取：

- 网易云：`/api/user/playlist`，包含创建和收藏的歌单。
- QQ 音乐：`fcg_user_created_diss`（创建）+ `fcg_get_profile_order_asset`（收藏）。

歌单列表只保存摘要；点进详情时才拉取完整歌曲并回写快照。

### 分享歌单

“歌单管理 → 本地歌单”支持：

- 粘贴分享链接、`netease:ID`、`qqmusic:ID` 或纯数字 ID，一行一个。
- 选择网易云 CSV 文件，或直接粘贴 CSV 内容。

CSV 至少需要歌名、歌手列；`歌曲ID` 可选，但没有 ID 或无法匹配的行会跳过。单文件限制 2 MB / 5000 行。

### 播放与同步进度

打开已保存或导入歌单的详情页，点每首歌前的 `▶` 或顶部“播放全部”。浏览器请求本站 `/api/playback/stream/{session}`，由服务端带上游请求头并转发 Range 流，避免防盗链和混合内容；播放会话默认 30 分钟过期。播放开始后会请求 `/api/playback/prefetch`，在当前歌曲缓存完成后依次解析并预加载后面 3 首，滚动窗口随播放位置前移。

音源仓库同步、账号歌单刷新、音源手动测试都在后台执行。页面右上角显示任务标题、百分比和当前阶段；音源/歌单同步完成后会自动刷新页面，手动测试只更新报告卡片。

音源仓库同步会并行下载并健康检查多个音源，默认 4 路，可在「系统设置 → 音源仓库 → 音源并行同步数」调整为 1–8。进度会显示“已开始/已完成”数量，单个音源失败不会阻塞其他音源。

音源目录的获取顺序为：**仓库 README 的在线导入清单 → GitHub Contents API → 仓库归档 → jsDelivr 索引**。README 里已经列出每个音源的 `latest.js` 路径，因此即使 GitHub API 被限流、`codeload.github.com` 或 `data.jsdelivr.com` 被网络屏蔽也能同步。脚本本身会依次尝试 jsDelivr、`raw.githubusercontent.com` 以及 `gh-proxy.org` / `gh.llkk.cc` / `github.moeyy.xyz` / `ghproxy.net` 加速镜像。国内网络建议在「系统设置 → 音源仓库」填写一个只读 GitHub Token：匿名接口限流 60 次/小时，认证后为 5000 次/小时。

## 定时任务

支持 5 位或 6 位 Cron。每日推荐选择“两个平台各建一条”时会创建：

- `每日推荐 · 网易云音乐`
- `每日推荐 · QQ 音乐`

也可以分别创建多条单平台任务。每日推荐和榜单默认写入规范音乐库，按 `艺术家/专辑` 归档，不再为每个任务重复建平台/日期目录。

## 登录与鉴权

首次打开 Web 会进入初始化页面，设置登录账号和密码；也可以直接在 `config.toml` 的 `[auth]` 段填写：

```toml
[auth]
username = "admin"
password = "至少 8 位随机字符"
session_hours = 168
```

密码少于 8 个字符时应用会拒绝启动；留空则保持初始化页面。登录后可在「系统设置 → 登录账号」修改账号密码，修改后所有已登录设备会退出。配置文件包含明文密码，进程会尽量把文件权限收紧为仅当前用户可读写。`/api/health` 保持公开，供 fnOS 健康检查使用。

## 配置

主要配置段：

| 段 | 说明 |
| --- | --- |
| `[basic]` | 监听地址、时区、日志级别、Cookie 加密密钥 |
| `[auth]` | Web 登录账号、至少 8 位密码、会话有效期 |
| `[paths]` | 下载根目录、单曲下载缓存目录、数据目录、数据库、音源缓存、日志 |
| `[naming]` | 目录/文件名模板；文件名默认使用 `{title}`（歌名） |
| `[download]` | 并发、限速、默认音质、重试、校验、归档清理 |
| `[source_repo]` | LX 音源仓库地址、自动更新、回滚、测试阈值、并行同步数与可选 GitHub Token |
| `[fn_music]` | 飞牛音乐地址、账号、自动同步间隔与证书选项 |
| `[network]` | 代理、超时、请求间隔、User-Agent、重定向 |
| `[update]` | 版本检查开关、自动更新、检查间隔与 GitHub 仓库 |

完整示例见 `config.example.toml`。

旧配置无需手动改：缺少 `download_cache_dir` 时默认使用 `数据目录/download-cache`。升级后首次启动会从已完成任务初始化一次音乐索引；此后「清除音乐索引」会保持为空，不会在重启时自动恢复。已有音乐库可在「系统设置 → 扫描并重构音乐索引」中重新收录。

## 开发与测试

```bash
cargo fmt --all
cargo clippy --all-targets
cargo test --all-targets
```

测试覆盖仓储、账号资料解析、网易云/QQ 歌单映射、CSV 解析、音源导入校验、定时任务平台隔离和下载路径等。

## 部署

Docker：

```bash
docker compose -f deploy/docker/docker-compose.yml up -d --build
```

默认把 `./data` 挂到 `/data`、`${MUSIC_LIBRARY:-./music}` 挂到 `/music`。也可以直接运行 release 二进制，用 `--config` 指定配置。

### 多平台构建与 GitHub Release

仓库内置两条 Actions 流水线：

- `.github/workflows/ci.yml`：push / PR 时跑 `cargo fmt --check`、Clippy 和测试。
- `.github/workflows/release.yml`：推送 `v*` tag 或手动运行后，构建 Windows x86_64、Linux x86_64/ARM64、macOS x86_64/ARM64 压缩包，并额外生成 fnOS x86 / ARM 两个原生 FPK，统一上传到 GitHub Release。

```bash
git tag v1.0.1
git push origin v1.0.1
```

Release 产物包括 `flux_music-windows-x86_64.zip`、`flux_music-linux-x86_64.tar.gz`、`flux_music-linux-aarch64.tar.gz`、`flux_music-macos-x86_64.tar.gz`、`flux_music-macos-aarch64.tar.gz`，以及 `flux_music-1.0.1-fnos-x86.fpk`、`flux_music-1.0.1-fnos-arm.fpk`。同时每个平台会额外上传一个裸二进制（如 `flux_music-linux-x86_64`、`flux_music-windows-x86_64.exe`）与 `SHA256SUMS`，供应用内自动更新直接下载替换，无需解压。Windows 包内 `start.bat` 后台启动并打开浏览器，`start-foreground.bat` 前台查看日志，`stop.bat` 停止后台；Unix 包内 `start-background.sh` 后台启动。macOS 二进制未签名，首次运行可能需要执行 `xattr -dr com.apple.quarantine ./flux_music`。

### 版本检查与自动更新

版本号以 GitHub Release 的 tag 为准（`Cargo.toml` 的 `version` 必须与 tag 一致，流水线会校验）。运行中的实例会周期性请求 `releases/latest`，与本进程的编译版本比较：

- 发现更高版本时，所有页面顶部会出现「发现新版本」提示，可直接下载安装。
- 「系统设置 → 版本与更新」可以手动检查、立即更新，并配置自动检查与自动更新。
- 开启 `[update] auto_update` 后，后台检查到新版本会直接下载裸二进制、与发布清单中的 `SHA256SUMS` 校验，替换当前可执行文件后自动重启，全程无需人工介入。
- 飞牛 fnOS（FPK）、Docker 等由平台托管二进制的部署不会自更新，界面会提示下载新安装包或拉取新镜像。

### 飞牛 fnOS

`deploy/fnos/` 提供 fnpack 1.2.3 规范的原生 FPK，不再依赖 Docker。安装包分 x86 与 ARM 两个架构，安装后从飞牛桌面图标打开，端口 `3080`。新安装的 `config.toml` 中存储路径留空，首次打开 Web 会进入启动引导页填写音乐库路径与管理员账号密码，保存后写入同一份 `config.toml`；已有配置则直接使用、不再引导。配置、数据库和日志保存在应用私有目录。之后可在 Web「系统设置」中编辑完整配置并保存，也可以直接编辑文件后重启。详细构建和目录说明见 [`deploy/fnos/README.md`](deploy/fnos/README.md)。

旧的 `deploy/fpk/` 是 Docker 镜像壳，保留作历史参考；新部署请使用 `deploy/fnos/` 或 Docker Compose。

## 飞牛音乐协议兼容层

官方「飞牛音乐」的手机 App 与桌面客户端都是**直连 HTTP API 的原生客户端**：用户在客户端里填写服务器地址、账号和密码即可连接，并不依赖飞牛应用中心里的入口。Flux Music 内置了同一套协议，因此可以**把官方客户端指向 Flux Music**，用本应用的曲库、歌单和播放能力替代官方飞牛音乐。

### 怎么连

1. 确认配置里开启了兼容层（默认开启）：

```toml
[fn_music_server]
enabled = true
```

2. 记下 Flux Music 的监听地址。FPK 安装时是 `service_port = 3080`，也就是 `http://<NAS_IP>:3080`；Docker 或本地运行时看 `[basic] bind_address`。

3. 在官方「飞牛音乐」App 的登录页填写：

| 字段 | 填什么 |
| --- | --- |
| 服务器地址 | `http://<NAS_IP>:3080`（填 `http://<NAS_IP>:3080/music` 也可以，两个前缀都支持） |
| 账号 / 密码 | 与 Flux Music `[auth]` 里的 `username` / `password` 相同（客户端会先做一次 SHA-256，服务端两种都接受） |

4. 登录后即可浏览曲库、播放、建歌单。手机端如果提示连不上，先确认地址里带上了 `http://` 前缀和端口。

### 实现了哪些接口

协议细节与官方一致：

- **包络**：所有 JSON 接口返回 `{code, msg, data}`，`code = 0` 表示成功；未登录返回 HTTP 401 + `code = 120001`。
- **鉴权**：登录返回 `userToken`，客户端放在 `music-token` Cookie 里（也接受 `Authorization: Bearer <token>`）。会话存库，重启后手机端无需重新登录。
- **路径前缀**：`/api/v1/**` 与 `/music/api/v1/**` 等价，后者内部改写到前者。
- **端点**：`/sys/config`、`/sys/info`、`/user/{password-login,auth-login,logout,me,list,temp-token,passwd-change}`、`/track/{list,stream,audio-info,metadata,hls/:guid/:filename,transcode,roam-*}`、`/album/*`、`/artist/*`、`/genre/list`、`/search/{track,album,artist,playlist,suggest}`、`/playlist/*`、`/favorite-track/*`、`/play-history/*`、`/static/cover`、`/shared-library/list`、`/task/*`、`/settings/{server,user}`、`/event/report`。
- **数据映射**：Flux Music 音乐索引里的每个文件对应一个飞牛音乐「曲目」，GUID 由文件路径派生（稳定、不可遍历）；专辑/艺术家按标签分组；歌单对应本地歌单，歌单增删改会同步重新生成 `.m3u`。
- **音频流**：`/api/v1/track/stream?guid=...` 支持 `Range`，返回 206 与 `Content-Range`，可拖动进度条。

### 飞牛账号一键登录（可选）

在飞牛系统上，兼容层可以复用飞牛账号服务（`/var/run/trim.accountsrv.sock`）完成 OAuth 授权码换用户信息，从而支持官方 App 的「NAS 账号一键登录」：

```toml
[fn_music_server]
nas_oauth = true
nas_oauth_client_id = "EDDLUH2WLY"     # 官方飞牛音乐使用的 client id
nas_accountsrv_socket = "/var/run/trim.accountsrv.sock"
nas_base_url = "http://192.168.1.10:5666"  # 跳转到飞牛登录页用的地址
```

非飞牛系统上该功能自动关闭，只保留账号密码登录。

### 已知边界

- 服务端转码默认 320k AAC/fMP4 HLS，只处理 FLAC/APE/WAV/高码率 ALAC 等大体积无损文件；MP3/AAC/OGG 这类低码率有损源直接播放原文件，避免二次损失；官方 App 选“原始/无损”时直接播放源文件。
- 封面优先读同目录 `cover.jpg` / `folder.jpg` / 音频内嵌图；本地没有时按歌名+歌手从 QQ 音乐公开接口补图，缓存到 `data/cover-cache`，匹配不到才返回占位图。没有歌词库与风格标签，`/lyric/list`、`/genre/list` 返回空列表。
- 只保留一个管理员账号，`/user/create|edit|delete` 会返回明确的错误提示。

## 许可证

本项目采用 MIT License，详见 [LICENSE](LICENSE)。

Copyright (c) 2026 Flux Music contributors

## 目录

```
src/
├── accounts/       账号服务与 Cookie 加密
├── config/         配置加载与路径解析
├── core/           领域模型、歌单、音源、任务
├── download_engine/下载调度、命名、标签、校验
├── fn_music_api/   飞牛音乐协议兼容层（服务端，官方 App 可直连）
├── lx_runtime/     LX 脚本沙箱
├── playback/       播放会话与流代理
├── playlists/      账号歌单、分享歌单、CSV 导入
├── providers/      网易云、QQ 音乐、LX 适配
├── progress.rs     后台任务进度中心
├── scheduler/      Cron、执行器、音源服务
├── storage/        SQLite 仓储
├── update/         GitHub Release 版本检查与自更新
└── ui/             Topcoat SSR 页面与 API
```
