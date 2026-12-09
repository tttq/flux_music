//! Global configuration model with fully customizable paths.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::quality::Quality;

/// Environment prefix used for all settings.
pub const ENV_PREFIX: &str = "MUSIC_DL_";

/// Top level application configuration.
///
/// Every field has a sensible default so a partially written `config.toml`
/// (or even an empty one) still boots. Unknown keys are ignored to keep
/// forward compatibility with newer configuration files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub basic: BasicConfig,
    pub auth: AuthConfig,
    pub paths: PathsConfig,
    pub naming: NamingConfig,
    pub download: DownloadConfig,
    pub source_repo: SourceRepoConfig,
    pub network: NetworkConfig,
    /// 音乐库文件（尤其是飞牛远程挂载的网盘）播放时的本地分块缓存。
    pub playback_cache: PlaybackCacheConfig,
    /// GitHub Release based version checks and optional self update.
    pub update: UpdateConfig,
    /// Optional integration with the fnOS Music server.  When enabled, Flux
    /// Music mirrors its local playlists through fnOS Music's own API instead
    /// of relying on the media server to scan `.m3u` files.
    pub fn_music: FnMusicConfig,
    /// Serves the fnOS Music protocol so the official mobile/desktop client
    /// can talk to Flux Music instead of the built-in fnOS Music app.
    pub fn_music_server: FnMusicServerConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let data_dir = default_data_dir();
        let download_root = data_dir.join("downloads");
        Self {
            basic: BasicConfig::default(),
            auth: AuthConfig::default(),
            paths: PathsConfig {
                download_root: path_string(&download_root),
                temp_dir: path_string(&download_root.join(".temp")),
                download_cache_dir: path_string(&data_dir.join("download-cache")),
                data_dir: path_string(&data_dir),
                database_path: path_string(&data_dir.join("music.db")),
                source_cache_dir: path_string(&data_dir.join("sources")),
                log_dir: path_string(&data_dir.join("logs")),
            },
            naming: NamingConfig::default(),
            download: DownloadConfig::default(),
            source_repo: SourceRepoConfig::default(),
            network: NetworkConfig::default(),
            playback_cache: PlaybackCacheConfig::default(),
            update: UpdateConfig::default(),
            fn_music: FnMusicConfig::default(),
            fn_music_server: FnMusicServerConfig::default(),
        }
    }
}

impl AppConfig {
    /// 是否还需要执行首次启动引导。
    ///
    /// 只有「音乐库存储路径」与「登录账号密码」都已写入配置文件时才跳过：
    /// 新安装的 fnOS 包会生成 `download_root = ""` 与空密码的模板，第一次
    /// 打开 Web 页面即进入引导；已经配置过的用户（配置文件里有这两项）直接
    /// 启动，不再打扰。
    pub fn needs_first_run_setup(&self) -> bool {
        !self.paths.download_root_configured() || !self.auth.is_configured()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BasicConfig {
    /// HTTP listen address, e.g. `0.0.0.0:3080`.
    pub bind_address: String,
    /// IANA timezone used for display. Cron jobs follow the system local time.
    pub timezone: String,
    /// Key used to encrypt account cookies at rest.
    pub encrypt_key: String,
    /// Log filter, e.g. `info`, `debug`, `music_dl=debug`.
    pub log_level: String,
}

impl Default for BasicConfig {
    fn default() -> Self {
        Self {
            bind_address: "0.0.0.0:3080".to_string(),
            timezone: "Asia/Shanghai".to_string(),
            encrypt_key: "change-me-please-use-a-long-random-key".to_string(),
            log_level: "info".to_string(),
        }
    }
}

/// Web 登录账号。密码直接保存在配置文件中，至少 8 个字符。
///
/// 首次安装时 `password` 为空，访问 Web 会进入初始化页面；设置完成后
/// 也可直接修改本段配置并重启应用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AuthConfig {
    pub username: String,
    /// 明文密码，仅保存在本机配置文件中。至少 [`MIN_PASSWORD_CHARS`] 个字符。
    pub password: String,
    /// 登录会话有效期，单位小时。
    pub session_hours: u64,
}

/// Web 登录密码的最短长度。
pub const MIN_PASSWORD_CHARS: usize = 8;

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            username: "admin".to_string(),
            password: String::new(),
            session_hours: 168,
        }
    }
}

