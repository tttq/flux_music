//! Download task orchestration: resolve, download, tag, persist.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use lofty::file::AudioFile;
use parking_lot::Mutex;
use reqwest::Client;
use tokio::{
    fs,
    io::AsyncWriteExt,
    sync::{broadcast, mpsc, Semaphore},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    config::{app_config::ResolvedPaths, loader::ConfigManager},
    core::{DownloadStatus, DownloadTask, Quality, StreamInfo, TaskStats, Track},
    download_engine::{
        file_downloader::{
            discard_partial, download, DownloadSpec, ProgressSnapshot, SpeedLimiter,
        },
        path_resolver,
        tag_writer::{write_cover, write_lyric, write_tags, TrackTags},
    },
    error::{AppError, Result},
    library::{MusicIndex, PlaylistFiles},
    playback::PlaybackCache,
    providers::manager::ProviderManager,
    storage::task_repo::{TaskQuery, TaskRepo},
};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct TaskEvent {
    pub task_id: String,
    pub batch_id: String,
    pub status: String,
    pub progress: f32,
    pub message: String,
}

impl TaskEvent {
    fn from_task(task: &DownloadTask) -> Self {
        Self {
            task_id: task.id.to_string(),
            batch_id: task.batch_id.clone(),
            status: task.status.key().to_string(),
            progress: task.status.progress_percent(),
            message: task
                .error
                .clone()
                .unwrap_or_else(|| task.status.label().to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnqueueOptions {
    pub playlist_name: String,
    pub quality: Quality,
    pub custom_dir: Option<String>,
    pub start: bool,
}

/// A semaphore whose permit count follows the current settings without a
/// restart. Replacing the semaphore is safe: tasks already downloading keep
/// their old permit, while newly started tasks use the new limit.
struct DynamicSemaphore {
    limit: usize,
    semaphore: Arc<Semaphore>,
}

impl DynamicSemaphore {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            semaphore: Arc::new(Semaphore::new(limit)),
        }
    }

    fn for_limit(&mut self, limit: usize) -> Arc<Semaphore> {
        if self.limit != limit {
            self.limit = limit;
            self.semaphore = Arc::new(Semaphore::new(limit));
        }
        self.semaphore.clone()
    }
}

impl EnqueueOptions {
    pub fn new(playlist_name: impl Into<String>, quality: Quality) -> Self {
        Self {
            playlist_name: playlist_name.into(),
            quality,
            custom_dir: None,
            start: true,
        }
    }
}

#[derive(Clone)]
pub struct DownloadEngine {
    config: Arc<ConfigManager>,
    tasks: TaskRepo,
    providers: Arc<ProviderManager>,
    client: Client,
    cancels: Arc<Mutex<HashMap<Uuid, CancellationToken>>>,
    paused: Arc<Mutex<HashSet<Uuid>>>,
    events: broadcast::Sender<TaskEvent>,
    index: Arc<MusicIndex>,
    playlist_files: Option<Arc<PlaylistFiles>>,
    download_gate: Arc<Mutex<DynamicSemaphore>>,
    resolve_gate: Arc<Mutex<DynamicSemaphore>>,
    /// 限制同时进入 run_task 的任务数。1093 个任务全部一启动就写一次
    /// SQLite、查一次索引、抢解析名额，会让搜索、设置、任务列表全部
    /// 排队。这里只放少量任务进入执行，其余保持 pending。
    start_gate: Arc<Mutex<DynamicSemaphore>>,
    cache: PlaybackCache,
}

impl std::fmt::Debug for DownloadEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadEngine")
            .field("active", &self.cancels.lock().len())
            .finish()
    }
}

