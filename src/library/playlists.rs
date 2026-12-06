//! Automatic playlist files for fnOS Music / Navidrome / Jellyfin.
//!
//! Every imported/local playlist gets one UTF-8 `.m3u` under
//! `<download_root>/Playlists/`.  The file is refreshed after downloads,
//! imports and a rebuild, with paths relative to the playlist file.  A marker
//! comment lets Flux Music remove only files it generated itself.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::sync::Notify;

use crate::{
    config::{app_config::ResolvedPaths, loader::ConfigManager, paths::sanitize_component},
    core::{PlaylistOrigin, SavedPlaylist},
    error::{AppError, Result},
    library::index::MusicIndex,
    storage::playlist_repo::PlaylistRepo,
};

pub const PLAYLIST_DIR: &str = "Playlists";
pub const PLAYLIST_EXTENSION: &str = "m3u";
const GENERATED_MARKER: &str = "# GENERATED-BY: Flux Music";

#[derive(Debug, Clone, Default)]
pub struct PlaylistSyncReport {
    pub playlists: usize,
    pub written: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub exported_tracks: usize,
    pub missing_tracks: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PlaylistFileReport {
    pub playlist_name: String,
    pub path: PathBuf,
    pub exported: usize,
    pub missing: usize,
}

#[derive(Clone)]
pub struct PlaylistFiles {
    config: Arc<ConfigManager>,
    repo: PlaylistRepo,
    index: Arc<MusicIndex>,
    notify: Arc<Notify>,
}

impl std::fmt::Debug for PlaylistFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaylistFiles").finish()
    }
}

impl PlaylistFiles {
    pub fn new(config: Arc<ConfigManager>, repo: PlaylistRepo, index: Arc<MusicIndex>) -> Self {
        Self {
            config,
            repo,
            index,
            notify: Arc::new(Notify::new()),
        }
    }

    /// Schedules a debounced full refresh.  Multiple downloads completing in
    /// the same window collapse into one write pass.
    pub fn notify_change(&self) {
        self.notify.notify_one();
    }