impl AuthConfig {
    /// 是否已经完成账号初始化。密码为空或不足 8 位时进入初始化页面。
    pub fn is_configured(&self) -> bool {
        !self.username.trim().is_empty() && Self::password_problem(&self.password).is_none()
    }

    /// 返回密码不合规的原因；合规时返回 `None`。
    pub fn password_problem(password: &str) -> Option<String> {
        let length = password.chars().count();
        if length < MIN_PASSWORD_CHARS {
            return Some(format!(
                "登录密码至少需要 {MIN_PASSWORD_CHARS} 个字符（当前 {length} 个）"
            ));
        }
        if password.chars().any(char::is_control) {
            return Some("登录密码不能包含控制字符".to_string());
        }
        if password.len() > 512 {
            return Some("登录密码不能超过 512 字节".to_string());
        }
        None
    }

    /// 会话有效期，限制在 1 小时到 30 天之间。
    pub fn session_seconds(&self) -> u64 {
        self.session_hours.clamp(1, 720) * 3600
    }
}

/// All filesystem locations used by the application.
///
/// Values may contain `${ENV_VAR}` references and relative paths, which are
/// resolved against the directory that holds the configuration file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PathsConfig {
    pub download_root: String,
    /// Deprecated: kept for compatibility with old config files. New downloads
    /// use `download_cache_dir`.
    pub temp_dir: String,
    /// Local staging directory for in-flight downloads. Every task gets its own
    /// subdirectory, so a completed song can be published and cleaned without
    /// touching another task's partial file.
    pub download_cache_dir: String,
    pub data_dir: String,
    pub database_path: String,
    pub source_cache_dir: String,
    pub log_dir: String,
}

impl Default for PathsConfig {
    fn default() -> Self {
        AppConfig::default().paths
    }
}

