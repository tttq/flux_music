//! Path expansion, validation and naming-template rendering.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use once_cell::sync::Lazy;
use regex::Regex;

use crate::{
    config::app_config::AppConfig,
    error::{AppError, Result},
};

static ENV_REF: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").expect("valid env regex"));
static PLACEHOLDER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\{\{|\}\}|\{([A-Za-z_][A-Za-z0-9_]*)(?::(\d+))?\}").expect("valid template regex")
});

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    WINDOWS_RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Expands `${ENV_VAR}` references and `~`, then resolves relative paths
/// against `base_dir`.
pub fn expand_path(raw: &str, base_dir: &Path) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AppError::config("路径配置不能为空"));
    }

    let mut missing = Vec::new();
    let expanded = ENV_REF.replace_all(raw, |caps: &regex::Captures<'_>| {
        let name = &caps[1];
        match std::env::var(name) {
            Ok(value) => value,
            Err(_) => {
                missing.push(name.to_string());
                caps[0].to_string()
            }
        }
    });
    if !missing.is_empty() {
        return Err(AppError::config(format!(
            "路径 `{raw}` 引用了未设置的环境变量：{}",
            missing.join(", ")
        )));
    }

    let expanded = shellexpand::tilde(expanded.as_ref()).to_string();
    let path = PathBuf::from(expanded);
    let path = if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    };
    Ok(normalize_lexical(&path))
}

/// Removes `.`/`..` components without touching the filesystem.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Validates the configured paths and returns absolute resolved values.
pub fn resolve_paths(
    config: &AppConfig,
    config_dir: &Path,
) -> Result<crate::config::app_config::ResolvedPaths> {
    let data_dir = expand_path(&config.paths.data_dir, config_dir)?;
    // 首次启动引导完成前 `download_root` 允许为空：先落在数据目录下的
    // downloads 作为临时库，保证服务能启动并打开初始化页面；引导保存后
    // 立即切换为用户选择的真实音乐库。
    let download_root = if config.paths.download_root.trim().is_empty() {
        data_dir.join("downloads")
    } else {
        expand_path(&config.paths.download_root, config_dir)?
    };
    let download_cache_dir = if config.paths.download_cache_dir.trim().is_empty() {
        data_dir.join("download-cache")
    } else {
        expand_path(&config.paths.download_cache_dir, config_dir)?
    };
    Ok(crate::config::app_config::ResolvedPaths {
        download_root,
        temp_dir: expand_path(&config.paths.temp_dir, config_dir)?,
        download_cache_dir,
        data_dir,
        database_path: expand_path(&config.paths.database_path, config_dir)?,
        source_cache_dir: expand_path(&config.paths.source_cache_dir, config_dir)?,
        log_dir: expand_path(&config.paths.log_dir, config_dir)?,
        config_dir: config_dir.to_path_buf(),
    })
}

/// Creates every configured directory and verifies it is writable.
///
/// Returns the directories that were created for reporting purposes.
pub fn ensure_paths_ready(
    paths: &crate::config::app_config::ResolvedPaths,
) -> Result<Vec<PathBuf>> {
    ensure_paths(paths, false)
}

/// Like [`ensure_paths_ready`], but also creates and write-tests the music
/// library. Only use this when the user explicitly saves a new configuration;
/// startup must not touch a remote mount synchronously.
pub fn ensure_all_paths_ready(
    paths: &crate::config::app_config::ResolvedPaths,
) -> Result<Vec<PathBuf>> {
    ensure_paths(paths, true)
}

fn ensure_paths(
    paths: &crate::config::app_config::ResolvedPaths,
    check_library: bool,
) -> Result<Vec<PathBuf>> {
    let mut created = Vec::new();
    let mut dirs = vec![
        paths.temp_dir.as_path(),
        paths.download_cache_dir.as_path(),
        paths.data_dir.as_path(),
        paths.source_cache_dir.as_path(),
        paths.log_dir.as_path(),
    ];
    if check_library {
        dirs.push(paths.download_root.as_path());
    }
    for dir in dirs {
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|error| {
                AppError::config(format!("无法创建目录 {}：{error}", dir.display()))
            })?;
            created.push(dir.to_path_buf());
        } else if !dir.is_dir() {
            return Err(AppError::config(format!(
                "路径 {} 已存在但不是目录",
                dir.display()
            )));
        }
        check_writable(dir)?;
    }

    if let Some(parent) = paths.database_path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|error| {
                AppError::config(format!("无法创建数据库目录 {}：{error}", parent.display()))
            })?;
            created.push(parent.to_path_buf());
        }
        check_writable(parent)?;
    }

    Ok(created)
}