impl DownloadEngine {
    pub async fn new(
        config: Arc<ConfigManager>,
        tasks: TaskRepo,
        providers: Arc<ProviderManager>,
        client: Client,
        cache: PlaybackCache,
        index: Arc<MusicIndex>,
        playlist_files: Option<Arc<PlaylistFiles>>,
    ) -> Result<Self> {
        let (events, _) = broadcast::channel(512);
        let permits = config.snapshot().download.max_concurrent.max(1) as usize;
        Ok(Self {
            config,
            tasks,
            providers,
            client,
            cancels: Arc::new(Mutex::new(HashMap::new())),
            paused: Arc::new(Mutex::new(HashSet::new())),
            events,
            index,
            playlist_files,
            download_gate: Arc::new(Mutex::new(DynamicSemaphore::new(permits))),
            resolve_gate: Arc::new(Mutex::new(DynamicSemaphore::new(Self::resolve_permits(
                permits,
            )))),
            start_gate: Arc::new(Mutex::new(DynamicSemaphore::new(Self::start_permits(
                permits,
            )))),
            cache,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.events.subscribe()
    }

    /// Resolution is mostly waiting on remote scripts, so keep a few tracks
    /// in flight to fill the download queue. Each track may start several
    /// sandbox probes, so this is deliberately capped instead of following a
    /// very large download concurrency setting.
    fn resolve_permits(download_permits: usize) -> usize {
        download_permits.clamp(2, 4)
    }

    fn start_permits(download_permits: usize) -> usize {
        download_permits.saturating_mul(3).clamp(6, 64)
    }

    fn gate_for(gate: &Mutex<DynamicSemaphore>, limit: usize) -> Arc<Semaphore> {
        gate.lock().for_limit(limit)
    }

    async fn acquire_resolve(
        &self,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let download_permits = self.config.snapshot().download.max_concurrent.max(1) as usize;
        let gate = Self::gate_for(&self.resolve_gate, Self::resolve_permits(download_permits));
        tokio::select! {
            _ = cancel.cancelled() => Err(AppError::Cancelled),
            permit = gate.acquire_owned() => {
                permit.map_err(|_| AppError::internal("解析队列已关闭"))
            }
        }
    }

    async fn resolve_stream(
        &self,
        task: &DownloadTask,
        excluded_sources: &HashSet<String>,
    ) -> Result<StreamInfo> {
        self.providers
            .get_music_url_excluding(&task.track, task.quality, excluded_sources)
            .await
    }

    /// 拿到解析名额后才把任务标成“解析中”。还没轮到解析的任务保持
    /// “等待中”，否则几百首排队时整个列表看起来都像卡在解析里。
    async fn mark_resolving(&self, task: &mut DownloadTask) -> Result<()> {
        task.status = DownloadStatus::Resolving;
        task.error = None;
        task.started_at = Some(chrono::Local::now());
        if task.target_path.is_none() {
            task.target_path = self.planned_target_path(task);
        }
        self.tasks.update(task).await?;
        self.emit(task);
        Ok(())
    }

    pub fn task_repo(&self) -> &TaskRepo {
        &self.tasks
    }

    pub fn music_index(&self) -> &Arc<MusicIndex> {
        &self.index
    }

    /// Returns the best local file for a song, from the persistent index.
    pub fn local_path(&self, track: &Track) -> Option<std::path::PathBuf> {
        self.index.local_path(track)
    }

    /// 在音源解析完成前，先按任务请求的音质估算目标路径。
    ///
    /// 真实下载时如果发生音质降级或扩展名变化，`attempt` 会用最终路径覆盖。
    /// 这样任务一入队就能在 UI 显示保存位置，不会长期停在“待解析”。
    fn planned_target_path(&self, task: &DownloadTask) -> Option<String> {
        let config = self.config.snapshot();
        let paths = self.config.resolved_paths().ok()?;
        let destination = path_resolver::resolve(
            &config,
            &paths,
            &task.track,
            &task.playlist_name,
            task.quality,
            task.quality.extension(),
            task.custom_dir.as_deref(),
        )
        .ok()?;
        Some(destination.relative)
    }

    pub async fn enqueue(
        &self,
        tracks: &[Track],
        options: EnqueueOptions,
    ) -> Result<Vec<DownloadTask>> {
        if tracks.is_empty() {
            return Err(AppError::bad_request("没有可下载的歌曲"));
        }
        let batch_id = format!(
            "{}-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let mut tasks = Vec::with_capacity(tracks.len());
        for track in tracks {
            let mut task = DownloadTask::new(
                &batch_id,
                options.playlist_name.clone(),
                track.clone(),
                options.quality,
                options.custom_dir.clone(),
            );
            if let Some(entry) = self.index.find_checked(track, options.quality).await? {
                // Exact song + quality already exists.  This is a completed
                // task, not a skipped one: the caller asked for a download and
                // the library already satisfies it.
                task.target_path = Some(entry.path.clone());
                task.source_used = Some("音乐索引".to_string());
                task.total_bytes = Some(entry.file_size);
                task.finish(DownloadStatus::Completed {
                    path: entry.path,
                    size: entry.file_size,
                });
            }
            if task.target_path.is_none() {
                task.target_path = self.planned_target_path(&task);
            }
            tasks.push(task);
        }
        self.tasks.insert_many(&tasks).await?;
        if options.start {
            for task in &tasks {
                if !task.status.is_terminal() {
                    self.spawn_task(task.clone());
                }
            }
        }
        Ok(tasks)
    }

    pub fn spawn_task(&self, task: DownloadTask) {
        if matches!(task.status, DownloadStatus::Paused) {
            return;
        }
        let mut cancels = self.cancels.lock();
        if cancels.contains_key(&task.id) {
            return;
        }
        let token = CancellationToken::new();
        cancels.insert(task.id, token.clone());
        drop(cancels);

        let engine = self.clone();
        tokio::spawn(async move {
            engine.run_task(task, token).await;
        });
    }

    pub fn start_batch(&self, tasks: Vec<DownloadTask>) -> usize {
        let mut count = 0;
        for task in tasks {
            if !task.status.is_terminal() {
                self.spawn_task(task);
                count += 1;
            }
        }
        count
    }

    pub async fn resume_pending(&self) -> Result<usize> {
        let tasks = self.tasks.active().await?;
        let mut count = 0;
        for mut task in tasks {
            if matches!(task.status, DownloadStatus::Paused) {
                continue;
            }
            task.status = DownloadStatus::Pending;
            if task.target_path.is_none() {
                task.target_path = self.planned_target_path(&task);
            }
            self.tasks.update(&task).await?;
            self.spawn_task(task);
            count += 1;
        }
        Ok(count)
    }

    async fn run_task(&self, mut task: DownloadTask, cancel: CancellationToken) {
        let start_gate = Self::gate_for(
            &self.start_gate,
            Self::start_permits(self.config.snapshot().download.max_concurrent.max(1) as usize),
        );
        let _start_permit = tokio::select! {
            _ = cancel.cancelled() => {
                if self.paused.lock().contains(&task.id) {
                    task.status = DownloadStatus::Paused;
                    task.error = Some("任务已暂停，可随时继续".to_string());
                } else {
                    task.finish(DownloadStatus::Cancelled);
                    if let Ok(paths) = self.config.resolved_paths() {
                        cleanup_task_cache(&paths, &task).await;
                    }
                }
                let _ = self.tasks.update(&task).await;
                self.cancels.lock().remove(&task.id);
                self.paused.lock().remove(&task.id);
                let _ = self.events.send(TaskEvent::from_task(&task));
                return;
            }
            permit = start_gate.acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => {
                    task.fail("下载执行队列已关闭");
                    let _ = self.tasks.update(&task).await;
                    self.cancels.lock().remove(&task.id);
                    self.paused.lock().remove(&task.id);
                    return;
                }
            },
        };
        let configured_attempts = self
            .config
            .snapshot()
            .download
            .max_retries
            .saturating_add(1) as usize;
        // Ten-minute timeouts are expensive, but the user explicitly asked to
        // keep trying other sources. Cap the loop by the number of distinct
        // sources so a track cannot retry forever.
        let max_attempts =
            configured_attempts.max(self.providers.download_source_limit(&task.track));
        let mut excluded_sources = HashSet::new();
        for attempt in 0..max_attempts {
            task.attempts = attempt as u32 + 1;
            let _ = self.tasks.update(&task).await;
            match self.attempt(&mut task, &cancel, &excluded_sources).await {
                Ok(()) => break,
                Err(AppError::Cancelled) => {
                    if self.paused.lock().contains(&task.id) {
                        task.status = DownloadStatus::Paused;
                        task.error = Some("任务已暂停，可随时继续".to_string());
                    } else {
                        task.finish(DownloadStatus::Cancelled);
                        if let Ok(paths) = self.config.resolved_paths() {
                            cleanup_task_cache(&paths, &task).await;
                        }
                    }
                    let _ = self.tasks.update(&task).await;
                    break;
                }
                Err(error) => {
                    if let Some(source) = task.source_used.clone() {
                        if source.starts_with("播放缓存") {
                            // The cached file itself failed to copy. Do not
                            // select the same cache entry again.
                            excluded_sources.insert("__cache__".to_string());
                        } else if source != "音乐索引" {
                            // Official endpoints and LX scripts may expose the
                            // same short key (for example "qq"). Namespace
                            // them so a failed LX script does not disable the
                            // official endpoint as well.
                            let key = if source.eq_ignore_ascii_case("qq")
                                || source.eq_ignore_ascii_case("netease")
                            {
                                format!("official:{source}")
                            } else {
                                format!("lx:{source}")
                            };
                            excluded_sources.insert(key);
                        }
                    }
                    let no_source_left = error.user_message().contains("没有可用的音源")
                        || error.user_message().contains("没有可用的 LX 音源");
                    if attempt + 1 >= max_attempts || no_source_left {
                        task.fail(error.user_message());
                        let _ = self.tasks.update(&task).await;
                        break;
                    }
                    task.status = DownloadStatus::Pending;
                    task.error = Some(format!(
                        "第 {} 次尝试失败：{}；已换源，准备重试（{} 个音源已排除）",
                        attempt + 1,
                        error.user_message(),
                        excluded_sources.len()
                    ));
                    let _ = self.tasks.update(&task).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        self.cancels.lock().remove(&task.id);
        self.paused.lock().remove(&task.id);
        let _ = self.events.send(TaskEvent::from_task(&task));
    }

    async fn attempt(
        &self,
        task: &mut DownloadTask,
        cancel: &CancellationToken,
        excluded_sources: &HashSet<String>,
    ) -> Result<()> {
        if cancel.is_cancelled() || self.paused.lock().contains(&task.id) {
            return Err(AppError::Cancelled);
        }
        let previous_source = task.source_used.clone();
        task.error = None;
        if task.target_path.is_none() {
            task.target_path = self.planned_target_path(task);
        }

        // A concurrent task (or a task completed before restart) may already
        // satisfy the request.  Check before spending a provider lookup.
        if let Some(entry) = self.index.find_checked(&task.track, task.quality).await? {
            self.mark_resolving(task).await?;
            self.complete_from_index(task, &entry).await?;
            return Ok(());
        }

        let cached = if excluded_sources.contains("__cache__") {
            None
        } else {
            self.cache.ready(&task.track, task.quality)
        };
        let cached_path = cached.as_ref().map(|entry| entry.path.clone());
        let stream = match &cached {
            Some(entry) => {
                self.mark_resolving(task).await?;
                StreamInfo::new(
                    entry.path.to_string_lossy().to_string(),
                    entry.quality,
                    format!("播放缓存 · {}", entry.source),
                )
                .with_ext(entry.ext.clone())
                .with_size(entry.size)
            }
            None => {
                // 只有真正拿到解析名额才开始“解析中”，排队阶段保持等待，
                // 否则大批量任务会全部显示成同一个卡住的状态。
                let permit = self.acquire_resolve(cancel).await?;
                self.mark_resolving(task).await?;
                let resolved = self.resolve_stream(task, excluded_sources).await;
                drop(permit);
                resolved?
            }
        };
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        task.source_used = Some(stream.source.clone());
        task.total_bytes = stream.size_bytes;

        let config = self.config.snapshot();
        let paths = self.config.resolved_paths()?;
        let destination = path_resolver::resolve(
            &config,
            &paths,
            &task.track,
            &task.playlist_name,
            stream.quality,
            &stream.ext,
            task.custom_dir.as_deref(),
        )?;
        task.target_path = Some(destination.relative.clone());
        self.tasks.update(task).await?;

        // 远程挂载盘（WebDAV / rclone / 网盘 FUSE）通常不支持随机 seek，
        // 甚至不支持 rename/copy_file_range。所有下载、分片合并和标签写入
        // 都先在本机应用数据目录完成，最后再顺序复制到音乐库。
        let staging = staging_path(&paths, task, &destination);
        let part = part_path(&staging);
        if previous_source
            .as_deref()
            .is_some_and(|previous| previous != stream.source)
        {
            // A different source may return different bytes/CDN layout. Never
            // resume a .part file that was produced by the previous source.
            discard_partial(&part).await;
        }

        // The provider may have downgraded the stream.  If that exact quality
        // was already indexed while we were resolving, finish immediately.
        if let Some(entry) = self.index.find_checked(&task.track, stream.quality).await? {
            self.complete_from_index(task, &entry).await?;
            return Ok(());
        }

        if config.download.skip_existing && destination.exists() {
            let size = std::fs::metadata(&destination.path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            let existing_secs = probe_duration(&destination.path).unwrap_or(0);
            if crate::library::index::looks_like_short_preview(
                task.track.duration_secs,
                existing_secs,
            ) {
                tracing::warn!(
                    path = %destination.path.display(),
                    actual = existing_secs,
                    expected = task.track.duration_secs,
                    "已有文件是试听片段，删除后重新下载"
                );
                if let Err(error) = fs::remove_file(&destination.path).await {
                    tracing::warn!(path = %destination.path.display(), %error, "删除过短的已有音频失败");
                }
                if let Err(error) = fs::remove_file(&destination.lyric_path).await {
                    tracing::debug!(path = %destination.lyric_path.display(), %error, "删除试听片段歌词失败");
                }
            } else {
                if let Err(error) = self
                    .index
                    .record_task(
                        task,
                        &destination.path,
                        size,
                        crate::library::index::quality_from_path(&destination.path, stream.quality),
                        "existing-file",
                    )
                    .await
                {
                    tracing::warn!(path = %destination.path.display(), %error, "登记已有音乐索引失败");
                }
                task.finish(DownloadStatus::Completed {
                    path: destination.path.to_string_lossy().to_string(),
                    size,
                });
                self.tasks.update(task).await?;
                self.emit(task);
                if let Some(files) = &self.playlist_files {
                    files.notify_change();
                }
                return Ok(());
            }
        }

        let download_gate = Self::gate_for(
            &self.download_gate,
            config.download.max_concurrent.max(1) as usize,
        );
        let _permit = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            permit = download_gate.acquire_owned() => permit.map_err(|_| AppError::internal("下载队列已关闭"))?,
        };

        if config.download.archive_max_mb > 0 {
            let root = paths.download_root.clone();
            let limit = config.download.archive_max_mb.saturating_mul(1024 * 1024);
            let protected = destination.directory.clone();
            match tokio::task::spawn_blocking(move || {
                crate::download_engine::archive::enforce_capacity(&root, limit, Some(&protected))
            })
            .await
            {
                Ok(Ok(report)) if !report.removed.is_empty() => {
                    tracing::info!(
                        removed = report.removed.len(),
                        freed_bytes = report.freed_bytes,
                        "归档容量保护已清理最旧日期目录"
                    );
                }
                Ok(Err(error)) => tracing::warn!(%error, "归档容量清理失败"),
                Err(error) => tracing::warn!(%error, "归档容量清理任务失败"),
                _ => {}
            }
        }

        if let Some(cached_path) = cached_path {
            task.status = DownloadStatus::Downloading {
                progress: 100.0,
                speed_bps: 0,
                downloaded: stream.size_bytes.unwrap_or(0),
            };
            self.tasks.update(task).await?;
            self.emit(task);
            self.copy_cached(&cached_path, &staging, cancel).await?;
            self.finish_task(task, &destination, &staging, cancel, stream.quality)
                .await?;
            return Ok(());
        }

        task.status = DownloadStatus::Downloading {
            progress: 0.0,
            speed_bps: 0,
            downloaded: 0,
        };
        self.tasks.update(task).await?;
        self.emit(task);

        if let Some(parent) = staging.parent() {
            fs::create_dir_all(parent).await?;
        }
        let mut spec = DownloadSpec::new(&stream.url, staging.clone(), part.clone())
            .with_headers(stream.headers.clone())
            .with_expected_size(stream.size_bytes)
            .with_speed_limit(config.download.max_speed_per_task)
            .with_global_limiter(if config.download.global_speed_limit > 0 {
                Some(Arc::new(SpeedLimiter::new(
                    config.download.global_speed_limit,
                )))
            } else {
                None
            });
        spec.verify_size = config.download.verify_downloads;
        // 暂存文件按任务 ID 唯一命名。重试时允许覆盖上次留下的半成品，
        // 避免旧的 staging 文件被误判为“已存在而跳过下载”。
        spec.overwrite = true;

        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<ProgressSnapshot>();
        let progress_fn: crate::download_engine::file_downloader::ProgressFn =
            Arc::new(move |snapshot| {
                let _ = progress_tx.send(snapshot);
            });

        let updater = {
            let repo = self.tasks.clone();
            let events = self.events.clone();
            let mut progress_task = task.clone();
            tokio::spawn(async move {
                let mut last_write = Instant::now() - Duration::from_secs(1);
                while let Some(snapshot) = progress_rx.recv().await {
                    progress_task.status = DownloadStatus::Downloading {
                        progress: snapshot.percent,
                        speed_bps: snapshot.speed_bps,
                        downloaded: snapshot.downloaded,
                    };
                    if last_write.elapsed() >= Duration::from_millis(900) {
                        let _ = repo.update(&progress_task).await;
                        last_write = Instant::now();
                    }
                    let _ = events.send(TaskEvent::from_task(&progress_task));
                }
            })
        };

        let download_result = tokio::select! {
            _ = cancel.cancelled() => Err(AppError::Cancelled),
            result = tokio::time::timeout(
                DOWNLOAD_TIMEOUT,
                download(&self.client, &spec, cancel, Some(progress_fn)),
            ) => match result {
                Ok(result) => result,
                Err(_) => {
                    discard_partial(&part).await;
                    Err(AppError::download_timeout(
                        "单次下载超过 10 分钟，已丢弃半成品，准备重新解析音源",
                    ))
                }
            },
        };
        let _ = updater.await;
        let outcome = download_result?;

        self.finish_task(task, &destination, &outcome.path, cancel, stream.quality)
            .await
    }

    async fn copy_cached(
        &self,
        source: &Path,
        staging: &Path,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if let Some(parent) = staging.parent() {
            fs::create_dir_all(parent).await?;
        }
        copy_stream(source, staging, cancel).await?;
        Ok(())
    }

    async fn finish_task(
        &self,
        task: &mut DownloadTask,
        destination: &path_resolver::Destination,
        staged: &Path,
        cancel: &CancellationToken,
        actual_quality: Quality,
    ) -> Result<()> {
        if let Some(actual_secs) = probe_duration(staged) {
            if crate::library::index::looks_like_short_preview(
                task.track.duration_secs,
                actual_secs,
            ) {
                let _ = fs::remove_file(staged).await;
                return Err(AppError::provider(format!(
                    "下载到的文件只有 {actual_secs} 秒，明显短于歌曲预期时长，疑似试听片段"
                )));
            }
        }
        task.status = DownloadStatus::WritingTag;
        self.tasks.update(task).await?;
        self.emit(task);

        let mut tags = TrackTags {
            title: task.track.title.clone(),
            artist: task.track.artist.clone(),
            album: task.track.album.clone(),
            album_artist: task.track.artist.clone(),
            track_no: task.track.track_no,
            year: task.track.year.map(|year| year as u32),
            ..Default::default()
        };
        let mut lyric_text = None;
        if let Ok(lyric) = self.providers.get_lyric(&task.track).await {
            if !lyric.text.trim().is_empty() {
                let merged = lyric.merged_lrc();
                tags.lyrics = Some(merged.clone());
                lyric_text = Some(merged);
            }
        }
        let mut cover_bytes = None;
        if let Ok(Some(pic_url)) = self.providers.get_pic(&task.track).await {
            match self.fetch_small(&pic_url).await {
                Ok(bytes) if !bytes.is_empty() => {
                    tags.cover = Some(bytes.clone());
                    cover_bytes = Some(bytes);
                }
                _ => {}
            }
        }
        // 标签写入发生在本机 staging 文件上，不再要求远程挂载盘支持 seek。
        if let Err(error) = write_tags(staged, &tags) {
            tracing::warn!(path = %staged.display(), %error, "写入音频标签失败，仍会保留音频文件");
        }

        let size = self
            .publish_staged(staged, &destination.path, cancel)
            .await?;

        // 歌词和封面都是可选 sidecar。远程盘偶发不支持某种写入语义时，
        // 不能让已经下载完成的音频任务变成失败。
        if let Some(lyric) = lyric_text {
            if let Err(error) = write_lyric(&destination.lyric_path, &lyric) {
                tracing::warn!(path = %destination.lyric_path.display(), %error, "写入歌词失败");
            }
        } else {
            // 同一路径覆盖旧文件时，旧 .lrc 会继续被官方 App 当成新歌的歌词，
            // 表现为“放 A 显示 B 的歌词”。没有新歌词就清掉旧侧车。
            if let Err(error) = fs::remove_file(&destination.lyric_path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(path = %destination.lyric_path.display(), %error, "清理旧歌词文件失败");
                }
            }
        }
        if let Some(bytes) = cover_bytes {
            if let Err(error) = write_cover(&destination.cover_path, &bytes) {
                tracing::warn!(path = %destination.cover_path.display(), %error, "写入封面失败");
            }
        }

        self.index
            .record_task(task, &destination.path, size, actual_quality, "download")
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(path = %destination.path.display(), %error, "写入音乐索引失败");
            });
        let paths = self.config.resolved_paths()?;
        cleanup_task_cache(&paths, task).await;
        task.finish(DownloadStatus::Completed {
            path: destination.path.to_string_lossy().to_string(),
            size,
        });
        self.tasks.update(task).await?;
        self.emit(task);
        if let Some(files) = &self.playlist_files {
            files.notify_change();
        }
        Ok(())
    }

    async fn complete_from_index(
        &self,
        task: &mut DownloadTask,
        entry: &crate::storage::music_index_repo::MusicIndexEntry,
    ) -> Result<()> {
        task.target_path = Some(entry.path.clone());
        task.source_used = Some("音乐索引".to_string());
        task.total_bytes = Some(entry.file_size);
        task.error = None;
        task.finish(DownloadStatus::Completed {
            path: entry.path.clone(),
            size: entry.file_size,
        });
        self.tasks.update(task).await?;
        self.emit(task);
        Ok(())
    }

    /// 将本机暂存的成品发布到音乐库。优先 rename（同一文件系统时是原子
    /// 操作）；跨文件系统或远程盘不支持 rename 时，退化为顺序流式复制，
    /// 避免 std::fs::copy 在 FUSE 上走 copy_file_range 触发 ESPIPE。
    async fn publish_staged(
        &self,
        staged: &Path,
        destination: &Path,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        let size = fs::metadata(staged).await?.len();
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).await?;
        }
        // Try rename first.  On Linux it atomically replaces an existing file;
        // on Windows it fails when the target exists and we fall through to the
        // copy path, which only removes the old file after the new copy is
        // complete.
        match fs::rename(staged, destination).await {
            Ok(()) => return Ok(size),
            Err(error) => {
                tracing::debug!(
                    %error,
                    from = %staged.display(),
                    to = %destination.display(),
                    "暂存文件无法直接 rename，改用流式复制"
                );
            }
        }

        let part = part_path(destination);
        let _ = fs::remove_file(&part).await;
        if let Err(error) = copy_stream(staged, &part, cancel).await {
            let _ = fs::remove_file(&part).await;
            return Err(error);
        }
        if destination.exists() {
            fs::remove_file(destination).await?;
        }
        match fs::rename(&part, destination).await {
            Ok(()) => {}
            Err(_) => {
                if let Err(error) = copy_stream(&part, destination, cancel).await {
                    let _ = fs::remove_file(&part).await;
                    let _ = fs::remove_file(destination).await;
                    return Err(error);
                }
                let _ = fs::remove_file(&part).await;
            }
        }
        let _ = fs::remove_file(staged).await;
        Ok(size)
    }