impl PathsConfig {
    /// 音乐库存储路径是否已完成配置。
    ///
    /// 空值与未展开的安装模板占位（例如 `@DOWNLOAD_ROOT@`）都视为未配置，
    /// 由首次启动引导让用户填写真实目录。
    pub fn download_root_configured(&self) -> bool {
        let value = self.download_root.trim();
        !value.is_empty() && !(value.starts_with('@') && value.ends_with('@'))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NamingConfig {
    /// Directory template, e.g. `{artist}/{album}`. Playlists are views over
    /// the same library, not directories that own copies of files.
    pub directory_template: String,
    /// File name template. Defaults to the song title, e.g. `{title}`.
    pub filename_template: String,
    /// Strip characters that are illegal on ext4/NTFS/SMB.
    pub sanitize_filename: bool,
}

impl Default for NamingConfig {
    fn default() -> Self {
        Self {
            directory_template: "{artist}/{album}".to_string(),
            filename_template: "{title}".to_string(),
            sanitize_filename: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DownloadConfig {
    pub max_concurrent: u32,
    /// Per-task speed limit in KB/s, 0 means unlimited.
    pub max_speed_per_task: u64,
    pub default_quality: Quality,
    pub allow_downgrade: bool,
    pub skip_existing: bool,
    /// Extra attempts after the first failed attempt.
    pub max_retries: u32,
    /// Global speed limit in KB/s, 0 means unlimited.
    pub global_speed_limit: u64,
    /// Verify that downloaded files are not empty before finalizing.
    pub verify_downloads: bool,
    /// Delete the oldest files in an archive directory once it exceeds this
    /// many megabytes. 0 disables the capacity guard.
    pub archive_max_mb: u64,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            max_speed_per_task: 0,
            default_quality: Quality::Lossless,
            allow_downgrade: true,
            skip_existing: true,
            max_retries: 2,
            global_speed_limit: 0,
            verify_downloads: true,
            archive_max_mb: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SourceRepoConfig {
    pub repo_url: String,
    pub mirror_url: String,
    pub auto_update: bool,
    pub update_cron: String,
    pub auto_rollback: bool,
    pub keep_versions: u32,
    /// Git ref (branch/tag) to pull scripts from.
    pub git_ref: String,
    /// Additional GitHub acceleration mirrors, tried in order.
    pub mirrors: Vec<String>,
    /// Timeout for a single source health check.
    pub test_timeout_secs: u64,
    /// A source fails the search dimension below this many results.
    pub min_search_results: usize,
    /// Pause auto updates after this many consecutive failures.
    pub max_consecutive_failures: u32,
    /// Number of sources downloaded and health-checked in parallel.
    pub max_concurrent_syncs: usize,
    /// Optional GitHub token. Authenticated requests raise the anonymous
    /// 60/hour rate limit to 5000/hour, which keeps repository sync usable on
    /// shared networks. Only stored in the local `config.toml`.
    pub github_token: String,
}

impl Default for SourceRepoConfig {
    fn default() -> Self {
        Self {
            repo_url: "https://github.com/pdone/lx-music-source".to_string(),
            mirror_url: "https://gh.llkk.cc/https://github.com/pdone/lx-music-source".to_string(),
            auto_update: true,
            update_cron: "30 1 * * *".to_string(),
            auto_rollback: true,
            keep_versions: 5,
            git_ref: "main".to_string(),
            mirrors: vec![
                "https://github.com/pdone/lx-music-source".to_string(),
                "https://gh.llkk.cc/https://github.com/pdone/lx-music-source".to_string(),
                "https://github.moeyy.xyz/https://github.com/pdone/lx-music-source".to_string(),
            ],
            test_timeout_secs: 15,
            min_search_results: 5,
            max_consecutive_failures: 3,
            max_concurrent_syncs: 4,
            github_token: String::new(),
        }
    }
}

/// GitHub Release based version checking and optional self update.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UpdateConfig {
    /// Poll the newest GitHub release in the background.
    pub auto_check: bool,
    /// Download, install and restart automatically once a newer release is
    /// detected.  Only the `auto_check` poller acts on this flag.
    pub auto_update: bool,
    /// Hours between background checks, clamped to 1-168.
    pub check_interval_hours: u64,
    /// Repository publishing the installers, `owner/name`.
    pub github_repo: String,
    /// Optional GitHub accelerator prefix, for example
    /// `https://gh-proxy.com/`.  Empty means the built-in list is used and the
    /// official `github.com` origin is always tried last.
    pub accelerator: String,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_update: false,
            check_interval_hours: 6,
            github_repo: crate::update::DEFAULT_REPOSITORY.to_string(),
            accelerator: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FnMusicConfig {
    /// Enables the optional fnOS Music playlist mirror.
    pub enabled: bool,
    /// fnOS base URL, for example `http://192.168.1.10:5666`.
    pub host_url: String,
    pub username: String,
    /// Plain text only in the local TOML, matching the Web login setting.
    pub password: String,
    /// Mirror local playlists periodically even without pressing a button.
    pub auto_sync: bool,
    /// Minutes between automatic sync passes.
    pub sync_interval_minutes: u64,
    /// fnOS commonly uses a self-signed certificate on the LAN.
    pub accept_invalid_certs: bool,
}

impl Default for FnMusicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host_url: String::new(),
            username: String::new(),
            password: String::new(),
            auto_sync: false,
            sync_interval_minutes: 10,
            accept_invalid_certs: true,
        }
    }
}

impl FnMusicConfig {
    /// The configured URL, or the loopback Music API when Flux runs on fnOS
    /// and the field was left empty.  Keeping the field empty means the
    /// detected value follows the host instead of being frozen into TOML.
    pub fn effective_host_url(&self) -> String {
        let configured = self.host_url.trim();
        if !configured.is_empty() {
            configured.to_string()
        } else {
            super::fnos::default_music_url()
                .unwrap_or_default()
                .to_string()
        }
    }

    pub fn is_configured(&self) -> bool {
        self.enabled
            && !self.effective_host_url().is_empty()
            && !self.username.trim().is_empty()
            && !self.password.is_empty()
    }
}

/// 飞牛音乐协议兼容层（服务端）的配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FnMusicServerConfig {
    /// 是否开启兼容层。关闭后 `/api/v1/**` 不再响应。
    pub enabled: bool,
    /// 是否允许用飞牛账号一键登录（需要 fnOS 的账号服务）。
    pub nas_oauth: bool,
    /// 飞牛账号服务的 client id，官方飞牛音乐用的是 `EDDLUH2WLY`。
    pub nas_oauth_client_id: String,
    /// 飞牛账号服务的 client secret。官方客户端未内置密钥，留空即可。
    pub nas_oauth_client_secret: String,
    /// 飞牛账号服务的 unix socket 路径。
    pub nas_accountsrv_socket: String,
    /// 跳转到飞牛登录页时使用的 NAS 地址，例如 `http://192.168.1.10:5666`。
    pub nas_base_url: String,
    /// OAuth 回调地址。留空时按 `nas_base_url` + `/music/oauth/result` 生成。
    pub nas_redirect_uri: String,
    /// 兼容层对外展示的服务器名。
    pub server_name: String,
    /// 手机端访问本服务使用的地址（FN Connect / DDNS / 反向代理）。
    /// 留空时客户端直接使用它填入的服务器地址。
    pub public_url: String,
    /// 是否校验官方客户端的 `authx` 签名。默认不校验，官方服务端同样默认不强制。
    pub verify_signature: bool,
}

impl Default for FnMusicServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            nas_oauth: true,
            nas_oauth_client_id: crate::fn_music_api::nas_oauth::DEFAULT_CLIENT_ID.to_string(),
            nas_oauth_client_secret: String::new(),
            nas_accountsrv_socket: crate::fn_music_api::nas_oauth::DEFAULT_ACCOUNTSRV_SOCKET
                .to_string(),
            nas_base_url: String::new(),
            nas_redirect_uri: String::new(),
            server_name: "Flux Music".to_string(),
            public_url: String::new(),
            verify_signature: false,
        }
    }
}

