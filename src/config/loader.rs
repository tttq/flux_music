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
        paths::ensure_paths_ready(&resolved)?;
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

pub fn load(overrides: &CliOverrides) -> Result<LoadedConfig> {
    let (path, _explicit) = resolve_config_file(overrides.config.as_deref());
    let exists = path.exists();

    let mut figment = Figment::new().merge(Serialized::defaults(AppConfig::default()));
    if exists {
        figment = figment.merge(Toml::file(&path));
    }
    figment = figment.merge(Env::prefixed(ENV_PREFIX).split("__"));

    let mut config: AppConfig = figment.extract()?;
    apply_flat_env(&mut config);
    apply_cli(&mut config, overrides);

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
