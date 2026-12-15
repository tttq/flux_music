//! In-memory view of the persistent music index.
//!
//! Downloads consult this cache synchronously (the UI also asks for a local
//! path on every request), while SQLite remains the source of truth. Startup
//! load never stats the library (it may be a slow remote mount); stale entries
//! are filtered on lookup and can be removed explicitly with `prune_missing`.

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

/// 低于这个时长的文件通常是 QQ/网易云未登录时返回的 30 秒试听片段。
/// 但不能把所有短歌都判坏：只有“实际时长明显短于歌曲预期时长”才重下。
pub const SHORT_PREVIEW_SECONDS: u32 = 90;

/// 判断下载/索引里的实际时长是否像试听片段。
///
/// `expected` 来自歌单/平台元数据，`actual` 来自文件本身或索引扫描。
/// 预期时长缺失时，按用户反馈把 90 秒以内视为可疑；预期时长存在
/// 但本身就很短（例如 60 秒的纯音乐）时不误杀。
pub fn looks_like_short_preview(expected: u32, actual: u32) -> bool {
    if actual == 0 || actual >= SHORT_PREVIEW_SECONDS {
        return false;
    }
    if expected == 0 {
        return true;
    }
    expected > actual.saturating_add(30)
}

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

    /// Loads all rows into memory without touching the filesystem.
    ///
    /// 远程挂载上的 `is_file()` 可能非常慢，启动时逐个 stat 会把 Web 首屏
    /// 卡住数分钟；缺失文件由显式的 `prune_missing` 清理，查询路径本身仍会
    /// 用 `is_file()` 过滤过期条目。
    pub async fn load(&self) -> Result<usize> {
        let rows = self.repo.all().await?;
        let mut map: HashMap<String, Vec<MusicIndexEntry>> = HashMap::new();
        for entry in rows {
            map.entry(entry.song_key.clone()).or_default().push(entry);
        }
        let count = map.values().map(Vec::len).sum();
        *self.entries.write() = map;
        Ok(count)
    }

    /// Removes index rows whose files disappeared. This performs one `stat`
    /// per entry and must only run in the background, never on the startup
    /// path, because the music library may live on a slow remote mount.
    pub async fn prune_missing(&self) -> Result<usize> {
        let candidates = self.all_entries();
        let mut removed = 0;
        for entry in candidates {
            if Path::new(&entry.path).is_file() {
                continue;
            }
            if self
                .repo
                .delete_by_song_quality(&entry.song_key, entry.quality)
                .await
                .is_ok()
            {
                removed += 1;
            }
            let mut entries = self.entries.write();
            if let Some(list) = entries.get_mut(&entry.song_key) {
                list.retain(|item| item.quality != entry.quality);
                if list.is_empty() {
                    entries.remove(&entry.song_key);
                }
            }
        }
        Ok(removed)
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

    /// 单个条目查询，避免为了拿一首歌把整个索引克隆一遍。
    pub fn find_entry_where(
        &self,
        predicate: impl Fn(&MusicIndexEntry) -> bool,
    ) -> Option<MusicIndexEntry> {
        let entries = self.entries.read();
        entries
            .values()
            .flatten()
            .find(|entry| predicate(entry))
            .cloned()
    }

    /// 搜索时只克隆当前页命中的条目，同时返回完整命中数。
    ///
    /// 大曲库下如果先把所有条目克隆成 `Vec` 再过滤，单次搜索会产生大量
    /// 无意义的字符串拷贝；官方 App 搜索超时就来自这里。
    pub fn count_and_page_where(
        &self,
        predicate: impl Fn(&MusicIndexEntry) -> bool,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<MusicIndexEntry>) {
        let entries = self.entries.read();
        let mut total = 0usize;
        let mut items = Vec::with_capacity(limit.min(500));
        for entry in entries.values().flatten() {
            if !predicate(entry) {
                continue;
            }
            if total >= offset && items.len() < limit {
                items.push(entry.clone());
            }
            total += 1;
        }
        (total, items)
    }

    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Exact quality match, only when the file still exists.
    pub fn find(&self, track: &Track, quality: Quality) -> Option<MusicIndexEntry> {
        // 先在锁内只复制候选条目，出锁后再做 is_file。远程挂载盘或网盘
        // FUSE 的 stat 可能卡住数秒，锁内 stat 会把搜索、列表、播放全部
        // 卡在同一把读写锁上。
        let candidates = {
            let entries = self.entries.read();
            entries.get(&track.match_key())?.clone()
        };
        candidates
            .into_iter()
            .find(|entry| entry.quality == quality && Path::new(&entry.path).is_file())
    }

    /// Best available quality for a song, used by playback and playlist
    /// "local" badges. Missing files are not returned; stale rows are left
    /// for `find_checked` / a rebuild to clean up.
    pub fn local_path(&self, track: &Track) -> Option<PathBuf> {
        let candidates = {
            let entries = self.entries.read();
            entries.get(&track.match_key())?.clone()
        };
        candidates
            .into_iter()
            .filter(|entry| Path::new(&entry.path).is_file())
            .max_by_key(|entry| entry.quality.rank())
            .map(|entry| PathBuf::from(entry.path))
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
        if looks_like_short_preview(track.duration_secs, entry.duration_secs) {
            // 旧版本可能把 30 秒试听片段登记成“已完成”。删掉索引和文件，
            // 让下载器重新解析音源，否则 find_checked 会一直复用这个坏文件。
            tracing::warn!(
                path = %entry.path,
                actual = entry.duration_secs,
                expected = track.duration_secs,
                "索引中的音频明显短于歌曲时长，按试听片段处理并重新下载"
            );
            self.remove_entry(&entry).await?;
            let path = Path::new(&entry.path);
            if let Err(error) = tokio::fs::remove_file(path).await {
                tracing::warn!(path = %entry.path, %error, "删除过短的旧音频失败");
            }
            return Ok(None);
        }
        if Path::new(&entry.path).is_file() {
            return Ok(Some(entry));
        }
        self.remove_entry(&entry).await?;
        Ok(None)
    }

    /// Any-quality lookup with the same stale row / short preview handling as
    /// `find_checked`. Chart sync uses it to answer "这首歌已经有了吗" without
    /// caring whether the existing copy is FLAC or 320k.
    pub async fn find_any_checked(&self, track: &Track) -> Result<Option<MusicIndexEntry>> {
        let mut candidates = {
            let entries = self.entries.read();
            entries.get(&track.match_key()).cloned().unwrap_or_default()
        };
        candidates.sort_by_key(|entry| std::cmp::Reverse(entry.quality.rank()));
        for entry in candidates {
            if looks_like_short_preview(track.duration_secs, entry.duration_secs) {
                tracing::warn!(
                    path = %entry.path,
                    actual = entry.duration_secs,
                    expected = track.duration_secs,
                    "索引中的音频明显短于歌曲时长，按试听片段处理并重新下载"
                );
                self.remove_entry(&entry).await?;
                if let Err(error) = tokio::fs::remove_file(Path::new(&entry.path)).await {
                    tracing::warn!(path = %entry.path, %error, "删除过短的旧音频失败");
                }
                continue;
            }
            if Path::new(&entry.path).is_file() {
                return Ok(Some(entry));
            }
            self.remove_entry(&entry).await?;
        }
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
        let root_display = root.display().to_string();
        let previous = self.count();
        let root = root.to_path_buf();
        let mut report =
            tokio::task::spawn_blocking(move || crate::library::scan::scan_library(&root))
                .await
                .map_err(|error| {
                    crate::error::AppError::internal(format!("扫描音乐目录失败：{error}"))
                })?;

        // 目录配错、挂载盘掉线或权限失效时，扫描结果会是 0。直接 replace_all
        // 会把原本可用的索引清空，用户随后看到“音乐库 0 首、搜索没结果”。
        // 已有索引时拒绝用 0 条结果覆盖；要清空需显式点“清除索引”。
        if report.entries.is_empty() && previous > 0 {
            return Err(crate::error::AppError::bad_request(format!(
                "目录 {root_display} 没有扫描到音频文件，已保留现有 {previous} 首索引；请检查“设置 → 音乐库”的目录是否正确、fnOS 是否仍授权该目录访问。"
            )));
        }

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
    async fn load_never_stats_library_and_prune_removes_missing() {
        let db = Database::connect_memory().await.unwrap();
        let track = Track::new("2", MusicPlatform::Netease, "不存在的歌", "歌手");
        let missing = std::path::PathBuf::from("/remote/mount/不存在的歌.flac");
        let index = MusicIndex::new(MusicIndexRepo::new(db.clone()));
        index
            .record(MusicIndexEntry::from_track(
                &track,
                Quality::Lossless,
                &missing,
                4,
                "test",
            ))
            .await
            .unwrap();

        // 启动加载只读数据库，不逐个 stat 远程挂载上的文件。
        let loaded = MusicIndex::new(MusicIndexRepo::new(db));
        assert_eq!(loaded.load().await.unwrap(), 1);
        assert_eq!(loaded.count(), 1);
        assert_eq!(loaded.prune_missing().await.unwrap(), 1);
        assert_eq!(loaded.count(), 0);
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

    #[tokio::test]
    async fn rebuild_refuses_to_wipe_index_when_scan_is_empty() {
        let empty = tempfile::tempdir().unwrap();
        let db = Database::connect_memory().await.unwrap();
        let index = MusicIndex::new(MusicIndexRepo::new(db));
        let track = Track::new("1", MusicPlatform::Netease, "还在", "歌手");
        index
            .record(MusicIndexEntry::from_track(
                &track,
                Quality::Lossless,
                &empty.path().join("还在.flac"),
                3,
                "download",
            ))
            .await
            .unwrap();
        assert_eq!(index.count(), 1);

        let error = index.rebuild(empty.path()).await.unwrap_err();
        assert!(error.user_message().contains("已保留现有 1 首索引"));
        assert_eq!(index.count(), 1);
    }

    #[test]
    fn detects_thirty_second_previews_without_rejecting_real_short_tracks() {
        // 典型未登录音源：预期 4 分钟，实际只有 30 秒。
        assert!(looks_like_short_preview(240, 30));
        // 用户反馈的 90 秒阈值。
        assert!(looks_like_short_preview(180, 89));
        // 真实短曲：预期 1 分钟，实际也是 1 分钟。
        assert!(!looks_like_short_preview(60, 60));
        // 预期 95 秒、实际 89 秒，差距不足以判成试听片段。
        assert!(!looks_like_short_preview(95, 89));
        // 时长未知时不误删。
        assert!(!looks_like_short_preview(180, 0));
        // 预期未知但实际很短，按用户要求仍视为可疑。
        assert!(looks_like_short_preview(0, 45));
    }
}
