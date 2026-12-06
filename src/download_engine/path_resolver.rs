//! Destination path resolution from naming templates.

use std::path::{Path, PathBuf};

use crate::{
    config::{
        app_config::{AppConfig, ResolvedPaths},
        paths::{
            render_template, safe_join, sanitize_filename_component, sanitize_relative_path,
            TemplateVars,
        },
    },
    core::{Quality, Track},
    error::Result,
};

#[derive(Debug, Clone, PartialEq)]
pub struct Destination {
    pub path: PathBuf,
    pub directory: PathBuf,
    pub relative: String,
    pub lyric_path: PathBuf,
    pub cover_path: PathBuf,
}

impl Destination {
    pub fn part_path(&self) -> PathBuf {
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "download".to_string());
        self.path.with_file_name(format!(".{name}.part"))
    }

    pub fn exists(&self) -> bool {
        self.path.exists()
    }
}

fn base_root(paths: &ResolvedPaths, custom: Option<&str>) -> Result<PathBuf> {
    let Some(custom) = custom.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(paths.download_root.clone());
    };
    let replaced = custom.replace("{download_root}", &paths.download_root.to_string_lossy());
    let path = Path::new(&replaced);
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        safe_join(&paths.download_root, &replaced)
    }
}

/// Resolves the final file path, plus sidecar lyric/cover paths.
pub fn resolve(
    config: &AppConfig,
    paths: &ResolvedPaths,
    track: &Track,
    playlist: &str,
    quality: Quality,
    ext: &str,
    custom_dir: Option<&str>,
) -> Result<Destination> {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let ext = if ext.is_empty() {
        quality.extension().to_string()
    } else {
        ext
    };

    let vars = TemplateVars {
        playlist: if playlist.trim().is_empty() {
            "未分类".to_string()
        } else {
            playlist.trim().to_string()
        },
        artist: track.artist.clone(),
        album: track.album.clone(),
        title: track.title.clone(),
        track: track.track_no.max(1),
        year: track.year,
        quality: quality.lx_id().to_string(),
        ext: ext.clone(),
        date: chrono::Local::now().format("%Y-%m-%d").to_string(),
        source: track.platform.key().to_string(),
    };

    let base = base_root(paths, custom_dir)?;
    let directory_template = config.naming.directory_template.trim();
    let directory_rendered = if directory_template.is_empty() {
        String::new()
    } else {
        render_template(directory_template, &vars, true)
    };
    let directory_relative = sanitize_relative_path(&directory_rendered);
    let directory = if directory_relative.is_empty() {
        base
    } else {
        safe_join(&base, &directory_relative)?
    };

    let raw_filename = render_template(&config.naming.filename_template, &vars, false);
    let mut filename = if raw_filename.trim().is_empty() {
        sanitize_filename_component(
            &format!("{} - {}", track.title, track.artist),
            config.naming.sanitize_filename,
        )
    } else {
        sanitize_filename_component(&raw_filename, config.naming.sanitize_filename)
    };
    let lower = filename.to_ascii_lowercase();
    if !lower.ends_with(&format!(".{ext}")) {
        filename.push('.');
        filename.push_str(&ext);
    }
    let path = directory.join(&filename);
    let relative = path
        .strip_prefix(&paths.download_root)
        .map(|value| value.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
    let lyric_path = path.with_extension("lrc");
    let cover_path = directory.join("cover.jpg");

    Ok(Destination {
        path,
        directory,
        relative,
        lyric_path,
        cover_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MusicPlatform;

    fn paths(root: &Path) -> ResolvedPaths {
        ResolvedPaths {
            download_root: root.to_path_buf(),
            temp_dir: root.join(".temp"),
            download_cache_dir: root.join("download-cache"),
            data_dir: root.to_path_buf(),
            database_path: root.join("music.db"),
            source_cache_dir: root.join("sources"),
            log_dir: root.join("logs"),
            config_dir: root.to_path_buf(),
        }
    }

    #[test]
    fn renders_nested_directory_and_filename() {
        let root = std::env::temp_dir().join("musicdl-path-test");
        let config = AppConfig::default();
        let mut track = Track::new("1", MusicPlatform::Netease, "爱在西元前", "周杰伦");
        track.album = "范特西".to_string();
        track.track_no = 1;
        let destination = resolve(
            &config,
            &paths(&root),
            &track,
            "每日推荐",
            Quality::Lossless,
            "flac",
            None,
        )
        .unwrap();
        assert!(destination.path.ends_with("周杰伦/范特西/爱在西元前.flac"));
        assert_eq!(destination.lyric_path.extension().unwrap(), "lrc");
        assert_eq!(destination.cover_path.file_name().unwrap(), "cover.jpg");
        assert!(destination.part_path().to_string_lossy().contains(".part"));
    }

    #[test]
    fn title_is_one_filename_component() {
        let root = std::env::temp_dir().join("musicdl-path-title-test");
        let config = AppConfig::default();
        let mut track = Track::new("1", MusicPlatform::Netease, "A/B:C", "歌手");
        track.album = "专辑".to_string();
        let destination = resolve(
            &config,
            &paths(&root),
            &track,
            "歌单",
            Quality::Lossless,
            "flac",
            None,
        )
        .unwrap();
        assert_eq!(
            destination.path.file_name().unwrap().to_string_lossy(),
            "A_B_C.flac"
        );
        assert_eq!(destination.path.parent().unwrap(), root.join("歌手/专辑"));
    }

    #[test]
    fn custom_dir_is_scoped_to_root() {
        let root = std::env::temp_dir().join("musicdl-path-test2");
        let config = AppConfig::default();
        let track = Track::new("1", MusicPlatform::Netease, "A", "B");
        let destination = resolve(
            &config,
            &paths(&root),
            &track,
            "P",
            Quality::High,
            "mp3",
            Some("Custom/Sub"),
        )
        .unwrap();
        assert!(destination.path.starts_with(root.join("Custom/Sub")));
        assert!(destination.path.to_string_lossy().ends_with(".mp3"));
    }

    #[test]
    fn rejects_escaping_custom_dir() {
        let root = std::env::temp_dir().join("musicdl-path-test3");
        let config = AppConfig::default();
        let track = Track::new("1", MusicPlatform::Netease, "A", "B");
        assert!(resolve(
            &config,
            &paths(&root),
            &track,
            "P",
            Quality::High,
            "mp3",
            Some("../escape")
        )
        .is_err());
    }
}