    /// Starts the background refresh worker.  Call once during bootstrap.
    pub fn spawn_worker(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.notify.notified().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(error) = this.sync_all().await {
                    tracing::warn!(%error, "自动刷新歌单文件失败");
                }
            }
        });
    }

    pub fn playlist_dir(paths: &ResolvedPaths) -> PathBuf {
        paths.download_root.join(PLAYLIST_DIR)
    }

    /// Rewrites every imported/local playlist.  Account-only playlists stay as
    /// views in the app until the user copies them to local.
    pub async fn sync_all(&self) -> Result<PlaylistSyncReport> {
        let paths = self.config.resolved_paths()?;
        let dir = Self::playlist_dir(&paths);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|error| AppError::internal(format!("无法创建歌单目录：{error}")))?;

        let playlists = self.repo.list(PlaylistOrigin::Imported, None, 500).await?;
        let mut report = PlaylistSyncReport {
            playlists: playlists.len(),
            ..Default::default()
        };
        let mut used = HashSet::new();
        let mut expected = HashSet::new();
        for playlist in &playlists {
            match self
                .write_playlist(playlist, &paths, &mut used, false)
                .await
            {
                Ok((file, exported, missing, changed)) => {
                    expected.insert(file.file_name().unwrap_or_default().to_owned());
                    report.exported_tracks += exported;
                    report.missing_tracks += missing;
                    if changed {
                        report.written += 1;
                    } else {
                        report.unchanged += 1;
                    }
                }
                Err(error) => {
                    report
                        .errors
                        .push(format!("{}：{}", playlist.name, error.user_message()))
                }
            }
        }
        report.removed = remove_stale_generated(&dir, &expected).await;
        Ok(report)
    }

    /// Writes one playlist immediately (manual export and import hooks).
    pub async fn sync_playlist(&self, playlist: &SavedPlaylist) -> Result<PlaylistFileReport> {
        let paths = self.config.resolved_paths()?;
        let dir = Self::playlist_dir(&paths);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|error| AppError::internal(format!("无法创建歌单目录：{error}")))?;

        let existing = self.repo.list(PlaylistOrigin::Imported, None, 500).await?;
        let mut used = HashSet::new();
        for other in existing.iter().filter(|other| other.id != playlist.id) {
            let _ = playlist_file_name(other, &mut used);
        }
        let (file, exported, missing, _) = self
            .write_playlist(playlist, &paths, &mut used, false)
            .await?;
        Ok(PlaylistFileReport {
            playlist_name: playlist.name.clone(),
            path: file,
            exported,
            missing,
        })
    }

    async fn write_playlist(
        &self,
        playlist: &SavedPlaylist,
        paths: &ResolvedPaths,
        used: &mut HashSet<String>,
        _force: bool,
    ) -> Result<(PathBuf, usize, usize, bool)> {
        let file_name = playlist_file_name(playlist, used);
        let target = Self::playlist_dir(paths).join(&file_name);
        let body = self.render(playlist, paths);
        let existing = tokio::fs::read_to_string(&target).await.ok();
        let changed = existing.as_deref() != Some(body.body.as_str());
        if changed {
            tokio::fs::write(&target, body.body.as_bytes())
                .await
                .map_err(|error| {
                    AppError::internal(format!("写入歌单文件 {} 失败：{error}", target.display()))
                })?;
        }
        Ok((target, body.exported, body.missing, changed))
    }

    fn render(&self, playlist: &SavedPlaylist, paths: &ResolvedPaths) -> RenderedPlaylist {
        let mut body = String::new();
        body.push_str("#EXTM3U\n");
        body.push_str(&format!("#PLAYLIST:{}\n", m3u_text(&playlist.name)));
        body.push_str(GENERATED_MARKER);
        body.push('\n');

        let mut exported = 0usize;
        let mut missing = 0usize;
        for track in &playlist.tracks {
            let Some(path) = self.index.local_path(track) else {
                body.push_str(&format!("# MISSING: {}\n", m3u_text(&track.display_name())));
                missing += 1;
                continue;
            };
            let Ok(relative) = path.strip_prefix(&paths.download_root) else {
                body.push_str(&format!("# MISSING: {}\n", m3u_text(&track.display_name())));
                missing += 1;
                continue;
            };
            let reference = format!("../{}", relative.to_string_lossy().replace('\\', "/"));
            body.push_str(&format!(
                "#EXTINF:{},{}\n{}\n",
                track.duration_secs,
                m3u_text(&track.display_name()),
                reference
            ));
            exported += 1;
        }
        RenderedPlaylist {
            body,
            exported,
            missing,
        }
    }
}

struct RenderedPlaylist {
    body: String,
    exported: usize,
    missing: usize,
}

fn playlist_file_name(playlist: &SavedPlaylist, used: &mut HashSet<String>) -> String {
    let mut base = sanitize_component(playlist.name.trim());
    if base.trim().is_empty() {
        base = "未命名歌单".to_string();
    }
    let mut candidate = format!("{base}.{PLAYLIST_EXTENSION}");
    if used.contains(&candidate) {
        let suffix = playlist.id.chars().take(6).collect::<String>();
        candidate = format!("{base} [{suffix}].{PLAYLIST_EXTENSION}");
    }
    used.insert(candidate.clone());
    candidate
}

