# 飞牛 fnOS 原生 FPK

这个目录是 Flux Music 的 fnOS 原生二进制安装包，不再使用 Docker 镜像。包内包含：

- `app/flux_music`：Linux 目标架构的 release 二进制
- `app/ffmpeg`：1.0.30 起内置的裁剪版静态 ffmpeg，用于官方 App 服务端转码
- `app/ffmpeg-LICENSE.txt`：内置 FFmpeg 的 LGPL 许可证
- `app/ui/`：桌面图标和入口配置
- `cmd/`：fnOS 生命周期脚本
- `config/`：权限与共享目录声明
- `manifest`：由 `manifest.in` 在构建时注入版本和架构

## 产物

| 平台 | 文件 |
| --- | --- |
| fnOS x86_64 | `flux_music-<version>-fnos-x86.fpk` |
| fnOS ARM64 | `flux_music-<version>-fnos-arm.fpk` |

fnOS 的 `manifest.platform` 使用 `x86` / `arm`，不是 Docker 的 `amd64` / `arm64`。两个包分别构建，避免 `platform=all` 在不同 fnOS 版本上的兼容性差异。

## 本地构建

需要 Linux 二进制、Python 3 和 fnpack 1.2.3。fnpack 必须在 Linux 上打包，否则 `cmd/*` 的可执行位会丢失，安装时报 `appcenter 10111`。官方下载地址：`https://static2.fnnas.com/fnpack/fnpack-1.2.3-linux-amd64`。

```bash
# 以 x86_64 为例；ARM64 用 aarch64-unknown-linux-gnu 的 release 二进制
cargo build --release --locked

# 内置 ffmpeg 需要与目标架构一致；x86 包使用 deploy/fnos/build_ffmpeg.sh 的产物
python3 deploy/fnos/build.py \
  --binary target/release/flux_music \
  --platform x86 \
  --version 1.0.32 \
  --ffmpeg dist/fnos/ffmpeg-static-x86 \
  --fnpack /usr/local/bin/fnpack
```

`build.py` 会检查必需文件、JSON、脚本 shebang，并把文本文件的 CRLF 归一化为 LF。输出在 `dist/fnos/`。不传 `--ffmpeg` 时默认查找 `dist/fnos/ffmpeg-static-<platform>`；找不到会打印警告，该包的服务端转码将回落到 NAS 系统 ffmpeg 或直出播放。

1.0.32 起服务端转码默认 320k AAC；MP3/AAC/OGG 这类 128–320k 有损源直接播放原文件，不再二次转码。官方 App 请求“原始/无损”档位时直接返回源文件流，不再压成 AAC。曲目 `audioSpec.bitrate` 会按文件大小和时长回填真实平均码率，客户端不再退回默认 192k 显示。官方 App 的封面在本地没有 `cover.jpg` / 内嵌图时，会按歌名+歌手到 QQ 音乐公开接口补图，缓存到 `TRIM_PKGVAR/cover-cache`；首次加载需要 NAS 能访问 `c.y.qq.com` 和 `y.gtimg.cn`。

## GitHub Actions

推送 `v*` tag 会触发 `.github/workflows/release.yml`：

```bash
git tag v1.0.17
git push origin v1.0.17
```

流水线先跑格式、Clippy 和测试，然后构建 Windows / Linux / macOS 原生包，并在 Linux 上用 fnpack 1.2.3 打出 x86 与 ARM 两个 FPK，最后上传到 GitHub Release。也可以在 Actions 页面手动运行 `Build and release`，填写不带 `v` 的版本号；版本号必须与 `Cargo.toml` 的 `[package].version` 一致。

## 桌面入口方式

`app/ui/config` 的 `type` 决定点击桌面图标后的打开方式：`url` 会新开浏览器标签页，`iframe` 会在飞牛桌面内打开小窗口。本包固定使用：

```json
"type": "iframe",
"protocol": "http",
"port": "3080",
"url": "/"
```

如果覆盖安装后桌面入口仍沿用旧方式，需要在飞牛上重新安装该应用，或重启 `trim_app_center` 让应用中心重新读取入口配置。

内嵌页面会检测自己是否运行在 iframe 中：窗口较窄时自动收起侧栏，窗口较矮时压缩顶部栏和卡片间距，内容区域自行滚动，不再依赖固定的桌面窗口尺寸。

## fnOS 安装后的目录

| 内容 | 路径 |
| --- | --- |
| 程序 | `TRIM_APPDEST`（`/var/apps/flux-music/target`） |
| 配置 | 默认 `TRIM_PKGETC/config.toml`，可在应用设置中改路径；Web 启动引导写入的就是这个文件 |
| SQLite / 音源缓存 / 单曲下载缓存 / 日志 | `TRIM_PKGVAR`（下载缓存默认 `TRIM_PKGVAR/download-cache`） |
| 音乐库 | 首次启动时在 Web 引导页填写，可指向共享目录或已有绝对路径 |
| 服务端口 | `3080` |