fn check_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(
        ".musicdl-write-test-{}-{}",
        std::process::id(),
        chrono::Local::now()
            .timestamp_nanos_opt()
            .unwrap_or_default()
    ));
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(error) => Err(AppError::config(format!(
            "目录 {} 不可写：{error}",
            dir.display()
        ))),
    }
}

/// Values available to directory and file name templates.
#[derive(Debug, Clone, Default)]
pub struct TemplateVars {
    pub playlist: String,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub track: u32,
    pub year: Option<i32>,
    pub quality: String,
    pub ext: String,
    pub date: String,
    pub source: String,
}

impl TemplateVars {
    pub fn new() -> Self {
        Self {
            playlist: "未分类".to_string(),
            artist: "未知艺术家".to_string(),
            album: "未知专辑".to_string(),
            title: "未命名".to_string(),
            track: 1,
            year: None,
            quality: "flac".to_string(),
            ext: "flac".to_string(),
            date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            source: "local".to_string(),
        }
    }

    pub fn with_date(mut self, date: impl Into<String>) -> Self {
        self.date = date.into();
        self
    }

    fn value(&self, key: &str) -> Option<String> {
        Some(match key {
            "playlist" => self.playlist.clone(),
            "artist" => self.artist.clone(),
            "album" => self.album.clone(),
            "title" => self.title.clone(),
            "track" => self.track.to_string(),
            "year" => self.year.map(|year| year.to_string()).unwrap_or_default(),
            "quality" => self.quality.clone(),
            "ext" => self.ext.clone(),
            "date" => self.date.clone(),
            "source" => self.source.clone(),
            _ => return None,
        })
    }

    pub fn as_map(&self) -> HashMap<String, String> {
        [
            "playlist", "artist", "album", "title", "track", "year", "quality", "ext", "date",
            "source",
        ]
        .into_iter()
        .filter_map(|key| self.value(key).map(|value| (key.to_string(), value)))
        .collect()
    }
}

/// Renders a naming template. Unknown placeholders render as an empty string.
pub fn render_template(template: &str, vars: &TemplateVars, sanitize: bool) -> String {
    let rendered = PLACEHOLDER.replace_all(template, |caps: &regex::Captures<'_>| {
        let whole = &caps[0];
        if whole == "{{" {
            return "{".to_string();
        }
        if whole == "}}" {
            return "}".to_string();
        }
        let key = &caps[1];
        let width = caps
            .get(2)
            .and_then(|value| value.as_str().parse::<usize>().ok());
        match vars.value(key) {
            Some(value) => match width {
                Some(width) if key == "track" => {
                    let number = vars.track as i64;
                    format!("{number:0width$}", width = width)
                }
                _ => value,
            },
            None => String::new(),
        }
    });

    if sanitize {
        sanitize_relative_path(rendered.as_ref())
    } else {
        rendered.into_owned()
    }
}

/// Returns all placeholders used by a template.
pub fn template_placeholders(template: &str) -> Vec<String> {
    let mut names = Vec::new();
    for caps in PLACEHOLDER.captures_iter(template) {
        if let Some(name) = caps.get(1) {
            names.push(name.as_str().to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

/// Validates that a template only uses supported placeholders.
pub fn validate_template(template: &str) -> Result<()> {
    if template.trim().is_empty() {
        return Err(AppError::config("命名模板不能为空"));
    }
    let supported = [
        "playlist", "artist", "album", "title", "track", "year", "quality", "ext", "date", "source",
    ];
    let unknown: Vec<_> = template_placeholders(template)
        .into_iter()
        .filter(|name| !supported.contains(&name.as_str()))
        .collect();
    if !unknown.is_empty() {
        return Err(AppError::config(format!(
            "命名模板包含不支持的变量：{}",
            unknown.join(", ")
        )));
    }
    Ok(())
}

/// Sanitizes a relative path, keeping the directory structure intact.
pub fn sanitize_relative_path(raw: &str) -> String {
    let mut parts = Vec::new();
    for part in raw.split(['/', '\\']) {
        let trimmed = part.trim();
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        if trimmed == ".." {
            continue;
        }
        parts.push(sanitize_component(trimmed));
    }
    parts.join("/")
}

/// Sanitizes a single path component for ext4 / NTFS / SMB compatibility.
pub fn sanitize_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let illegal = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'
        ) || ch.is_control();
        if illegal {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let mut out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out = "未命名".to_string();
    }
    if is_windows_reserved(&out) {
        out = format!("_{out}");
    }
    // Keep well below the 255-byte limit of common filesystems.
    if out.chars().count() > 120 {
        out = out.chars().take(120).collect();
    }
    out
}

/// Sanitizes a rendered file-name template as one path component.
///
/// The directory template owns subdirectories; a slash in a song title must
/// never turn into a directory. When `sanitize` is false, characters that are
/// legal on the target filesystem are preserved, but path separators and
/// control characters are still neutralized for safety.
pub fn sanitize_filename_component(raw: &str, sanitize: bool) -> String {
    if sanitize {
        return sanitize_component(raw);
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '/' | '\\' | '\0') || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let mut out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out = "未命名".to_string();
    }
    if is_windows_reserved(&out) {
        out = format!("_{out}");
    }
    if out.chars().count() > 120 {
        out = out.chars().take(120).collect();
    }
    out
}

/// Formats a track number with zero padding, used by the preview UI.
pub fn format_track(track: u32, width: usize) -> String {
    format!("{:0width$}", track, width = width)
}

/// Joins a user supplied relative directory to a root, rejecting escapes.
pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    let relative = relative.trim();
    if relative.is_empty() {
        return Ok(root.to_path_buf());
    }
    let relative = Path::new(relative);
    if relative.is_absolute() {
        return Err(AppError::bad_request("保存子目录必须是相对路径"));
    }
    let normalized = normalize_lexical(relative);
    if normalized.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(AppError::bad_request("保存子目录不能包含上级目录"));
    }
    Ok(root.join(normalized))
}