    async fn fetch_small(&self, url: &str) -> Result<Vec<u8>> {
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(AppError::provider(format!(
                "封面下载失败：HTTP {}",
                response.status()
            )));
        }
        let bytes = response.bytes().await?;
        if bytes.len() > 5 * 1024 * 1024 {
            return Err(AppError::provider("封面图片超过 5MB"));
        }
        Ok(bytes.to_vec())
    }

    fn emit(&self, task: &DownloadTask) {
        let _ = self.events.send(TaskEvent::from_task(task));
    }

    pub async fn pause(&self, id: &str) -> Result<bool> {
        let uuid = Uuid::parse_str(id)
            .map_err(|error| AppError::bad_request(format!("任务 ID 无效：{error}")))?;
        let Some(mut task) = self.tasks.get(id).await? else {
            return Ok(false);
        };
        if task.status.is_terminal() || matches!(task.status, DownloadStatus::Paused) {
            return Ok(false);
        }
        self.paused.lock().insert(uuid);
        // 先落库再取消网络请求：源解析可能耗时较久，若等 CancellationToken
        // 走完整个 attempt 才更新，界面会看起来“点了没反应”。
        task.status = DownloadStatus::Paused;
        task.error = Some("任务已暂停，可随时继续".to_string());
        self.tasks.update(&task).await?;
        self.emit(&task);
        if let Some(token) = self.cancels.lock().get(&uuid).cloned() {
            token.cancel();
        } else {
            self.paused.lock().remove(&uuid);
        }
        Ok(true)
    }

    pub async fn pause_batch(&self, batch_id: &str) -> Result<u64> {
        let tasks = self
            .tasks
            .list(&TaskQuery {
                status: Some("active".to_string()),
                batch_id: Some(batch_id.to_string()),
                limit: 10_000,
                ..Default::default()
            })
            .await?;
        let mut count = 0;
        for task in tasks {
            if self.pause(&task.id.to_string()).await? {
                count += 1;
            }
        }
        Ok(count)
    }

    pub async fn resume(&self, id: &str) -> Result<bool> {
        let uuid = Uuid::parse_str(id)
            .map_err(|error| AppError::bad_request(format!("任务 ID 无效：{error}")))?;
        let Some(mut task) = self.tasks.get(id).await? else {
            return Ok(false);
        };
        if !matches!(task.status, DownloadStatus::Paused) {
            return Ok(false);
        }
        if self.cancels.lock().contains_key(&uuid) {
            for _ in 0..50 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if !self.cancels.lock().contains_key(&uuid) {
                    break;
                }
            }
            if self.cancels.lock().contains_key(&uuid) {
                return Err(AppError::bad_request("任务正在暂停，请稍后再继续"));
            }
        }
        self.paused.lock().remove(&uuid);
        task.status = DownloadStatus::Pending;
        task.error = None;
        task.finished_at = None;
        self.tasks.update(&task).await?;
        self.spawn_task(task);
        Ok(true)
    }

    pub async fn resume_batch(&self, batch_id: &str) -> Result<u64> {
        let tasks = self
            .tasks
            .list(&TaskQuery {
                status: Some("paused".to_string()),
                batch_id: Some(batch_id.to_string()),
                limit: 10_000,
                ..Default::default()
            })
            .await?;
        let mut count = 0;
        for task in tasks {
            if self.resume(&task.id.to_string()).await? {
                count += 1;
            }
        }
        Ok(count)
    }

    pub async fn cancel(&self, id: &str) -> Result<bool> {
        let uuid = Uuid::parse_str(id)
            .map_err(|error| AppError::bad_request(format!("任务 ID 无效：{error}")))?;
        let Some(mut task) = self.tasks.get(id).await? else {
            return Ok(false);
        };
        if task.status.is_terminal() {
            return Ok(false);
        }
        self.paused.lock().remove(&uuid);
        // 与 pause 同理：取消请求先立刻反映到任务状态，再让后台 attempt
        // 在 CancellationToken 上收尾，避免按钮长时间无反馈。
        task.finish(DownloadStatus::Cancelled);
        self.tasks.update(&task).await?;
        self.emit(&task);
        if let Some(token) = self.cancels.lock().get(&uuid).cloned() {
            token.cancel();
        }
        Ok(true)
    }

    pub async fn cancel_batch(&self, batch_id: &str) -> Result<u64> {
        let tasks = self
            .tasks
            .list(&TaskQuery {
                status: Some("active".to_string()),
                batch_id: Some(batch_id.to_string()),
                limit: 10_000,
                ..Default::default()
            })
            .await?;
        let mut count = 0;
        for task in tasks {
            if self.cancel(&task.id.to_string()).await? {
                count += 1;
            }
        }
        Ok(count)
    }

    pub async fn retry(&self, id: &str) -> Result<bool> {
        let Some(mut task) = self.tasks.get(id).await? else {
            return Ok(false);
        };
        if matches!(
            task.status,
            DownloadStatus::Completed { .. } | DownloadStatus::Skipped
        ) {
            return Err(AppError::bad_request("已完成的任务不能重试"));
        }
        task.status = DownloadStatus::Pending;
        task.attempts = 0;
        task.error = None;
        task.finished_at = None;
        if task.target_path.is_none() {
            task.target_path = self.planned_target_path(&task);
        }
        self.paused.lock().remove(&task.id);
        self.tasks.update(&task).await?;
        self.spawn_task(task);
        Ok(true)
    }

    /// Requeues every task whose last attempt failed. This is the task-page
    /// "retry all failed" action; individual failures keep their own retry.
    pub async fn retry_failed(&self) -> Result<u64> {
        let mut count = 0;
        // The repository caps one page at 1000 rows. Re-query after each page
        // because retried rows leave the failed state, so paging with an offset
        // would skip entries.
        for _ in 0..100 {
            let tasks = self
                .tasks
                .list(&TaskQuery {
                    status: Some("failed".to_string()),
                    limit: 1_000,
                    ..Default::default()
                })
                .await?;
            if tasks.is_empty() {
                break;
            }
            let page_len = tasks.len();
            for task in tasks {
                match self.retry(&task.id.to_string()).await {
                    Ok(true) => count += 1,
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(task_id = %task.id, %error, "批量重试失败任务时跳过一项");
                    }
                }
            }
            if page_len < 1_000 {
                break;
            }
        }
        Ok(count)
    }

    /// Deletes task records selected in the UI. Active jobs are cancelled
    /// first so their workers stop writing progress for a row that no longer
    /// exists. Files already downloaded are intentionally preserved.
    pub async fn delete_tasks(&self, ids: &[String]) -> Result<u64> {
        let mut seen = HashSet::new();
        let mut deleted = 0;
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            let Ok(uuid) = Uuid::parse_str(id) else {
                continue;
            };
            let Some(task) = self.tasks.get(id).await? else {
                continue;
            };
            if !task.status.is_terminal() {
                let _ = self.cancel(id).await;
            }
            self.paused.lock().remove(&uuid);
            // Even if the database write above failed, the worker must not keep
            // running after its task row has been deleted.
            if let Some(token) = self.cancels.lock().remove(&uuid) {
                token.cancel();
            }
            if task.status.is_terminal() {
                if let Ok(paths) = self.config.resolved_paths() {
                    // Remove only this task's staging/partial files. Completed
                    // audio in the library is never touched.
                    cleanup_task_cache(&paths, &task).await;
                }
            }
            deleted += self.tasks.delete(id).await?;
        }
        Ok(deleted)
    }

    pub async fn stats(&self) -> Result<TaskStats> {
        self.tasks.stats().await
    }

    /// Removes every task in a terminal status. Files in the music library are
    /// never deleted; failed tasks also lose their stored error and partial
    /// staging data.
    pub async fn delete_terminal(&self, status: &str) -> Result<u64> {
        if !matches!(status, "completed" | "failed" | "skipped" | "cancelled") {
            return Err(AppError::bad_request("只能删除已结束的任务"));
        }
        let mut deleted = 0;
        for _ in 0..100 {
            let tasks = self
                .tasks
                .list(&TaskQuery {
                    status: Some(status.to_string()),
                    limit: 1_000,
                    ..Default::default()
                })
                .await?;
            if tasks.is_empty() {
                break;
            }
            let page_len = tasks.len();
            let ids = tasks
                .iter()
                .map(|task| task.id.to_string())
                .collect::<Vec<_>>();
            deleted += self.delete_tasks(&ids).await?;
            if page_len < 1_000 {
                break;
            }
        }
        Ok(deleted)
    }

    pub async fn clear_finished(&self) -> Result<u64> {
        self.tasks.clear_finished().await
    }

    pub fn paths(&self) -> Result<ResolvedPaths> {
        self.config.resolved_paths()
    }

    pub fn config(&self) -> Arc<ConfigManager> {
        self.config.clone()
    }
}

