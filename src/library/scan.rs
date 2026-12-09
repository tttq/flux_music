//! Recursive library scanner used by "rebuild music index".
//!
//! The scanner is deliberately forgiving: one unreadable file never aborts the
//! whole rebuild.  It reads embedded tags when possible and falls back to the
//! file name, so a library with missing metadata still gets an index.

use std::{collections::HashMap, path::Path};

use lofty::{
    file::{AudioFile, TaggedFileExt},
    tag::Accessor,
};

use crate::{
    core::{track::normalize_for_match, Quality},
    storage::{db::now_string, music_index_repo::MusicIndexEntry},
};

const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "m4a", "aac", "ogg", "opus", "wav", "ape", "aiff", "aif", "dsf", "dff", "wma",
    "dts", "mka", "alac", "wv", "mpc",
];

const SKIP_DIRS: &[&str] = &[
    "playlists",
    "staging",
    "download-cache",
    "download_cache",
    ".temp",
    "temp",
    "缓存",
    "@eadir",
    "#recycle",
    "lost+found",
    "system volume information",
];

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub scanned: usize,
    pub indexed: usize,
    pub skipped: usize,
    pub errors: usize,
    pub error_samples: Vec<String>,
    pub entries: Vec<MusicIndexEntry>,
}

impl ScanReport {
    pub fn summary(&self) -> String {
        let mut text = format!(
            "扫描 {} 个音频文件，重建 {} 条索引，跳过 {} 个",
            self.scanned, self.indexed, self.skipped
        );
        if self.errors > 0 {
            text.push_str(&format!("，{} 个读取失败", self.errors));
        }
        text
    }
}

pub fn scan_library(root: &Path) -> ScanReport {
    let mut report = ScanReport::default();
    if !root.is_dir() {
        report.errors = 1;
        report
            .error_samples
            .push(format!("下载根目录不存在：{}", root.display()));
        return report;
    }

    let mut by_identity: HashMap<(String, Quality), MusicIndexEntry> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(read_dir) => read_dir,
            Err(error) => {
                report.errors += 1;
                if report.error_samples.len() < 8 {
                    report
                        .error_samples
                        .push(format!("无法读取目录 {}：{error}", dir.display()));
                }
                continue;
            }
        };
        for item in read_dir {
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    report.errors += 1;
                    if report.error_samples.len() < 8 {
                        report
                            .error_samples
                            .push(format!("读取目录项失败：{error}"));
                    }
                    continue;
                }
            };
            let path = item.path();
            let file_type = match item.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_dir() {
                if should_skip_dir(&path) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !file_type.is_file() || !is_audio_path(&path) {
                continue;
            }
            report.scanned += 1;
            match scan_file(&path, root) {
                Ok(entry) => {
                    let key = (entry.song_key.clone(), entry.quality);
                    match by_identity.get(&key) {
                        Some(existing) if existing.file_size >= entry.file_size => {
                            report.skipped += 1;
                        }
                        _ => {
                            by_identity.insert(key, entry);
                        }
                    }
                }
                Err(error) => {
                    report.errors += 1;
                    if report.error_samples.len() < 8 {
                        report
                            .error_samples
                            .push(format!("{}：{error}", path.display()));
                    }
                }
            }
        }
    }

    report.entries = by_identity.into_values().collect();
    report.entries.sort_by(|a, b| {
        a.artist
            .cmp(&b.artist)
            .then_with(|| a.album.cmp(&b.album))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.quality.rank().cmp(&b.quality.rank()))
    });
    report.indexed = report.entries.len();
    report
}

fn should_skip_dir(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    name.starts_with('.') || SKIP_DIRS.contains(&name.as_str())
}

fn is_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

fn scan_file(path: &Path, library_root: &Path) -> std::result::Result<MusicIndexEntry, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.len() == 0 {
        return Err("空文件".to_string());
    }

    let mut title = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("未知歌曲")
        .trim()
        .to_string();
    let mut artist = "未知艺术家".to_string();
    let mut album = "未知专辑".to_string();
    let mut duration_secs = 0u32;
    let mut sample_rate = None;
    let mut bit_depth = None;
    let mut bitrate = None;

    if let Ok(tagged) = lofty::read_from_path(path) {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(value) = tag.title().filter(|value| !value.trim().is_empty()) {
                title = value.to_string();
            }
            if let Some(value) = tag.artist().filter(|value| !value.trim().is_empty()) {
                artist = value.to_string();
            }
            if let Some(value) = tag.album().filter(|value| !value.trim().is_empty()) {
                album = value.to_string();
            }
        }
        let properties = tagged.properties();
        duration_secs = properties.duration().as_secs().min(u32::MAX as u64) as u32;
        sample_rate = properties.sample_rate();
        bit_depth = properties.bit_depth();
        bitrate = properties.audio_bitrate();
    }

    if artist == "未知艺术家" || album == "未知专辑" {
        infer_folder_metadata(path, library_root, &mut artist, &mut album);
    }

    let quality = infer_quality(path, sample_rate, bit_depth, bitrate);
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let song_key = normalize_for_match(&format!("{title} {artist}"));
    let now = now_string();
    Ok(MusicIndexEntry {
        song_key,
        quality,
        platform: "local".to_string(),
        track_id: String::new(),
        title,
        artist,
        album,
        path: path.to_string_lossy().to_string(),
        file_size: metadata.len(),
        ext,
        duration_secs,
        source: "scan".to_string(),
        created_at: now.clone(),
        updated_at: now,
    })
}

