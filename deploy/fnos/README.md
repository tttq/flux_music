# 飞牛 fnOS 原生 FPK

这个目录是 Flux Music 的 fnOS 原生二进制安装包，不再使用 Docker 镜像。包内包含：

- `app/flux_music`：Linux 目标架构的 release 二进制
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

python3 deploy/fnos/build.py \
  --binary target/release/flux_music \
  --platform x86 \
  --version 1.0.17 \
  --fnpack /usr/local/bin/fnpack
```

`build.py` 会检查必需文件、JSON、脚本 shebang，并把文本文件的 CRLF 归一化为 LF。输出在 `dist/fnos/`。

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
| 配置 | 默认 `TRIM_PKGETC/config.toml`，可在应用设置中改路径 |
| SQLite / 音源缓存 / 单曲下载缓存 / 日志 | `TRIM_PKGVAR`（下载缓存默认 `TRIM_PKGVAR/download-cache`） |
| 音乐库 | 默认 `shares/flux-music`（共享目录），也可填已有绝对路径 |
| 服务端口 | `3080` |

`cmd/install_init` 首次安装时生成随机 `encrypt_key` 和完整配置，并把配置路径写入 `var/config_path`。升级会保留 `config.toml`、数据库和共享音乐库；卸载也不会删除 `var/` 和 `shares/`。

## 首次安装与“应用设置”

`wizard/config` 不是空数组，安装后应用中心的“应用设置”会显示：

- **配置文件路径**：默认 `config.toml`，由安装脚本自动生成；包目录可写时，首次打开会显示实际绝对路径。
- **音乐库路径**：默认 `shares/flux-music`，可以改成已有音乐目录的绝对路径。
- **管理员账号**：留空表示保持当前账号；首次安装留空时使用配置里的 `admin`。
- **管理员密码**：至少 8 位，留空表示不修改；首次安装留空时仍需在 Web 初始化页面设置密码。

安装完成后应用**不会自动启动**。`cmd/main start` 只有读到 `var/music_path` 才会启动；这个文件只由 `config_callback` 在“应用设置”保存成功后写入。因此：

1. 安装完成后，进入应用中心 → Flux Music → 应用设置。
2. 确认配置文件路径与音乐库路径，按需填写管理员账号和新密码，点击保存。
3. `config_callback` 会更新 `download_root` 和 `[auth]`、写入 `var/config_path` 和 `var/music_path`，然后自动重启服务。
4. 服务启动后打开 Flux Music，在「系统设置」中即可编辑完整 `config.toml` 并保存；也可以直接编辑文件后重启应用。`cmd/main` 不会再用启动状态覆盖 `download_root`，因此配置里的音乐库路径在重启后生效。修改账号密码后，旧 Web 会话会失效，需要用新凭据重新登录。

如果保存前手动点“启动”，会提示“请先在飞牛应用设置中配置音乐库路径并保存”。`config_init` 会在保存前检查目录是否存在、是否可写，以及管理员密码是否达到 8 位；失败时不会写入状态，应用保持停止。

音乐库可以指向飞牛「远程挂载」中的 WebDAV、网盘或 rclone 挂载目录。下载器会先写入本机应用数据目录下的 `download-cache/<任务ID>/`，完成分片合并和标签写入后再顺序复制到音乐库；发布成功后只清理该任务的缓存目录。因此远程盘不需要支持随机 `seek`、`copy_file_range` 或跨文件系统 `rename`。代价是单曲下载期间会额外占用一份本机临时空间，多个任务之间互不影响。

相对路径规则：

- 配置文件路径：相对路径基于 `TRIM_PKGETC`，默认 `config.toml`。
- 音乐库路径：`shares/...` 基于应用根目录，`home/...` 基于 `TRIM_PKGHOME`，其他相对路径基于应用根目录。

## 飞牛音乐歌单同步

飞牛音乐不会扫描音乐库里的 `.m3u`，所以只写 `Playlists/*.m3u` 不会出现在飞牛音乐的歌单页。1.0.16 起可以在「系统设置 → 飞牛音乐歌单同步」启用 API 同步；1.0.17 起登录密码按飞牛音乐网页端算法使用 SHA256，测试、保存和同步结果会在页面右侧浮层显示：

1. 飞牛系统上可留空地址，Flux 会自动使用本机 `http://127.0.0.1:5666`；也可以手动填写 `http://192.168.1.10:5666`，可带 `/music` 或 `/music/api/v1`。
2. 填写飞牛音乐登录账号和密码，点击“测试连接”确认能读取歌单和曲目。
3. 点击“立即同步歌单”；勾选“自动同步”后按设定间隔在后台执行。

只会同步已有本地文件、且能在飞牛音乐曲库中匹配到的本地歌单。匹配先后按文件路径末三段、歌曲名+歌手；远端同名歌单会被保留，Flux 新建时使用“歌单名 · Flux Music”。映射保存在数据目录的 `fn_music_sync.json`，后续按差异增删曲目。

从旧版本升级时，`upgrade_callback` 会把已有 `download_root` 迁移成 `var/music_path`，老用户不需要重新配置；全新安装仍然必须先在应用设置里保存一次。


> 当前包按 `run-as: package` 运行，不依赖 Docker。目标机需要 fnOS 1.2.x 或更高版本；安装前请确认设备架构与 FPK 后缀匹配（x86 / ARM）。



