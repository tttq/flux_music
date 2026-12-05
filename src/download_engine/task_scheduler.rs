//! Download task orchestration: resolve, download, tag, persist.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use reqwest::Client;
use tokio::{
    fs,
    sync::{broadcast, mpsc, Semaphore},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    config::{app_config::ResolvedPaths, loader::ConfigManager},
    core::{DownloadStatus, DownloadTask, Quality, StreamInfo, TaskStats, Track},
    download_engine::{
        deduplicator::Deduplicator,
        file_downloader::{download, DownloadSpec, ProgressSnapshot, SpeedLimiter},
        path_resolver,
        tag_writer::{write_cover, write_lyric, write_tags, TrackTags},
    },
    error::{AppError, Result},
    playback::PlaybackCache,
    providers::manager::ProviderManager,
    storage::task_repo::{TaskQuery, TaskRepo},
};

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
    dedup: Arc<Deduplicator>,
    semaphore: Arc<Semaphore>,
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
    ) -> Result<Self> {
        let completed = tasks
            .list(&TaskQuery {
                status: Some("completed".to_string()),
                limit: 20_000,
                ..Default::default()
            })
            .await?;
        let dedup = Arc::new(Deduplicator::new());
        dedup.load(&completed);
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
            dedup,
            semaphore: Arc::new(Semaphore::new(permits)),
            cache,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.events.subscribe()
    }

    pub fn task_repo(&self) -> &TaskRepo {
        &self.tasks
    }

    pub fn deduplicator(&self) -> &Arc<Deduplicator> {
        &self.dedup
    }

    /// Returns the existing local file for a song, if any completed download
    /// (or a completed chart entry from another provider) points at one.
    pub fn local_path(&self, track: &Track) -> Option<std::path::PathBuf> {
        self.dedup.local_path(track)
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
            if self.dedup.is_done(track) {
                task.finish(DownloadStatus::Skipped);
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
            self.tasks.update(&task).await?;
            self.spawn_task(task);
            count += 1;
        }
        Ok(count)
    }

    async fn run_task(&self, mut task: DownloadTask, cancel: CancellationToken) {
        let max_attempts = self
            .config
            .snapshot()
            .download
            .max_retries
            .saturating_add(1);
        for attempt in 0..max_attempts {
            task.attempts = attempt + 1;
            let _ = self.tasks.update(&task).await;
            match self.attempt(&mut task, &cancel).await {
                Ok(()) => break,
                Err(AppError::Cancelled) => {
                    if self.paused.lock().contains(&task.id) {
                        task.status = DownloadStatus::Paused;
                        task.error = Some("任务已暂停，可随时继续".to_string());
                    } else {
                        task.finish(DownloadStatus::Cancelled);
                    }
                    let _ = self.tasks.update(&task).await;
                    break;
                }
                Err(error) => {
                    if attempt + 1 >= max_attempts {
                        task.fail(error.user_message());
                        let _ = self.tasks.update(&task).await;
                        break;
                    }
                    task.status = DownloadStatus::Pending;
                    task.error = Some(format!(
                        "第 {} 次尝试失败：{}，准备重试",
                        attempt + 1,
                        error.user_message()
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

    async fn attempt(&self, task: &mut DownloadTask, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        task.status = DownloadStatus::Resolving;
        task.error = None;
        task.started_at = Some(chrono::Local::now());
        self.tasks.update(task).await?;
        self.emit(task);

        let cached = self.cache.ready(&task.track, task.quality);
        let cached_path = cached.as_ref().map(|entry| entry.path.clone());
        let stream = match &cached {
            Some(entry) => StreamInfo::new(
                entry.path.to_string_lossy().to_string(),
                entry.quality,
                format!("播放缓存 · {}", entry.source),
            )
            .with_ext(entry.ext.clone())
            .with_size(entry.size),
            None => {
                self.providers
                    .get_music_url(&task.track, task.quality)
                    .await?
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

        if (config.download.skip_existing && destination.exists())
            || self.dedup.is_done(&task.track)
        {
            task.finish(DownloadStatus::Skipped);
            self.tasks.update(task).await?;
            self.emit(task);
            return Ok(());
        }

        let _permit = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            permit = self.semaphore.acquire() => permit.map_err(|_| AppError::internal("下载队列已关闭"))?,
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
            let size = self.copy_cached(&cached_path, &destination, cancel).await?;
            self.finish_task(task, &destination, destination.path.clone(), size)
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

        let mut spec = DownloadSpec::new(
            &stream.url,
            destination.path.clone(),
            destination.part_path(),
        )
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
        spec.overwrite = !config.download.skip_existing;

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

        let download_result = download(&self.client, &spec, cancel, Some(progress_fn)).await;
        let _ = updater.await;
        let outcome = download_result?;

        self.finish_task(task, &destination, outcome.path, outcome.size)
            .await
    }

    async fn copy_cached(
        &self,
        source: &std::path::Path,
        destination: &path_resolver::Destination,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        if let Some(parent) = destination.path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let part = destination.part_path();
        let _ = fs::remove_file(&part).await;
        let copied = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            copied = fs::copy(source, &part) => copied?,
        };
        if destination.path.exists() {
            let _ = fs::remove_file(&destination.path).await;
        }
        match fs::rename(&part, &destination.path).await {
            Ok(()) => {}
            Err(_) => {
                let _ = fs::copy(&part, &destination.path).await?;
                let _ = fs::remove_file(&part).await;
            }
        }
        Ok(copied)
    }

    async fn finish_task(
        &self,
        task: &mut DownloadTask,
        destination: &path_resolver::Destination,
        path: std::path::PathBuf,
        size: u64,
    ) -> Result<()> {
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
        if let Ok(lyric) = self.providers.get_lyric(&task.track).await {
            if !lyric.text.trim().is_empty() {
                write_lyric(&destination.lyric_path, &lyric.merged_lrc())?;
                tags.lyrics = Some(lyric.merged_lrc());
            }
        }
        if let Ok(Some(pic_url)) = self.providers.get_pic(&task.track).await {
            match self.fetch_small(&pic_url).await {
                Ok(bytes) if !bytes.is_empty() => {
                    write_cover(&destination.cover_path, &bytes)?;
                    tags.cover = Some(bytes);
                }
                _ => {}
            }
        }
        if let Err(error) = write_tags(&path, &tags) {
            tracing::warn!(path = %path.display(), %error, "写入音频标签失败");
        }
        self.dedup.mark_done(&task.track, &path);
        task.finish(DownloadStatus::Completed {
            path: path.to_string_lossy().to_string(),
            size,
        });
        self.tasks.update(task).await?;
        self.emit(task);
        Ok(())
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
        let Some(task) = self.tasks.get(id).await? else {
            return Ok(false);
        };
        if task.status.is_terminal() || matches!(task.status, DownloadStatus::Paused) {
            return Ok(false);
        }
        self.paused.lock().insert(uuid);
        let token = self.cancels.lock().get(&uuid).cloned();
        if let Some(token) = token {
            token.cancel();
        } else {
            let mut task = task;
            task.status = DownloadStatus::Paused;
            task.error = Some("任务已暂停，可随时继续".to_string());
            self.tasks.update(&task).await?;
            self.emit(&task);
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
        if let Some(token) = self.cancels.lock().get(&uuid).cloned() {
            self.paused.lock().remove(&uuid);
            token.cancel();
            return Ok(true);
        }
        if let Some(mut task) = self.tasks.get(id).await? {
            if !task.status.is_terminal() {
                self.paused.lock().remove(&uuid);
                task.finish(DownloadStatus::Cancelled);
                self.tasks.update(&task).await?;
                return Ok(true);
            }
        }
        Ok(false)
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
        self.paused.lock().remove(&task.id);
        self.dedup.mark_pending(&task.track);
        self.tasks.update(&task).await?;
        self.spawn_task(task);
        Ok(true)
    }

    pub async fn stats(&self) -> Result<TaskStats> {
        self.tasks.stats().await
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::app_config::AppConfig,
        core::{LyricInfo, MusicPlatform, StreamInfo},
        providers::{manager::ProviderManager, MusicProvider},
        storage::db::Database,
    };
    use async_trait::async_trait;
    use lofty::file::TaggedFileExt;
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
        config.paths.data_dir = dir.to_string_lossy().to_string();
        config.paths.database_path = dir.join("music.db").to_string_lossy().to_string();
        config.paths.source_cache_dir = dir.join("sources").to_string_lossy().to_string();
        config.paths.log_dir = dir.join("logs").to_string_lossy().to_string();
        config.download.max_retries = 0;
        config.download.skip_existing = true;
        Arc::new(ConfigManager::new(dir.join("config.toml"), config))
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
        )
        .await
        .unwrap();
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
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
        assert!(path.with_extension("lrc").exists());

        let tagged = lofty::read_from_path(&path).unwrap();
        let tag = tagged
            .primary_tag()
            .or_else(|| tagged.first_tag())
            .expect("tag");
        use lofty::tag::Accessor;
        assert_eq!(tag.title().as_deref(), Some("晴天"));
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
        let track = Track::new("3", MusicPlatform::Netease, "缓存歌曲", "歌手");
        cache.put_for_test(&track, Quality::Lossless, "wav", "wy", &body);
        let engine = DownloadEngine::new(config, repo.clone(), manager, Client::new(), cache)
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
        )
        .await
        .unwrap();
        let track = Track::new("2", MusicPlatform::Netease, "搁浅", "周杰伦");
        let tasks = engine
            .enqueue(&[track], EnqueueOptions::new("暂停测试", Quality::Lossless))
            .await
            .unwrap();
        let id = tasks[0].id.to_string();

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