`cmd/install_init` 首次安装时生成随机 `encrypt_key` 和完整配置（其中 `download_root` 留空），并把配置路径写入 `var/config_path`。升级会保留 `config.toml`、数据库和共享音乐库；卸载也不会删除 `var/` 和 `shares/`。

## 首次启动引导

安装完成后不需要先去“应用设置”保存。直接打开 Flux Music 时：

1. `cmd/main start` 只要配置文件存在就启动服务；`download_root` 为空时，先临时使用数据目录下的 `downloads`，让 Web 能打开。
2. 首次访问 Web 会跳转到 `/setup` 启动引导页，填写**音乐库存储路径**与**管理员账号密码**。
3. 保存后写入应用实际加载的 `config.toml`（默认 `TRIM_PKGETC/config.toml`），同时同步 `var/music_path`、`var/config_path` 状态文件，然后进入首页。
4. 之后每次启动都会读取该文件；只要 `download_root` 非空且 `[auth]` 已配置，就直接进入登录页，不再显示引导。

“应用设置”页仍然保留，但只用于调整配置文件位置；音乐库路径与管理员账号密码统一在 Web 启动引导里设置，登录后也可以在「系统设置」中修改。安装后直接打开应用（或在此页保存一次）即会启动服务，首次访问由 Web 引导完成初始化。`config_init` 会校验配置文件目录是否存在、是否可写；如果调用方额外提供了音乐库路径，也会一并校验。

`config.toml` 已包含这些配置的旧安装（包括从旧版本升级）不会触发引导，行为与之前一致。

### 启动页一直显示 503

503 不是服务损坏，而是进程已经监听 3080、但后台初始化还没完成，启动页在自动刷新。1.0.21 起，页面会显示“当前阶段”，例如“读取音乐索引 / 构建音源与下载引擎 / 启动 Web 服务”；音源脚本、默认榜单、历史任务索引和后台任务恢复都移到了后台，不再阻塞 Web 首屏。如果仍然长时间停在某一阶段，可把该阶段文字和 `TRIM_PKGVAR/logs/` 下的日志一起反馈。

如果页面变成“拒绝连接”，说明进程已经退出或被杀，通常是应用被停止、崩溃或端口被占用；在飞牛应用中心重新启动，仍失败则查看日志。

音乐库可以指向飞牛「远程挂载」中的 WebDAV、网盘或 rclone 挂载目录。下载器会先写入本机应用数据目录下的 `download-cache/<任务ID>/`，完成分片合并和标签写入后再顺序复制到音乐库；发布成功后只清理该任务的缓存目录。因此远程盘不需要支持随机 `seek`、`copy_file_range` 或跨文件系统 `rename`。代价是单曲下载期间会额外占用一份本机临时空间，多个任务之间互不影响。

### 远程挂载音乐播放缓存（1.0.20+）

远程挂载网盘的随机读延迟通常比 NAS 本地盘高很多，直接按 Range 出流会让首播和拖动进度条卡顿。1.0.20 新增 `[playback_cache]`：播放时按固定分块（默认 1 MB）读取源文件，读过的块写入 NAS 本地 `library-cache/<key>/data.bin`，同时后台预读后续 4 块；再次播放或回拖时直接命中本地分块。歌单和曲库索引仍保存原始路径，缓存对播放器透明，缓存被淘汰后也能回源，不会出现“歌单指向已删除缓存”的问题。

```toml
[playback_cache]
enabled = true
dir = ""                 # 留空：数据目录/library-cache
max_size_mb = 2048       # 0 = 不限制；超过后按最久未使用淘汰
chunk_size_kb = 1024
read_ahead_chunks = 4
cache_local_files = false # 只缓存与缓存目录不同设备的远程挂载
```

缓存目录应放在 NAS 本地磁盘，不要放在网盘挂载目录里；修改目录、分块大小和预读数量后需要重启服务。设置页提供开关、容量、分块、预读和“清空缓存”。第一次播放仍需从网盘读取首块，因此首播延迟取决于网盘本身；缓存命中后的二次播放和拖动会明显更快。

相对路径规则：

- 配置文件路径：相对路径基于 `TRIM_PKGETC`，默认 `config.toml`。
- 音乐库路径：`shares/...` 基于应用根目录，`home/...` 基于 `TRIM_PKGHOME`，其他相对路径基于应用根目录。

## 飞牛音乐歌单同步