async fn remove_stale_generated(dir: &Path, expected: &HashSet<std::ffi::OsString>) -> usize {
    let mut removed = 0;
    let mut queue = VecDeque::from([dir.to_path_buf()]);
    while let Some(current) = queue.pop_front() {
        let Ok(mut read_dir) = tokio::fs::read_dir(&current).await else {
            continue;
        };
        while let Ok(Some(item)) = read_dir.next_entry().await {
            let path = item.path();
            let Ok(file_type) = item.file_type().await else {
                continue;
            };
            if file_type.is_dir() {
                queue.push_back(path);
                continue;
            }
            if !path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case(PLAYLIST_EXTENSION) || ext.eq_ignore_ascii_case("m3u8")
                })
            {
                continue;
            }
            if current == dir && path.file_name().is_some_and(|name| expected.contains(name)) {
                continue;
            }
            let generated = tokio::fs::read_to_string(&path)
                .await
                .map(|text| text.contains(GENERATED_MARKER))
                .unwrap_or(false);
            if generated && tokio::fs::remove_file(&path).await.is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn m3u_text(value: &str) -> String {
    value
        .replace(['\r', '\n'], " ")
        .trim()
        .trim_start_matches('\u{feff}')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::app_config::AppConfig,
        core::{MusicPlatform, PlaylistOrigin, Quality, Track},
        storage::{db::Database, music_index_repo::MusicIndexEntry, playlist_repo::PlaylistRepo},
    };

    async fn test_state(dir: &Path) -> (Arc<ConfigManager>, PlaylistRepo, Arc<MusicIndex>) {
        let mut config = AppConfig::default();
        config.paths.download_root = dir.join("music").to_string_lossy().to_string();
        config.paths.download_cache_dir = dir.join("cache").to_string_lossy().to_string();
        config.paths.data_dir = dir.to_string_lossy().to_string();
        config.paths.database_path = dir.join("music.db").to_string_lossy().to_string();
        config.paths.log_dir = dir.join("logs").to_string_lossy().to_string();
        config.paths.source_cache_dir = dir.join("sources").to_string_lossy().to_string();
        let config = Arc::new(ConfigManager::new(dir.join("config.toml"), config));
        let db = Database::connect_memory().await.unwrap();
        let repo = PlaylistRepo::new(db.clone());
        let index = Arc::new(MusicIndex::new(
            crate::storage::music_index_repo::MusicIndexRepo::new(db),
        ));
        (config, repo, index)
    }

    #[tokio::test]
    async fn writes_relative_m3u_and_marks_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (config, repo, index) = test_state(dir.path()).await;
        let root = config.resolved_paths().unwrap().download_root;
        let song = root.join("周杰伦").join("叶惠美").join("晴天.flac");
        std::fs::create_dir_all(song.parent().unwrap()).unwrap();
        std::fs::write(&song, b"x").unwrap();
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        index
            .record(MusicIndexEntry::from_track(
                &track,
                Quality::Lossless,
                &song,
                1,
                "test",
            ))
            .await
            .unwrap();
        let mut playlist = SavedPlaylist::from_detail(&crate::core::Playlist {
            id: "p1".to_string(),
            platform: MusicPlatform::Netease,
            name: "测试歌单".to_string(),
            cover_url: None,
            creator: "me".to_string(),
            description: String::new(),
            track_count: 2,
            tracks: vec![
                track,
                Track::new("2", MusicPlatform::Netease, "未下载", "歌手"),
            ],
        });
        playlist.origin = PlaylistOrigin::Imported;
        repo.upsert(&playlist).await.unwrap();

        let files = PlaylistFiles::new(config.clone(), repo, index);
        let report = files.sync_all().await.unwrap();
        assert_eq!(report.written, 1);
        let path =
            PlaylistFiles::playlist_dir(&config.resolved_paths().unwrap()).join("测试歌单.m3u");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("#EXTM3U"));
        assert!(body.contains("../周杰伦/叶惠美/晴天.flac"));
        assert!(body.contains("# MISSING: 未下载 - 歌手"));
        assert!(!body.contains("未下载 - 歌手\n../"));
    }

    #[tokio::test]
    async fn removes_only_generated_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let (config, repo, index) = test_state(dir.path()).await;
        let playlist_dir = PlaylistFiles::playlist_dir(&config.resolved_paths().unwrap());
        std::fs::create_dir_all(&playlist_dir).unwrap();
        std::fs::write(
            playlist_dir.join("旧歌单.m3u8"),
            format!("#EXTM3U\n{GENERATED_MARKER}\n"),
        )
        .unwrap();
        std::fs::write(playlist_dir.join("用户歌单.m3u"), "#EXTM3U\n").unwrap();
        let files = PlaylistFiles::new(config, repo, index);
        let report = files.sync_all().await.unwrap();
        assert_eq!(report.removed, 1);
        assert!(!playlist_dir.join("旧歌单.m3u8").exists());
        assert!(playlist_dir.join("用户歌单.m3u").exists());
    }
}