fn infer_folder_metadata(
    path: &Path,
    library_root: &Path,
    artist: &mut String,
    album: &mut String,
) {
    let relative = path.strip_prefix(library_root).unwrap_or(path);
    let mut folders: Vec<&str> = relative
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter_map(|component| component.as_os_str().to_str())
                .collect()
        })
        .unwrap_or_default();
    folders.retain(|name| !name.trim().is_empty());
    match folders.len() {
        0 => {}
        1 => {
            if artist == "未知艺术家" {
                *artist = folders[0].to_string();
            }
        }
        2 => {
            if artist == "未知艺术家" {
                *artist = folders[0].to_string();
            }
            if album == "未知专辑" {
                *album = folders[1].to_string();
            }
        }
        _ => {
            if artist == "未知艺术家" {
                *artist = folders[folders.len() - 2].to_string();
            }
            if album == "未知专辑" {
                *album = folders[folders.len() - 1].to_string();
            }
        }
    }
}

fn infer_quality(
    path: &Path,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    bitrate: Option<u32>,
) -> Quality {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let lossless = matches!(
        ext.as_str(),
        "flac" | "ape" | "wav" | "aiff" | "aif" | "dsf" | "dff" | "alac" | "wv"
    );
    if lossless {
        if matches!(ext.as_str(), "dsf" | "dff")
            || bit_depth.is_some_and(|depth| depth >= 24)
            || sample_rate.is_some_and(|rate| rate >= 88_200)
            || bitrate.is_some_and(|rate| rate >= 1_500)
        {
            return Quality::HiRes;
        }
        return Quality::Lossless;
    }

    match bitrate {
        Some(rate) if rate >= 300 => Quality::High,
        Some(rate) if rate > 0 => Quality::Standard,
        _ if matches!(ext.as_str(), "m4a" | "aac" | "opus") => Quality::High,
        _ => Quality::Standard,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download_engine::tag_writer::{silent_wav, write_tags, TrackTags};

    #[test]
    fn scans_audio_and_skips_playlist_directory() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("周杰伦").join("叶惠美").join("晴天.wav");
        std::fs::create_dir_all(song.parent().unwrap()).unwrap();
        std::fs::write(&song, silent_wav(1, 8_000)).unwrap();
        write_tags(
            &song,
            &TrackTags {
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                album: "叶惠美".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        let playlists = dir.path().join("Playlists");
        std::fs::create_dir_all(&playlists).unwrap();
        std::fs::write(playlists.join("test.m3u8"), "#EXTM3U").unwrap();
        std::fs::write(dir.path().join("周杰伦").join("temp.part"), b"x").unwrap();

        let report = scan_library(dir.path());
        assert_eq!(report.scanned, 1);
        assert_eq!(report.indexed, 1);
        assert_eq!(report.entries[0].title, "晴天");
        assert_eq!(report.entries[0].artist, "周杰伦");
        assert_eq!(report.entries[0].quality, Quality::Lossless);
        assert!(report.entries[0].path.ends_with("晴天.wav"));
    }

    #[test]
    fn missing_tags_fall_back_to_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("周杰伦").join("叶惠美").join("晴天.wav");
        std::fs::create_dir_all(song.parent().unwrap()).unwrap();
        std::fs::write(&song, silent_wav(1, 8_000)).unwrap();

        let report = scan_library(dir.path());
        assert_eq!(report.indexed, 1);
        assert_eq!(report.entries[0].title, "晴天");
        assert_eq!(report.entries[0].artist, "周杰伦");
        assert_eq!(report.entries[0].album, "叶惠美");
    }

    #[test]
    fn missing_root_is_reported() {
        let report = scan_library(Path::new("/definitely/not/here"));
        assert_eq!(report.indexed, 0);
        assert_eq!(report.errors, 1);
    }
}