飞牛音乐不会扫描音乐库里的 `.m3u`，所以只写 `Playlists/*.m3u` 不会出现在飞牛音乐的歌单页。1.0.16 起可以在「系统设置 → 飞牛音乐歌单同步」启用 API 同步；1.0.17 起登录密码按飞牛音乐网页端算法使用 SHA256，测试、保存和同步结果会在页面右侧浮层显示：

1. 飞牛系统上可留空地址，Flux 会自动使用本机 `http://127.0.0.1:5666`；也可以手动填写 `http://192.168.1.10:5666`，可带 `/music` 或 `/music/api/v1`。
2. 填写飞牛音乐登录账号和密码，点击“测试连接”确认能读取歌单和曲目。
3. 点击“立即同步歌单”；勾选“自动同步”后按设定间隔在后台执行。

只会同步已有本地文件、且能在飞牛音乐曲库中匹配到的本地歌单。匹配先后按文件路径末三段、歌曲名+歌手；远端同名歌单会被保留，Flux 新建时使用“歌单名 · Flux Music”。映射保存在数据目录的 `fn_music_sync.json`，后续按差异增删曲目。

从旧版本升级时，`upgrade_callback` 会把已有 `download_root` 迁移成 `var/music_path`，老用户不需要重新配置；全新安装则直接打开 Web，由启动引导完成存储路径与账号密码初始化。


> 当前包按 `run-as: root` 运行。这是为了接管官方飞牛音乐卸载后仍残留的 `/var/run/trim_music.socket` 反向代理；不依赖 Docker。目标机需要 fnOS 1.2.x 或更高版本；安装前请确认设备架构与 FPK 后缀匹配（x86 / ARM）。




## 用官方飞牛音乐 App 连接

本包内置了官方「飞牛音乐」的 `/music/api/v1/**` 协议，官方手机 App 与桌面客户端可以直接连本服务，不需要安装官方飞牛音乐应用。

1. 打开「系统设置 → 飞牛音乐服务」，确认开关为“开启”。1.0.19 起可直接在网页里开关，不需要改 `config.toml`；关闭后 `/api/v1/**` 会立即返回 404，手机/桌面客户端断开，Flux 本体不受影响。
2. 在官方 App 登录页填写：

| 场景 | 服务器地址 |
| --- | --- |
| 只填 FN ID（推荐，1.0.20+） | 在 App 里选「FN ID」并填 `<FN ID>`，由飞牛原生端解析到 NAS 的 `/music` 入口 |
| 局域网 | `http://<NAS_IP>:3080`（`http://<NAS_IP>:3080/music` 也可以） |
| FN Connect（路径） | `https://<FN ID>.5ddd.cn/music` |
| 账号 / 密码 | 与 `config.toml` 的 `[auth]` 一致 |

不要填写 `https://flux-music.<FN ID>.5ddd.cn` 这类子域，飞牛 FN Connect 默认只提供 `<FN ID>.5ddd.cn` 主域，Flux 不单独申请子域证书。

3. 登录后即可浏览曲库、播放、建歌单。

1.0.22 起兼容层补齐了官方 App 实际使用的 `folder-view/list`、`folder-view/playable-tracks`、`folder-view/add-to-playlist` 目录接口，并在 `sys/config` 中开启 `folderView` 和 `lyric`；曲目/专辑返回真实 `coverId`，封面接口读取下载目录的 `cover.jpg` 或音频内嵌图，歌词接口读取 `.lrc` 或内嵌歌词。歌单曲目按标题+歌手匹配本地索引，导入歌单不会再显示为空。

FN Connect 只代理飞牛 Web 入口（5666），不会直接开放 3080。官方飞牛音乐安装时会把 nginx 的 `/music` 反向代理到 `/var/run/trim_music.socket`；卸载官方应用后这条 nginx location 通常不会自动删除，`5666/music` 就会一直返回 502。1.0.23 起 Flux 以 root 运行并主动监听同一个 `/var/run/trim_music.socket`，复用这条已有 location，让官方 App 只填 FN ID 时解析到的 `/music` 直接落到 Flux，不需要额外 `/flux-music` 前缀。

升级后如果 `http://<NAS_IP>:5666/music` 仍返回 502，按顺序检查：官方「飞牛音乐」已卸载；FPK 的 `config/privilege` 是 `run-as: root`；Flux 日志里有“fnOS /music 兼容入口已监听”。然后到飞牛「远程访问」启用 FN Connect 并绑定当前设备，FN ID 才能从公网解析到这台 NAS。局域网不受 FN Connect 影响，仍可直接填 3080。

可以在「系统设置 → 飞牛音乐服务」的“手机端访问地址”里保存实际可用的地址，页面会把它显示为手机端连接地址。飞牛系统上还可以开启 `nas_oauth = true` 并填写 `nas_base_url`（外网时填 FN Connect 主域名 `https://<FN ID>.5ddd.cn`），让官方 App 的「NAS 账号一键登录」也可用。