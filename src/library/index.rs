//! In-memory view of the persistent music index.
//!
//! Downloads consult this cache synchronously (the UI also asks for a local
//! path on every request), while SQLite remains the source of truth.  Entries
//! whose file has disappeared are pruned during load and on explicit checks.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

use parking_lot::RwLock;

use crate::{
    core::{DownloadStatus, DownloadTask, Quality, Track},
    error::Result,
    storage::music_index_repo::{MusicIndexEntry, MusicIndexRepo},
};

#[derive(Clone)]
pub struct MusicIndex {
    repo: MusicIndexRepo,
    entries: std::sync::Arc<RwLock<HashMap<String, Vec<MusicIndexEntry>>>>,
}

impl fmt::Debug for MusicIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MusicIndex")
            .field("songs", &self.entries.read().len())
            .finish()
    }
}

impl MusicIndex {
    pub fn new(repo: MusicIndexRepo) -> Self {
        Self {
            repo,
            entries: std::sync::Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn repo(&self) -> &MusicIndexRepo {
        &self.repo
    }

    /// Loads all rows, prunes records whose files no longer exist, and
    /// replaces the cache atomically.
    pub async fn load(&self) -> Result<usize> {
        let rows = self.repo.all().await?;
        let mut map: HashMap<String, Vec<MusicIndexEntry>> = HashMap::new();
        let mut removed = Vec::new();
        for entry in rows {
            if Path::new(&entry.path).is_file() {
                map.entry(entry.song_key.clone()).or_default().push(entry);
            } else {
                removed.push(entry);
            }
        }
        for entry in removed {
            if let Ok(Some(id)) = self.repo.id_for(&entry.song_key, entry.quality).await {
                let _ = self.repo.delete_by_id(id).await;
            }
        }
        let count = map.values().map(Vec::len).sum();
        *self.entries.write() = map;
        Ok(count)
    }

    pub fn count(&self) -> usize {
        self.entries.read().values().map(Vec::len).sum()
    }

    /// 全部索引条目（内存快照）。
    ///
    /// 飞牛音乐兼容层需要在每个请求里按专辑、艺术家分组，因此直接取内存
    /// 快照，避免每次请求都扫一遍数据库。
    pub fn all_entries(&self) -> Vec<MusicIndexEntry> {
        self.entries.read().values().flatten().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Exact quality match, only when the file still exists.
    pub fn find(&self, track: &Track, quality: Quality) -> Option<MusicIndexEntry> {
        let entries = self.entries.read();
        entries
            .get(&track.match_key())?
            .iter()
            .find(|entry| entry.quality == quality && Path::new(&entry.path).is_file())
            .cloned()
    }

    /// Best available quality for a song, used by playback and playlist
    /// "local" badges.  Missing files are removed from the in-memory cache.
    pub fn local_path(&self, track: &Track) -> Option<PathBuf> {
        let mut entries = self.entries.write();
        let list = entries.get_mut(&track.match_key())?;
        list.retain(|entry| Path::new(&entry.path).is_file());
        list.iter()
            .max_by_key(|entry| entry.quality.rank())
            .map(|entry| PathBuf::from(&entry.path))
    }

    /// Looks up an exact quality match and removes a stale row if its file
    /// disappeared after startup.
    pub async fn find_checked(
        &self,
        track: &Track,
        quality: Quality,
    ) -> Result<Option<MusicIndexEntry>> {
        let key = track.match_key();
        let cached = {
            let entries = self.entries.read();
            entries
                .get(&key)
                .and_then(|list| list.iter().find(|entry| entry.quality == quality).cloned())
        };
        let Some(entry) = cached else {
            return Ok(None);
        };
        if Path::new(&entry.path).is_file() {
            return Ok(Some(entry));
        }
        self.remove_entry(&entry).await?;
        Ok(None)
    }

    pub async fn record(&self, entry: MusicIndexEntry) -> Result<()> {
        self.repo.upsert(&entry).await?;
        let mut entries = self.entries.write();
        let list = entries.entry(entry.song_key.clone()).or_default();
        list.retain(|item| item.quality != entry.quality);
        list.push(entry);
        Ok(())
    }

    pub async fn record_task(
        &self,
        task: &DownloadTask,
        path: &Path,
        file_size: u64,
        quality: Quality,
        source: &str,
    ) -> Result<()> {
        let entry = MusicIndexEntry::from_track(&task.track, quality, path, file_size, source);
        self.record(entry).await
    }

    pub async fn remove_entry(&self, target: &MusicIndexEntry) -> Result<()> {
        self.repo
            .delete_by_song_quality(&target.song_key, target.quality)
            .await?;
        let mut entries = self.entries.write();
        if let Some(list) = entries.get_mut(&target.song_key) {
            list.retain(|entry| entry.quality != target.quality);
            if list.is_empty() {
                entries.remove(&target.song_key);
            }
        }
        Ok(())
    }

    pub async fn clear(&self) -> Result<u64> {
        let removed = self.repo.clear().await?;
        self.entries.write().clear();
        Ok(removed)
    }

    /// Scans `root` and replaces the catalog.  The scan itself runs on a
    /// blocking thread; the database transaction is only opened after it
    /// succeeds.
    pub async fn rebuild(&self, root: &Path) -> Result<crate::library::scan::ScanReport> {
        if !root.is_dir() {
            return Err(crate::error::AppError::bad_request(format!(
                "下载根目录不存在：{}",
                root.display()
            )));
        }
        let root = root.to_path_buf();
        let mut report =
            tokio::task::spawn_blocking(move || crate::library::scan::scan_library(&root))
                .await
                .map_err(|error| {
                    crate::error::AppError::internal(format!("扫描音乐目录失败：{error}"))
                })?;

        self.repo.replace_all(&report.entries).await?;
        let mut map: HashMap<String, Vec<MusicIndexEntry>> = HashMap::new();
        for entry in report.entries.drain(..) {
            map.entry(entry.song_key.clone()).or_default().push(entry);
        }
        *self.entries.write() = map;
        report.indexed = self.count();
        Ok(report)
    }

    /// Seeds a first-time catalog from completed tasks (upgrade path).  The
    /// caller decides whether seeding is appropriate; a user-cleared index is
    /// never repopulated automatically.
    pub async fn seed_from_tasks(&self, tasks: &[DownloadTask]) -> Result<usize> {
        let mut count = 0;
        for task in tasks {
            let DownloadStatus::Completed { path, size } = &task.status else {
                continue;
            };
            let path = PathBuf::from(path);
            if !path.is_file() {
                continue;
            }
            if self.find(&task.track, task.quality).is_some() {
                continue;
            }
            let file_size = if *size > 0 {
                *size
            } else {
                std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0)
            };
            let quality = quality_from_path(&path, task.quality);
            self.record_task(task, &path, file_size, quality, "task-migration")
                .await?;
            count += 1;
        }
        Ok(count)
    }
}

/// Best-effort quality inference for legacy completed tasks, which did not
/// persist the actual stream quality.  Lossless extensions keep the requested
/// lossless level; compressed files are never labelled lossless.
pub(crate) fn quality_from_path(path: &Path, requested: Quality) -> Quality {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "flac" | "ape" | "wav" | "aiff" | "aif" | "dsf" | "dff" | "alac" | "wv"
    ) {
        return requested;
    }
    if matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "wma") {
        return if requested == Quality::Standard {
            Quality::Standard
        } else {
            Quality::High
        };
    }
    requested
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{MusicPlatform, Track},
        storage::db::Database,
    };

    #[tokio::test]
    async fn exact_quality_and_best_path() {
        let dir = tempfile::tempdir().unwrap();
        let flac = dir.path().join("晴天.flac");
        let mp3 = dir.path().join("晴天.mp3");
        std::fs::write(&flac, b"flac").unwrap();
        std::fs::write(&mp3, b"mp3").unwrap();
        let db = Database::connect_memory().await.unwrap();
        let index = MusicIndex::new(MusicIndexRepo::new(db));
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        index
            .record(MusicIndexEntry::from_track(
                &track,
                Quality::Lossless,
                &flac,
                4,
                "test",
            ))
            .await
            .unwrap();
        index
            .record(MusicIndexEntry::from_track(
                &track,
                Quality::High,
                &mp3,
                3,
                "test",
            ))
            .await
            .unwrap();
        assert!(index.find(&track, Quality::Lossless).is_some());
        assert!(index.find(&track, Quality::Standard).is_none());
        assert_eq!(index.local_path(&track), Some(flac.clone()));

        std::fs::remove_file(&flac).unwrap();
        assert!(index.find(&track, Quality::Lossless).is_none());
        assert_eq!(index.local_path(&track), Some(mp3));
    }

    #[tokio::test]
    async fn rebuild_replaces_catalog_from_library_files() {
        use crate::download_engine::tag_writer::{silent_wav, write_tags, TrackTags};

        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("歌手").join("专辑").join("歌曲.wav");
        std::fs::create_dir_all(song.parent().unwrap()).unwrap();
        std::fs::write(&song, silent_wav(1, 8_000)).unwrap();
        write_tags(
            &song,
            &TrackTags {
                title: "歌曲".to_string(),
                artist: "歌手".to_string(),
                album: "专辑".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("Playlists")).unwrap();
        std::fs::write(dir.path().join("Playlists").join("x.m3u8"), "#EXTM3U").unwrap();

        let db = Database::connect_memory().await.unwrap();
        let index = MusicIndex::new(MusicIndexRepo::new(db));
        // Add a stale row first; rebuild must replace it with the scan result.
        let stale = dir.path().join("old.flac");
        let old_track = Track::new("2", MusicPlatform::Netease, "旧歌", "旧歌手");
        index
            .record(MusicIndexEntry::from_track(
                &old_track,
                Quality::Lossless,
                &stale,
                3,
                "download",
            ))
            .await
            .unwrap();

        let report = index.rebuild(dir.path()).await.unwrap();
        assert_eq!(report.scanned, 1);
        assert_eq!(report.indexed, 1);
        assert_eq!(index.count(), 1);
        let new_track = Track::new("1", MusicPlatform::Netease, "歌曲", "歌手");
        assert!(index.find(&new_track, Quality::Lossless).is_some());
        assert!(index.find(&old_track, Quality::Lossless).is_none());
    }
}