impl FnMusicServerConfig {
    /// 是否启用飞牛账号一键登录。只有在飞牛系统上且账号服务可用时才有效。
    pub fn nas_oauth_enabled(&self) -> bool {
        self.enabled && self.nas_oauth && crate::config::fnos::is_running_on_fnos()
    }

    pub fn nas_oauth_client_id(&self) -> String {
        let value = self.nas_oauth_client_id.trim();
        if value.is_empty() {
            crate::fn_music_api::nas_oauth::DEFAULT_CLIENT_ID.to_string()
        } else {
            value.to_string()
        }
    }

    pub fn nas_oauth_client_secret(&self) -> String {
        self.nas_oauth_client_secret.trim().to_string()
    }

    /// 飞牛登录页地址。未配置时使用本机的 5666 端口。
    pub fn nas_base_url(&self) -> String {
        let value = self.nas_base_url.trim();
        if value.is_empty() {
            crate::config::fnos::default_music_url()
                .unwrap_or("http://127.0.0.1:5666")
                .trim_end_matches('/')
                .to_string()
        } else {
            value.trim_end_matches('/').to_string()
        }
    }

    /// OAuth 回调地址。
    pub fn nas_redirect_uri(&self) -> String {
        let value = self.nas_redirect_uri.trim();
        if value.is_empty() {
            format!("{}/music/oauth/result", self.nas_base_url())
        } else {
            value.to_string()
        }
    }

