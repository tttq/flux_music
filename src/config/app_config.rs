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
    pub paths: PathsConfig,
    pub naming: NamingConfig,
    pub download: DownloadConfig,
    pub source_repo: SourceRepoConfig,
    pub network: NetworkConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let data_dir = default_data_dir();
        let download_root = data_dir.join("downloads");
        Self {
            basic: BasicConfig::default(),
            paths: PathsConfig {
                download_root: path_string(&download_root),
                temp_dir: path_string(&download_root.join(".temp")),
                data_dir: path_string(&data_dir),
                database_path: path_string(&data_dir.join("music.db")),
                source_cache_dir: path_string(&data_dir.join("sources")),
                log_dir: path_string(&data_dir.join("logs")),
            },
            naming: NamingConfig::default(),
            download: DownloadConfig::default(),
            source_repo: SourceRepoConfig::default(),
            network: NetworkConfig::default(),
        }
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

/// All filesystem locations used by the application.
///
/// Values may contain `${ENV_VAR}` references and relative paths, which are
/// resolved against the directory that holds the configuration file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PathsConfig {
    pub download_root: String,
    pub temp_dir: String,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NamingConfig {
    /// Directory template, e.g. `{artist}/{album}`. Playlists are views over
    /// the same library, not directories that own copies of files.
    pub directory_template: String,
    /// File name template, e.g. `{track:02} - {title}`.
    pub filename_template: String,
    /// Strip characters that are illegal on ext4/NTFS/SMB.
    pub sanitize_filename: bool,
}

impl Default for NamingConfig {
    fn default() -> Self {
        Self {
            directory_template: "{artist}/{album}".to_string(),
            filename_template: "{track:02} - {title}".to_string(),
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
        }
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

/// Fully resolved, absolute paths ready to be used by the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPaths {
    pub download_root: PathBuf,
    pub temp_dir: PathBuf,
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