/// 读取实际音频时长。下载完成后用它识别 30 秒试听片段；读不出来时
/// 返回 `None`，交给原有的文件大小/索引逻辑，不误杀正常文件。
fn probe_duration(path: &Path) -> Option<u32> {
    let tagged = lofty::read_from_path(path).ok()?;
    let duration = tagged.properties().duration();
    if duration.is_zero() {
        None
    } else {
        Some(duration.as_secs().min(u64::from(u32::MAX)) as u32)
    }
}

/// Per-task cache directory.  A completed song is published and then only its
/// own directory is removed; another concurrent download keeps its own path.
fn task_cache_dir(paths: &ResolvedPaths, task: &DownloadTask) -> PathBuf {
    paths.download_cache_dir.join(task.id.to_string())
}

/// 本机暂存文件。按任务 ID 分目录，确保同一任务重试时仍可续传，且不同
/// 并发任务不会互相覆盖。
fn staging_path(
    paths: &ResolvedPaths,
    task: &DownloadTask,
    destination: &path_resolver::Destination,
) -> PathBuf {
    let ext = destination
        .path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("audio")
        .chars()
        .filter(|value| value.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>();
    let ext = if ext.is_empty() {
        "audio".to_string()
    } else {
        ext
    };
    task_cache_dir(paths, task).join(format!("audio.{ext}"))
}

async fn cleanup_task_cache(paths: &ResolvedPaths, task: &DownloadTask) {
    let dir = task_cache_dir(paths, task);
    if dir.is_dir() {
        if let Err(error) = fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), %error, "清理单曲下载缓存失败");
        }
    }
}

