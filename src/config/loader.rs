//! Configuration loading: defaults + TOML + environment + command line.

use std::{
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use figment::{
    providers::{Env, Format, Serialized, Toml},
    Figment,
};
use parking_lot::RwLock;

use crate::{
    config::{
        app_config::{default_config_path, default_data_dir, AppConfig, ResolvedPaths, ENV_PREFIX},
        paths,
    },
    error::{AppError, Result},
};

/// Command line values that override every other source.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub config: Option<PathBuf>,
    pub download_root: Option<String>,
    pub database_path: Option<String>,
    pub data_dir: Option<String>,
    pub bind_address: Option<String>,
}

#[derive(Debug)]
pub struct LoadedConfig {
    pub manager: Arc<ConfigManager>,
    /// True when the configuration file did not exist and built-in defaults
    /// were used.
    pub used_defaults: bool,
}

/// Thread safe configuration holder with hot-reload support.
pub struct ConfigManager {
    path: PathBuf,
    config_dir: PathBuf,
    data: RwLock<AppConfig>,
}

impl std::fmt::Debug for ConfigManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigManager")
            .field("path", &self.path)
            .finish()
    }
}

impl ConfigManager {
    pub fn new(path: PathBuf, config: AppConfig) -> Self {
        let config_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            path,
            config_dir,
            data: RwLock::new(config),
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.path
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn snapshot(&self) -> AppConfig {
        self.data.read().clone()
    }

    pub fn resolved_paths(&self) -> Result<ResolvedPaths> {
        let config = self.data.read();
        paths::resolve_paths(&config, &self.config_dir)
    }

    /// Persists a new configuration, validates all paths and swaps it in.
    ///
    /// Returns notes about settings that only take effect after a restart.
    pub fn replace(&self, new_config: AppConfig) -> Result<Vec<String>> {
        validate(&new_config)?;
        let resolved = paths::resolve_paths(&new_config, &self.config_dir)?;
        paths::ensure_all_paths_ready(&resolved)?;
        save_to_file(&new_config, &self.path)?;

        let old = self.data.read().clone();
        let old_paths = paths::resolve_paths(&old, &self.config_dir)?;
        let mut restart_notes = Vec::new();
        if old_paths.database_path != resolved.database_path {
            restart_notes.push("数据库路径已修改，重启应用后生效。".to_string());
        }
        if old.basic.bind_address != new_config.basic.bind_address {
            restart_notes.push("监听地址已修改，重启应用后生效。".to_string());
        }
        if old.basic.log_level != new_config.basic.log_level {
            restart_notes.push("日志级别已修改，重启应用后生效。".to_string());
        }
        if old.basic.encrypt_key != new_config.basic.encrypt_key {
            restart_notes.push("加密密钥已修改，重启后请重新登录账号。".to_string());
        }

        *self.data.write() = new_config;
        Ok(restart_notes)
    }
}

/// Resolves the configuration file location.
///
/// Priority: CLI `--config` > `MUSIC_DL_CONFIG` > `./config.toml` >
/// `<data_dir>/config/config.toml`.
pub fn resolve_config_file(cli: Option<&Path>) -> (PathBuf, bool) {
    if let Some(path) = cli {
        return (path.to_path_buf(), true);
    }
    if let Ok(value) = std::env::var(format!("{ENV_PREFIX}CONFIG")) {
        if !value.trim().is_empty() {
            return (PathBuf::from(value), true);
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let local = cwd.join("config.toml");
    if local.exists() {
        return (local, false);
    }
    (default_config_path(&default_data_dir()), false)
}

fn has_explicit_config_key(path: &Path, section: &str, key: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(document) = text.parse::<toml::Value>() else {
        return false;
    };
    document
        .get(section)
        .and_then(|value| value.get(key))
        .is_some()
}

pub fn load(overrides: &CliOverrides) -> Result<LoadedConfig> {
    let (path, _explicit) = resolve_config_file(overrides.config.as_deref());
    let exists = path.exists();
    // `download_cache_dir` was introduced after older configs were written.
    // Figment fills a missing key from AppConfig::default(), which points at
    // the OS home directory and ignores `--data-dir` / the config's data_dir.
    // Remember whether the key was explicit so we can derive a safe fallback.
    let explicit_cache_dir =
        exists && has_explicit_config_key(&path, "paths", "download_cache_dir");

    let mut figment = Figment::new().merge(Serialized::defaults(AppConfig::default()));
    if exists {
        figment = figment.merge(Toml::file(&path));
    }
    figment = figment.merge(Env::prefixed(ENV_PREFIX).split("__"));

    let mut config: AppConfig = figment.extract()?;
    apply_flat_env(&mut config);
    apply_cli(&mut config, overrides);
    if !explicit_cache_dir || config.paths.download_cache_dir.trim().is_empty() {
        config.paths.download_cache_dir = Path::new(config.paths.data_dir.trim())
            .join("download-cache")
            .to_string_lossy()
            .into_owned();
    }
    migrate_legacy_naming(&mut config);

    // Resolve relative paths against the configuration directory.
    let config_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // If a relative data_dir was supplied, keep it relative in the file but
    // everything else is resolved on demand by `ConfigManager`.

    validate(&config)?;
    let _ = config_dir;

    Ok(LoadedConfig {
        manager: Arc::new(ConfigManager::new(path, config)),
        used_defaults: !exists,
    })
}

/// Older versions defaulted to `NN - title`. The product now uses the song
/// title as the file name, so carry that default forward without touching
/// genuinely customized templates.
fn migrate_legacy_naming(config: &mut AppConfig) {
    if config.naming.filename_template.trim() == "{track:02} - {title}" {
        config.naming.filename_template = "{title}".to_string();
    }
}

fn env_string(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn apply_flat_env(config: &mut AppConfig) {
    if let Some(value) = env_string(&format!("{ENV_PREFIX}BIND_ADDRESS")) {
        config.basic.bind_address = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}TIMEZONE")) {
        config.basic.timezone = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}ENCRYPT_KEY")) {
        config.basic.encrypt_key = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}LOG_LEVEL")) {
        config.basic.log_level = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}AUTH_USERNAME")) {
        config.auth.username = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}AUTH_PASSWORD")) {
        config.auth.password = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}AUTH_SESSION_HOURS")) {
        if let Ok(value) = value.parse::<u64>() {
            config.auth.session_hours = value;
        }
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}DOWNLOAD_ROOT")) {
        config.paths.download_root = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}TEMP_DIR")) {
        config.paths.temp_dir = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}DATA_DIR")) {
        config.paths.data_dir = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}DATABASE_PATH")) {
        config.paths.database_path = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}SOURCE_CACHE_DIR")) {
        config.paths.source_cache_dir = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}LOG_DIR")) {
        config.paths.log_dir = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}PROXY")) {
        config.network.proxy = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}REPO_URL")) {
        config.source_repo.repo_url = value;
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}MAX_CONCURRENT")) {
        if let Ok(value) = value.parse::<u32>() {
            config.download.max_concurrent = value;
        }
    }
    if let Some(value) = env_string(&format!("{ENV_PREFIX}DEFAULT_QUALITY")) {
        if let Ok(quality) = crate::core::quality::Quality::from_str(&value) {
            config.download.default_quality = quality;
        }
    }
}