/// Produces a human readable preview of a destination path.
pub fn preview_destination(
    root: &Path,
    directory_template: &str,
    filename_template: &str,
    vars: &TemplateVars,
    sanitize: bool,
) -> PathBuf {
    let dir = sanitize_relative_path(&render_template(directory_template, vars, false));
    let mut file =
        sanitize_filename_component(&render_template(filename_template, vars, false), sanitize);
    if !vars.ext.is_empty()
        && !file
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", vars.ext.to_ascii_lowercase()))
    {
        file.push('.');
        file.push_str(&vars.ext);
    }
    if file.is_empty() {
        file = format!("未命名.{}", vars.ext);
    }
    if dir.is_empty() {
        root.join(file)
    } else {
        root.join(dir).join(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_relative_and_tilde() {
        let base = Path::new("D:/appdata/config");
        let path = expand_path("logs/run.log", base).unwrap();
        assert!(path.ends_with("appdata/config/logs/run.log"));
        let path = expand_path("~/Music", base).unwrap();
        assert!(path.is_absolute());
    }

    #[test]
    fn missing_env_var_is_reported() {
        std::env::remove_var("MUSIC_DL_TEST_MISSING");
        let error = expand_path("${MUSIC_DL_TEST_MISSING}/Music", Path::new("/tmp")).unwrap_err();
        assert!(error.to_string().contains("MUSIC_DL_TEST_MISSING"));
    }

    #[test]
    fn sanitizes_illegal_characters() {
        assert_eq!(sanitize_component("a/b:c*?"), "a_b_c__");
        assert_eq!(sanitize_component("CON"), "_CON");
        assert_eq!(sanitize_component("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_component("  ..  "), "未命名");
        assert_eq!(sanitize_filename_component("NUL.flac", false), "_NUL.flac");
        assert_eq!(sanitize_component("正常名称"), "正常名称");
    }

    #[test]
    fn renders_templates_with_padding_and_nested_dirs() {
        let mut vars = TemplateVars::new();
        vars.playlist = "每日推荐".into();
        vars.artist = "周杰伦".into();
        vars.album = "范特西".into();
        vars.title = "爱在西元前".into();
        vars.track = 1;
        vars.year = Some(2001);
        vars.ext = "flac".into();
        vars.quality = "flac".into();
        vars.date = "2026-12-04".into();

        let dir = render_template("{playlist}/{artist} - {album}", &vars, true);
        assert_eq!(dir, "每日推荐/周杰伦 - 范特西");
        let file = render_template("{track:02} - {title} - {artist}", &vars, true);
        assert_eq!(file, "01 - 爱在西元前 - 周杰伦");
        let path = preview_destination(
            Path::new("/music"),
            "{playlist}/{artist} - {album}",
            "{track:02} - {title} - {artist}",
            &vars,
            true,
        );
        assert!(path.ends_with("每日推荐/周杰伦 - 范特西/01 - 爱在西元前 - 周杰伦.flac"));
    }

    #[test]
    fn validates_template_variables() {
        assert!(validate_template("{playlist}/{artist}").is_ok());
        assert!(validate_template("{unknown}").is_err());
    }

    #[test]
    fn safe_join_rejects_escapes() {
        let root = Path::new("/music");
        assert!(safe_join(root, "../etc").is_err());
        assert!(safe_join(root, "/etc").is_err());
        assert_eq!(safe_join(root, "每日推荐").unwrap(), root.join("每日推荐"));
    }
}