fn part_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());
    path.with_file_name(format!(".{name}.part"))
}

/// 顺序复制，不使用 seek 或 copy_file_range。远程挂载盘（rclone/WebDAV）
/// 在未开启 VFS 写缓存时会对 seek/copy_file_range 返回 ESPIPE。
async fn copy_stream(source: &Path, destination: &Path, cancel: &CancellationToken) -> Result<u64> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).await?;
    }
    let _ = fs::remove_file(destination).await;
    let mut input = fs::File::open(source).await?;
    let mut output = fs::File::create(destination).await?;
    let copied = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        copied = tokio::io::copy(&mut input, &mut output) => copied?,
    };
    output.flush().await?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::app_config::AppConfig,
        core::{LyricInfo, MusicPlatform, StreamInfo},
        library::MusicIndex,
        providers::{manager::ProviderManager, MusicProvider},
        storage::db::Database,
        storage::music_index_repo::MusicIndexRepo,
    };
    use async_trait::async_trait;
    use lofty::file::TaggedFileExt;
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn test_index() -> Arc<MusicIndex> {
        let db = Database::connect_memory().await.unwrap();
        Arc::new(MusicIndex::new(MusicIndexRepo::new(db)))
    }

    #[test]
    fn concurrency_limit_change_rebuilds_the_gate() {
        let mut gate = DynamicSemaphore::new(4);
        let four = gate.for_limit(4);
        assert_eq!(four.available_permits(), 4);

        let eight = gate.for_limit(8);
        assert_eq!(eight.available_permits(), 8);
        assert!(!Arc::ptr_eq(&four, &eight));
    }

    #[test]
    fn download_timeout_is_ten_minutes() {
        assert_eq!(DOWNLOAD_TIMEOUT, Duration::from_secs(10 * 60));
        assert_eq!(
            AppError::download_timeout("超时").user_message(),
            "下载超时：超时"
        );
    }

    #[derive(Debug, Clone)]
    struct MockProvider {
        base_url: String,
        body: Vec<u8>,
    }

    #[async_trait]
    impl MusicProvider for MockProvider {
        fn name(&self) -> &str {
            "mock"
        }
        fn platform(&self) -> MusicPlatform {
            MusicPlatform::Netease
        }
        async fn search(
            &self,
            _keyword: &str,
            _page: u32,
            _limit: u32,
            _cookie: Option<&str>,
        ) -> Result<Vec<Track>> {
            Ok(Vec::new())
        }
        async fn get_music_url(
            &self,
            _track: &Track,
            quality: Quality,
            _cookie: Option<&str>,
        ) -> Result<StreamInfo> {
            Ok(
                StreamInfo::new(format!("{}/file.wav", self.base_url), quality, "mock")
                    .with_ext("wav")
                    .with_size(self.body.len() as u64),
            )
        }
        async fn get_lyric(&self, _track: &Track, _cookie: Option<&str>) -> Result<LyricInfo> {
            Ok(LyricInfo {
                text: "[00:00]测试歌词".to_string(),
                translated: None,
            })
        }
        async fn get_pic(&self, _track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
            Ok(None)
        }
        async fn playlist_detail(
            &self,
            _id: &str,
            _cookie: Option<&str>,
        ) -> Result<crate::core::Playlist> {
            Err(AppError::provider("no"))
        }
    }

    async fn spawn_server(body: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 2048];
                    let _ = socket.read(&mut buffer).await;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    async fn spawn_slow_server(body: Vec<u8>, chunk: usize, delay: Duration) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 2048];
                    let _ = socket.read(&mut buffer).await;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if socket.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    for piece in body.chunks(chunk.max(1)) {
                        if socket.write_all(piece).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(delay).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn temp_config(dir: &std::path::Path) -> Arc<ConfigManager> {
        let mut config = AppConfig::default();
        config.paths.download_root = dir.join("downloads").to_string_lossy().to_string();
        config.paths.temp_dir = dir.join("downloads/.temp").to_string_lossy().to_string();
        config.paths.download_cache_dir = dir.join("download-cache").to_string_lossy().to_string();
        config.paths.data_dir = dir.to_string_lossy().to_string();
        config.paths.database_path = dir.join("music.db").to_string_lossy().to_string();
        config.paths.source_cache_dir = dir.join("sources").to_string_lossy().to_string();
        config.paths.log_dir = dir.join("logs").to_string_lossy().to_string();
        config.download.max_retries = 0;
        config.download.skip_existing = true;
        Arc::new(ConfigManager::new(dir.join("config.toml"), config))
    }

    #[tokio::test]
    async fn deleting_terminal_tasks_keeps_completed_audio_and_clears_failed_cache() {
        let dir = tempfile::tempdir().unwrap();
        let config = temp_config(dir.path());
        let paths = config.resolved_paths().unwrap();
        let repo = TaskRepo::new(Database::connect_memory().await.unwrap());
        let engine = DownloadEngine::new(
            config,
            repo.clone(),
            Arc::new(ProviderManager::new(vec![], None, Duration::ZERO)),
            Client::new(),
            PlaybackCache::new(dir.path().join("cache")),
            test_index().await,
            None,
        )
        .await
        .unwrap();

        let completed_file = dir.path().join("downloads/keep.wav");
        std::fs::create_dir_all(completed_file.parent().unwrap()).unwrap();
        std::fs::write(&completed_file, b"published audio").unwrap();
        let mut completed = DownloadTask::new(
            "batch",
            "已完成歌单",
            Track::new("1", MusicPlatform::Netease, "保留文件", "歌手"),
            Quality::Lossless,
            None,
        );
        completed.finish(DownloadStatus::Completed {
            path: completed_file.to_string_lossy().to_string(),
            size: 15,
        });
        repo.insert(&completed).await.unwrap();

        let mut failed = DownloadTask::new(
            "batch",
            "失败歌单",
            Track::new("2", MusicPlatform::Netease, "失败歌曲", "歌手"),
            Quality::Lossless,
            None,
        );
        failed.fail("下载超时：单次下载超过 10 分钟");
        repo.insert(&failed).await.unwrap();

        let failed_cache = paths.download_cache_dir.join(failed.id.to_string());
        let part = failed_cache.join(".audio.mp3.part");
        let segments = failed_cache.join(".audio.mp3.part.segments");
        std::fs::create_dir_all(&segments).unwrap();
        std::fs::write(&part, b"partial").unwrap();
        std::fs::write(segments.join("seg-000"), b"segment").unwrap();

        assert_eq!(engine.delete_terminal("failed").await.unwrap(), 1);
        assert!(repo.get(&failed.id.to_string()).await.unwrap().is_none());
        assert!(
            !failed_cache.exists(),
            "failed task cache should be removed"
        );
        assert!(
            repo.get(&completed.id.to_string()).await.unwrap().is_some(),
            "completed task must not be deleted by the failed cleanup"
        );

        assert_eq!(engine.delete_terminal("completed").await.unwrap(), 1);
        assert!(repo.get(&completed.id.to_string()).await.unwrap().is_none());
        assert!(completed_file.exists(), "completed audio must be kept");
        assert!(engine.delete_terminal("pending").await.is_err());
    }

    #[tokio::test]
    async fn downloads_tags_and_writes_lyrics() {
        let body = crate::download_engine::tag_writer::silent_wav(1, 8000);
        let base = spawn_server(body.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let config = temp_config(dir.path());
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let provider = Arc::new(MockProvider {
            base_url: base,
            body,
        });
        let manager = Arc::new(ProviderManager::new(vec![provider], None, Duration::ZERO));
        let engine = DownloadEngine::new(
            config,
            repo.clone(),
            manager,
            Client::new(),
            PlaybackCache::new(dir.path().join("cache")),
            test_index().await,
            None,
        )
        .await
        .unwrap();
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦").with_duration(1);
        let tasks = engine
            .enqueue(&[track], EnqueueOptions::new("测试歌单", Quality::Lossless))
            .await
            .unwrap();
        assert_eq!(tasks.len(), 1);

        let mut completed = None;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let task = repo.get(&tasks[0].id.to_string()).await.unwrap().unwrap();
            if task.status.is_terminal() {
                completed = Some(task);
                break;
            }
        }
        let task = completed.expect("download should finish");
        assert!(
            matches!(task.status, DownloadStatus::Completed { .. }),
            "{:?}",
            task.status
        );
        let path = match &task.status {
            DownloadStatus::Completed { path, .. } => PathBuf::from(path),
            _ => unreachable!(),
        };
        assert!(path.exists());
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "晴天.wav");
        assert!(path.with_extension("lrc").exists());

        let tagged = lofty::read_from_path(&path).unwrap();
        let tag = tagged
            .primary_tag()
            .or_else(|| tagged.first_tag())
            .expect("tag");
        use lofty::tag::Accessor;
        assert_eq!(tag.title().as_deref(), Some("晴天"));

        let cache_root = dir.path().join("download-cache");
        if cache_root.is_dir() {
            assert_eq!(
                std::fs::read_dir(&cache_root).unwrap().count(),
                0,
                "single-song cache should be removed after publishing"
            );
        }

        let again = engine
            .enqueue(
                &[Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦").with_duration(1)],
                EnqueueOptions::new("另一个歌单", Quality::Lossless),
            )
            .await
            .unwrap();
        assert!(matches!(again[0].status, DownloadStatus::Completed { .. }));
        assert_eq!(again[0].source_used.as_deref(), Some("音乐索引"));
    }

    #[tokio::test]
    async fn publishes_across_filesystems_without_rename() {
        // Use a separate filesystem for the library when available. This forces
        // publish_staged() down the streaming-copy path instead of rename().
        let shm = std::path::Path::new("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let Ok(remote) = tempfile::Builder::new()
            .prefix("flux-remote-")
            .tempdir_in(shm)
        else {
            return;
        };
        let local = tempfile::tempdir().unwrap();
        let body = crate::download_engine::tag_writer::silent_wav(1, 8000);
        let base = spawn_server(body.clone()).await;

        let mut app = AppConfig::default();
        app.paths.download_root = remote.path().join("music").to_string_lossy().to_string();
        app.paths.temp_dir = local.path().join("data/temp").to_string_lossy().to_string();
        app.paths.download_cache_dir = local
            .path()
            .join("data/download-cache")
            .to_string_lossy()
            .to_string();
        app.paths.data_dir = local.path().join("data").to_string_lossy().to_string();
        app.paths.database_path = local
            .path()
            .join("data/music.db")
            .to_string_lossy()
            .to_string();
        app.paths.source_cache_dir = local
            .path()
            .join("data/sources")
            .to_string_lossy()
            .to_string();
        app.paths.log_dir = local.path().join("data/logs").to_string_lossy().to_string();
        app.download.max_retries = 0;
        let config = Arc::new(ConfigManager::new(local.path().join("config.toml"), app));
        let repo = TaskRepo::new(Database::connect_memory().await.unwrap());
        let provider = Arc::new(MockProvider {
            base_url: base,
            body,
        });
        let manager = Arc::new(ProviderManager::new(vec![provider], None, Duration::ZERO));
        let engine = DownloadEngine::new(
            config,
            repo.clone(),
            manager,
            Client::new(),
            PlaybackCache::new(local.path().join("cache")),
            test_index().await,
            None,
        )
        .await
        .unwrap();
        let track = Track::new("4", MusicPlatform::Netease, "跨盘歌曲", "歌手").with_duration(1);
        let tasks = engine
            .enqueue(&[track], EnqueueOptions::new("跨盘测试", Quality::Lossless))
            .await
            .unwrap();
        assert_eq!(tasks.len(), 1);

        let mut completed = None;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let task = repo.get(&tasks[0].id.to_string()).await.unwrap().unwrap();
            if task.status.is_terminal() {
                completed = Some(task);
                break;
            }
        }
        let task = completed.expect("cross-filesystem download should finish");
        assert!(
            matches!(task.status, DownloadStatus::Completed { .. }),
            "{:?}",
            task.status
        );
        let path = match &task.status {
            DownloadStatus::Completed { path, .. } => PathBuf::from(path),
            _ => unreachable!(),
        };
        assert!(path.starts_with(remote.path()));
        assert!(path.exists());
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "跨盘歌曲.wav");
        let staging = local.path().join("data/download-cache");
        if staging.is_dir() {
            assert_eq!(
                std::fs::read_dir(&staging).unwrap().count(),
                0,
                "per-task cache directory should be removed after publish"
            );
        }
    }

    #[tokio::test]
    async fn reuses_completed_playback_cache() {
        let body = crate::download_engine::tag_writer::silent_wav(1, 8000);
        let dir = tempfile::tempdir().unwrap();
        let config = temp_config(dir.path());
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let provider = Arc::new(MockProvider {
            // An unreachable URL proves that resolution must have come from cache.
            base_url: "http://127.0.0.1:1".to_string(),
            body: body.clone(),
        });
        let manager = Arc::new(ProviderManager::new(vec![provider], None, Duration::ZERO));
        let cache = PlaybackCache::new(dir.path().join("cache"));
        let track = Track::new("3", MusicPlatform::Netease, "缓存歌曲", "歌手").with_duration(1);
        cache.put_for_test(&track, Quality::Lossless, "wav", "wy", &body);
        let engine = DownloadEngine::new(
            config,
            repo.clone(),
            manager,
            Client::new(),
            cache,
            test_index().await,
            None,
        )
        .await
        .unwrap();
        let tasks = engine
            .enqueue(&[track], EnqueueOptions::new("缓存测试", Quality::Lossless))
            .await
            .unwrap();

        let mut completed = None;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let task = repo.get(&tasks[0].id.to_string()).await.unwrap().unwrap();
            if task.status.is_terminal() {
                completed = Some(task);
                break;
            }
        }
        let task = completed.expect("cached download should finish");
        assert!(
            matches!(task.status, DownloadStatus::Completed { .. }),
            "{:?}",
            task.status
        );
        assert!(task
            .source_used
            .as_deref()
            .is_some_and(|source| source.contains("播放缓存")));
    }

    #[tokio::test]
    async fn pause_and_resume_task() {
        let body = crate::download_engine::tag_writer::silent_wav(2, 8000);
        let base = spawn_slow_server(body.clone(), 256, Duration::from_millis(40)).await;
        let dir = tempfile::tempdir().unwrap();
        let config = temp_config(dir.path());
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let provider = Arc::new(MockProvider {
            base_url: base,
            body,
        });
        let manager = Arc::new(ProviderManager::new(vec![provider], None, Duration::ZERO));
        let engine = DownloadEngine::new(
            config,
            repo.clone(),
            manager,
            Client::new(),
            PlaybackCache::new(dir.path().join("cache")),
            test_index().await,
            None,
        )
        .await
        .unwrap();
        let track = Track::new("2", MusicPlatform::Netease, "搁浅", "周杰伦").with_duration(2);
        let tasks = engine
            .enqueue(&[track], EnqueueOptions::new("暂停测试", Quality::Lossless))
            .await
            .unwrap();
        let id = tasks[0].id.to_string();
        assert!(
            tasks[0]
                .target_path
                .as_deref()
                .is_some_and(|path| path.ends_with("搁浅.flac")),
            "path should be planned before stream resolution: {:?}",
            tasks[0].target_path
        );

        let mut started = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let task = repo.get(&id).await.unwrap().unwrap();
            if matches!(
                task.status,
                DownloadStatus::Downloading { .. } | DownloadStatus::Resolving
            ) {
                started = true;
                break;
            }
        }
        assert!(started, "task should start");

        assert!(engine.pause(&id).await.unwrap());
        let mut paused = false;
        for _ in 0..150 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let task = repo.get(&id).await.unwrap().unwrap();
            if matches!(task.status, DownloadStatus::Paused) {
                paused = true;
                break;
            }
        }
        assert!(paused, "task should be paused");

        assert!(engine.resume(&id).await.unwrap());
        let mut resumed = None;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let task = repo.get(&id).await.unwrap().unwrap();
            if task.status.is_terminal() {
                resumed = Some(task);
                break;
            }
        }
        let task = resumed.expect("resumed task should finish");
        assert!(
            matches!(task.status, DownloadStatus::Completed { .. }),
            "{:?}",
            task.status
        );
    }
}