    /// 手机端使用的公开地址，去掉首尾空白与末尾的斜杠。
    ///
    /// 旧版设置页把 `/flux-music` 当作推荐路径；1.0.20 起官方协议统一使用
    /// `/music`，这里把历史配置自动对齐，避免 `sys/config` 把客户端带偏。
    pub fn public_url(&self) -> String {
        let value = self.public_url.trim().trim_end_matches('/');
        match value.strip_suffix("/flux-music") {
            Some(base) => format!("{base}/music"),
            None => value.to_string(),
        }
    }

    /// 兼容层的服务器标识，保持稳定。
    pub fn server_guid(&self) -> String {
        crate::fn_music_api::protocol::md5_hex(&format!(
            "flux-music-server:{}",
            self.server_name.trim()
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NetworkConfig {
    pub proxy: String,
    pub request_timeout: u64,
    pub min_request_interval: f64,
    pub user_agents: Vec<String>,
    pub max_redirects: usize,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            proxy: String::new(),
            request_timeout: 15,
            min_request_interval: 1.5,
            user_agents: vec![
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36".to_string(),
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15".to_string(),
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0 Safari/537.36".to_string(),
            ],
            max_redirects: 8,
        }
    }
}

/// 本地音乐库文件的播放缓存。
///
/// 飞牛把远程网盘挂载成本地目录后，直接按 Range 读文件会受网盘随机读延迟
/// 影响；这里按固定分块把读过的数据落到 NAS 本地磁盘，并在播放时预读后续
/// 分块，第二次播放和拖动进度条都走本地缓存。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlaybackCacheConfig {
    /// 是否启用音乐库文件的分块播放缓存。
    pub enabled: bool,
    /// 缓存目录；留空时使用数据目录下的 `library-cache`。
    pub dir: String,
    /// 缓存总上限（MB），0 表示不限制。
    pub max_size_mb: u64,
    /// 每个分块的大小（KB）。
    pub chunk_size_kb: u64,
    /// 播放一个分块后继续预读的分块数。
    pub read_ahead_chunks: u64,
    /// 是否也缓存本地磁盘文件（默认只缓存与数据目录不同设备的远程挂载）。
    pub cache_local_files: bool,
}

impl Default for PlaybackCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: String::new(),
            max_size_mb: 2048,
            chunk_size_kb: 1024,
            read_ahead_chunks: 4,
            cache_local_files: false,
        }
    }
}

impl PlaybackCacheConfig {
    pub fn chunk_size_bytes(&self) -> u64 {
        self.chunk_size_kb.clamp(64, 16 * 1024) * 1024
    }

    pub fn max_bytes(&self) -> u64 {
        if self.max_size_mb == 0 {
            u64::MAX
        } else {
            self.max_size_mb.saturating_mul(1024 * 1024)
        }
    }

    pub fn read_ahead(&self) -> usize {
        self.read_ahead_chunks.min(32) as usize
    }
}

/// Fully resolved, absolute paths ready to be used by the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPaths {
    pub download_root: PathBuf,
    pub temp_dir: PathBuf,
    pub download_cache_dir: PathBuf,
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub source_cache_dir: PathBuf,
    pub log_dir: PathBuf,
    pub config_dir: PathBuf,
}

impl ResolvedPaths {
    pub fn all_dirs(&self) -> Vec<&Path> {
        vec![
            self.download_root.as_path(),
            self.temp_dir.as_path(),
            self.download_cache_dir.as_path(),
            self.data_dir.as_path(),
            self.source_cache_dir.as_path(),
            self.log_dir.as_path(),
        ]
    }
}

/// Returns the platform default application data directory.
pub fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var(format!("{ENV_PREFIX}DATA_DIR")) {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    // Docker / FPK images mount application data at /data.
    #[cfg(unix)]
    {
        let data = Path::new("/data");
        if data.is_dir() {
            return data.to_path_buf();
        }
    }
    dirs::data_dir()
        .map(|dir| dir.join("music-dl"))
        .unwrap_or_else(|| PathBuf::from(".").join("music-dl"))
}

/// Default location of the configuration file for a given data directory.
pub fn default_config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config").join("config.toml")
}

pub fn path_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}