fn apply_cli(config: &mut AppConfig, overrides: &CliOverrides) {
    if let Some(value) = &overrides.download_root {
        config.paths.download_root = value.clone();
    }
    if let Some(value) = &overrides.database_path {
        config.paths.database_path = value.clone();
    }
    if let Some(value) = &overrides.data_dir {
        config.paths.data_dir = value.clone();
    }
    if let Some(value) = &overrides.bind_address {
        config.basic.bind_address = value.clone();
    }
}

/// Validates values that would otherwise fail at runtime.
pub fn validate(config: &AppConfig) -> Result<()> {
    if config.download.max_concurrent == 0 {
        return Err(AppError::config("最大并发下载数必须大于 0"));
    }
    if config.basic.bind_address.trim().is_empty() {
        return Err(AppError::config("监听地址不能为空"));
    }
    if config.basic.encrypt_key.trim().is_empty() {
        return Err(AppError::config("加密密钥不能为空"));
    }
    if !config.auth.password.is_empty() {
        if config.auth.username.trim().is_empty() {
            return Err(AppError::config("登录账号不能为空"));
        }
        if let Some(problem) =
            crate::config::app_config::AuthConfig::password_problem(&config.auth.password)
        {
            return Err(AppError::config(problem));
        }
    }
    if config.auth.session_hours == 0 || config.auth.session_hours > 720 {
        return Err(AppError::config("登录会话有效期必须在 1 到 720 小时之间"));
    }
    chrono_tz::Tz::from_str(&config.basic.timezone)
        .map_err(|_| AppError::config(format!("无效的时区：{}", config.basic.timezone)))?;
    paths::validate_template(&config.naming.directory_template)?;
    paths::validate_template(&config.naming.filename_template)?;
    let update_cron = config.source_repo.update_cron.trim();
    let update_cron = if update_cron.split_whitespace().count() == 5 {
        format!("0 {update_cron}")
    } else {
        update_cron.to_string()
    };
    cron::Schedule::from_str(&update_cron)
        .map_err(|error| AppError::config(format!("音源更新 Cron 表达式无效：{error}")))?;
    if config.source_repo.keep_versions == 0 {
        return Err(AppError::config("音源历史版本保留数量必须大于 0"));
    }
    if !(1..=8).contains(&config.source_repo.max_concurrent_syncs) {
        return Err(AppError::config("音源并行同步数必须在 1 到 8 之间"));
    }
    if config.fn_music.enabled {
        let host = config.fn_music.effective_host_url();
        let host = host.trim();
        if host.is_empty() {
            return Err(AppError::config(
                "启用飞牛音乐同步时必须填写服务地址；当前不是飞牛系统，无法自动检测",
            ));
        }
        if !host.starts_with("http://") && !host.starts_with("https://") {
            return Err(AppError::config(
                "飞牛音乐服务地址必须以 http:// 或 https:// 开头",
            ));
        }
        if config.fn_music.username.trim().is_empty() || config.fn_music.password.is_empty() {
            return Err(AppError::config("启用飞牛音乐同步时必须填写账号和密码"));
        }
    }
    if !(1..=1440).contains(&config.fn_music.sync_interval_minutes) {
        return Err(AppError::config(
            "飞牛音乐自动同步间隔必须在 1 到 1440 分钟之间",
        ));
    }
    if config.fn_music_server.enabled {
        let base = config.fn_music_server.nas_base_url();
        if !base.is_empty() && !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(AppError::config(
                "飞牛音乐兼容层的 NAS 地址必须以 http:// 或 https:// 开头",
            ));
        }
    }
    if !(1..=168).contains(&config.update.check_interval_hours) {
        return Err(AppError::config("版本检查间隔必须在 1 到 168 小时之间"));
    }
    let repository = config.update.github_repo.trim();
    if repository.is_empty() || repository.split('/').count() != 2 {
        return Err(AppError::config(
            "更新仓库必须填写 GitHub 的 owner/name，例如 tttq/flux_music",
        ));
    }
    Ok(())
}

/// Writes the configuration as pretty TOML with a short header.
pub fn save_to_file(config: &AppConfig, path: &Path) -> Result<()> {
    let mut body = String::from(
        "# 音乐下载器配置文件\n\
         # 路径支持绝对路径、相对路径（相对本文件所在目录）以及 ${ENV_VAR} 引用。\n\
         # 修改后可在 Web 界面保存，或重启应用生效。\n\n",
    );
    body.push_str(&toml::to_string_pretty(config)?);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("toml.tmp");
    std::fs::write(&temp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // 配置中包含登录密码与账号加密密钥，只允许当前用户读写。
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Creates a default configuration file if it does not exist yet.
pub fn ensure_config_file(path: &Path, config: &AppConfig) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    save_to_file(config, path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Environment variables are process global; serialize tests that use them.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cli_has_highest_priority() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("MUSIC_DL_DOWNLOAD_ROOT", "D:/from-env");
        let overrides = CliOverrides {
            download_root: Some("D:/from-cli".to_string()),
            ..Default::default()
        };
        let config = load_with_overrides(&overrides);
        assert_eq!(config.paths.download_root, "D:/from-cli");
        std::env::remove_var("MUSIC_DL_DOWNLOAD_ROOT");
    }

    #[test]
    fn legacy_config_cache_dir_follows_data_dir() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let data_dir = dir.path().join("appdata");
        std::fs::write(
            &path,
            format!(
                "[paths]\ndata_dir = \"{}\"\ndownload_root = \"{}\"\n",
                data_dir.to_string_lossy().replace('\\', "/"),
                dir.path()
                    .join("music")
                    .to_string_lossy()
                    .replace('\\', "/")
            ),
        )
        .unwrap();

        let loaded = load(&CliOverrides {
            config: Some(path),
            ..Default::default()
        })
        .unwrap();
        let config = loaded.manager.snapshot();
        assert_eq!(
            Path::new(&config.paths.download_cache_dir),
            data_dir.join("download-cache")
        );
    }

    #[test]
    fn empty_cache_dir_falls_back_to_data_dir_when_resolving() {
        let mut config = AppConfig::default();
        config.paths.data_dir = "/var/lib/flux-music".to_string();
        config.paths.download_cache_dir.clear();
        let resolved =
            paths::resolve_paths(&config, Path::new("/var/lib/flux-music")).expect("paths resolve");
        assert_eq!(
            resolved.download_cache_dir,
            Path::new("/var/lib/flux-music/download-cache")
        );
    }

    #[test]
    fn legacy_default_filename_template_is_migrated() {
        let mut config = AppConfig::default();
        config.naming.filename_template = "{track:02} - {title}".to_string();
        migrate_legacy_naming(&mut config);
        assert_eq!(config.naming.filename_template, "{title}");
    }

    #[test]
    fn custom_filename_template_is_kept() {
        let mut config = AppConfig::default();
        config.naming.filename_template = "{artist} - {title}".to_string();
        migrate_legacy_naming(&mut config);
        assert_eq!(config.naming.filename_template, "{artist} - {title}");
    }

    #[test]
    fn invalid_template_is_rejected() {
        let mut config = AppConfig::default();
        config.naming.filename_template = "{nope}".to_string();
        assert!(validate(&config).is_err());
    }

    #[test]
    fn invalid_cron_is_rejected() {
        let mut config = AppConfig::default();
        config.source_repo.update_cron = "not a cron".to_string();
        assert!(validate(&config).is_err());
    }

    #[test]
    fn auth_password_minimum_is_validated() {
        let mut config = AppConfig::default();
        config.auth.password = "short".to_string();
        assert!(validate(&config).is_err());
        config.auth.password = "x".repeat(crate::config::app_config::MIN_PASSWORD_CHARS);
        assert!(validate(&config).is_ok());
    }

    #[test]
    fn legacy_source_repo_defaults_to_parallel_syncs() {
        let repo: crate::config::app_config::SourceRepoConfig =
            toml::from_str("repo_url = \"https://github.com/pdone/lx-music-source\"").unwrap();
        assert_eq!(repo.max_concurrent_syncs, 4);
    }

    #[test]
    fn parallel_sync_limit_is_validated() {
        let mut config = AppConfig::default();
        config.source_repo.max_concurrent_syncs = 0;
        assert!(validate(&config).is_err());
        config.source_repo.max_concurrent_syncs = 9;
        assert!(validate(&config).is_err());
        config.source_repo.max_concurrent_syncs = 8;
        assert!(validate(&config).is_ok());
    }

    #[test]
    fn empty_download_root_falls_back_to_data_dir_when_resolving() {
        let mut config = AppConfig::default();
        config.paths.data_dir = "/var/lib/flux-music".to_string();
        config.paths.download_root.clear();
        let resolved =
            paths::resolve_paths(&config, Path::new("/var/lib/flux-music")).expect("paths resolve");
        assert_eq!(
            resolved.download_root,
            Path::new("/var/lib/flux-music/downloads")
        );
    }

    #[test]
    fn first_run_setup_requires_both_library_path_and_credentials() {
        let mut config = AppConfig::default();
        // The built-in default is a valid path but has no password: still setup.
        assert!(config.needs_first_run_setup());
        config.auth.username = "admin".to_string();
        config.auth.password = "x".repeat(crate::config::app_config::MIN_PASSWORD_CHARS);
        assert!(!config.needs_first_run_setup());

        // A template placeholder counts as unset even when auth is configured.
        config.paths.download_root = "@DOWNLOAD_ROOT@".to_string();
        assert!(config.needs_first_run_setup());
        config.paths.download_root = "   ".to_string();
        assert!(config.needs_first_run_setup());
        config.paths.download_root = "/srv/music".to_string();
        assert!(!config.needs_first_run_setup());
    }

    fn load_with_overrides(overrides: &CliOverrides) -> AppConfig {
        // Avoid reading a developer's real config file.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = AppConfig::default();
        config.paths.data_dir = dir.path().join("data").to_string_lossy().to_string();
        config.paths.download_root = dir.path().join("downloads").to_string_lossy().to_string();
        save_to_file(&config, &path).unwrap();
        let (_, _) = resolve_config_file(Some(&path));
        let figment = Figment::new()
            .merge(Serialized::defaults(AppConfig::default()))
            .merge(Toml::file(&path))
            .merge(Env::prefixed(ENV_PREFIX).split("__"));
        let mut loaded: AppConfig = figment.extract().unwrap();
        apply_flat_env(&mut loaded);
        apply_cli(&mut loaded, overrides);
        loaded
    }
}
