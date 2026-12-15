//! Official chart auto-sync.
//!
//! QQ Music rotates its charts at its own pace: daily charts are published
//! sometime between midnight and midday (the exact minute is not announced and
//! differs per chart), weekly charts follow their own weekday. A fixed cron
//! therefore either runs before the rotation or re-downloads the same songs.
//!
//! This worker polls the official `GetAll` catalog — a few hundred KB — and
//! only when a chart's published `period` changes does it re-snapshot the
//! chart and enqueue the new songs. Songs that are missing for any reason
//! (VIP failure, network error, source exhaustion) are re-queued with an
//! exponential backoff until the whole chart is on disk.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Local};
use parking_lot::Mutex;

use crate::{
    core::{
        is_qq_toplist, ChartMeta, MusicPlatform, PlaylistOrigin, Quality, SavedPlaylist, Track,
    },
    download_engine::{DownloadEngine, EnqueueOptions},
    error::Result,
    library::MusicIndex,
    playlists::PlaylistService,
    providers::manager::ProviderManager,
    storage::{ChartSyncRepo, ChartSyncState, TaskQuery, TaskRepo},
};

/// How often the catalog is polled. One request returns every chart's current
/// issue, so ten minutes costs ~16 MB per day and keeps the lag after an
/// official rotation short.
const CATALOG_INTERVAL: Duration = Duration::from_secs(10 * 60);
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
/// Retry delays: 5 min, 10 min, 20 min ... capped at 6 h, forever.
const RETRY_BASE_MINUTES: i64 = 5;
const RETRY_MAX_MINUTES: i64 = 6 * 60;

#[derive(Debug, Clone, Default)]
pub struct ChartTickReport {
    pub checked: u32,
    pub refreshed: u32,
    pub enqueued: u32,
    pub retried: u32,
    pub waiting: u32,
    pub completed: u32,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone)]
struct RetryState {
    attempts: u32,
    next_at: DateTime<Local>,
}

/// Runs in the background next to the download engine.
pub struct ChartSyncService {
    providers: Arc<ProviderManager>,
    playlists: Arc<PlaylistService>,
    engine: Arc<DownloadEngine>,
    index: Arc<MusicIndex>,
    tasks: Arc<TaskRepo>,
    state: ChartSyncRepo,
    retries: Mutex<HashMap<String, RetryState>>,
    catalog: Mutex<Vec<ChartMeta>>,
}

impl std::fmt::Debug for ChartSyncService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChartSyncService").finish()
    }
}

impl ChartSyncService {
    pub fn new(
        providers: Arc<ProviderManager>,
        playlists: Arc<PlaylistService>,
        engine: Arc<DownloadEngine>,
        index: Arc<MusicIndex>,
        tasks: Arc<TaskRepo>,
        state: ChartSyncRepo,
    ) -> Self {
        Self {
            providers,
            playlists,
            engine,
            index,
            tasks,
            state,
            retries: Mutex::new(HashMap::new()),
            catalog: Mutex::new(Vec::new()),
        }
    }

    /// Latest catalog seen by the worker. The playlists page uses it to show
    /// "which charts exist / which issue is current" without its own request.
    pub fn cached_catalog(&self) -> Vec<ChartMeta> {
        self.catalog.lock().clone()
    }

    /// Spawns the polling loop. The first pass runs shortly after start so a
    /// restart immediately fills anything that failed while the app was off.
    pub fn spawn(self: Arc<Self>) {
        tokio::spawn(async move {
            tokio::time::sleep(FIRST_CHECK_DELAY).await;
            loop {
                match self.tick().await {
                    Ok(report) => {
                        if report.refreshed > 0
                            || report.enqueued > 0
                            || report.retried > 0
                            || !report.errors.is_empty()
                        {
                            tracing::info!(
                                checked = report.checked,
                                refreshed = report.refreshed,
                                enqueued = report.enqueued,
                                retried = report.retried,
                                waiting = report.waiting,
                                errors = report.errors.len(),
                                "QQ 榜单自动同步"
                            );
                        }
                        for error in &report.errors {
                            tracing::warn!(%error, "QQ 榜单自动同步失败项");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "QQ 榜单目录读取失败，稍后重试");
                    }
                }
                tokio::time::sleep(CATALOG_INTERVAL).await;
            }
        });
    }

    /// One polling pass over every QQ chart that exists in the local library.
    pub async fn tick(&self) -> Result<ChartTickReport> {
        // 默认的四张榜单由这里兜底创建，避免后台预热失败后同步器无榜单可同步。
        if let Err(error) = self.playlists.ensure_default_charts().await {
            tracing::warn!(%error, "确保默认 QQ 榜单存在失败");
        }
        let catalog = self.providers.chart_catalog(MusicPlatform::QQMusic).await?;
        if catalog.is_empty() {
            return Ok(ChartTickReport::default());
        }
        *self.catalog.lock() = catalog.clone();
        let by_id: HashMap<String, ChartMeta> = catalog
            .into_iter()
            .map(|meta| (meta.id.clone(), meta))
            .collect();
        let local = self
            .playlists
            .list(PlaylistOrigin::Imported, Some(MusicPlatform::QQMusic), 500)
            .await?;
        let mut report = ChartTickReport::default();
        for playlist in local
            .into_iter()
            .filter(|item| is_qq_toplist(&item.remote_id))
        {
            let Some(meta) = by_id.get(&playlist.remote_id).cloned() else {
                continue;
            };
            report.checked += 1;
            if let Err(error) = self.sync_one(playlist, &meta, &mut report).await {
                report
                    .errors
                    .push(format!("{}：{}", meta.title, error.user_message()));
            }
        }
        Ok(report)
    }

    async fn sync_one(
        &self,
        playlist: SavedPlaylist,
        meta: &ChartMeta,
        report: &mut ChartTickReport,
    ) -> Result<()> {
        let mut state = self
            .state
            .get(MusicPlatform::QQMusic, &meta.id)
            .await?
            .unwrap_or_else(|| ChartSyncState::new(MusicPlatform::QQMusic, &meta.id));
        state.title = meta.title.clone();
        state.last_checked_at = Some(Local::now());
        let issue = meta.issue_key();
        let issue_changed = state.period != issue || playlist.tracks.is_empty();
        let mut current = playlist;
        if issue_changed {
            match self.playlists.refresh_default_chart(&meta.id).await {
                Ok(refreshed) => {
                    tracing::info!(
                        chart = %meta.title,
                        period = %issue,
                        tracks = refreshed.tracks.len(),
                        "QQ 榜单已换榜，开始同步"
                    );
                    state.period = issue.clone();
                    state.update_time = meta.update_time.clone();
                    state.last_synced_at = Some(Local::now());
                    state.last_error = None;
                    self.state.upsert(&state).await?;
                    current = refreshed;
                    report.refreshed += 1;
                }
                Err(error) => {
                    state.last_error = Some(error.user_message());
                    self.state.upsert(&state).await?;
                    return Err(error);
                }
            }
        } else if state.last_error.is_some() {
            state.last_error = None;
            self.state.upsert(&state).await?;
        }
        let outcome = self.ensure_complete(&current, meta).await?;
        report.enqueued += outcome.enqueued;
        report.retried += outcome.retried;
        report.waiting += outcome.waiting;
        report.completed += outcome.completed;
        Ok(())
    }

    /// Makes sure every song of the chart is either on disk or queued, and
    /// retries failed songs with exponential backoff.
    async fn ensure_complete(
        &self,
        playlist: &SavedPlaylist,
        meta: &ChartMeta,
    ) -> Result<CompleteOutcome> {
        let label = sync_label(&playlist.name);
        let active = self
            .tasks
            .list(&TaskQuery {
                status: Some("active".to_string()),
                playlist_name: Some(label.clone()),
                limit: 1_000,
                ..Default::default()
            })
            .await?;
        let active_keys: HashSet<String> =
            active.iter().map(|task| task.track.match_key()).collect();
        let failed = self
            .tasks
            .list(&TaskQuery {
                status: Some("failed".to_string()),
                playlist_name: Some(label.clone()),
                limit: 1_000,
                ..Default::default()
            })
            .await?;
        let mut failed_by_key: HashMap<String, String> = HashMap::new();
        for task in failed {
            // The list is ordered newest first, so the first hit wins.
            failed_by_key
                .entry(task.track.match_key())
                .or_insert_with(|| task.id.to_string());
        }

        let mut outcome = CompleteOutcome::default();
        let mut missing: Vec<Track> = Vec::new();
        for track in &playlist.tracks {
            let key = track.match_key();
            // 先看队列再看索引：整张榜单 300 首时，逐首 stat 远程挂载盘
            // 比查内存队列慢得多，正在下载的歌没必要再查一次文件。
            if active_keys.contains(&key) {
                continue;
            }
            if self.index.find_any_checked(track).await?.is_some() {
                self.clear_retry(&meta.id, &key);
                outcome.completed += 1;
                continue;
            }
            if let Some(task_id) = failed_by_key.get(&key) {
                if !self.retry_due(&meta.id, &key) {
                    outcome.waiting += 1;
                    continue;
                }
                match self.engine.retry(task_id).await {
                    Ok(true) => {
                        self.note_retry(&meta.id, &key);
                        outcome.retried += 1;
                    }
                    Ok(false) => missing.push(track.clone()),
                    Err(error) => {
                        tracing::warn!(%error, title = %track.title, "榜单歌曲重试失败，改为重新入队");
                        missing.push(track.clone());
                    }
                }
            } else {
                missing.push(track.clone());
            }
        }
        if !missing.is_empty() {
            let tasks = self
                .engine
                .enqueue(&missing, EnqueueOptions::new(label, Quality::Lossless))
                .await?;
            outcome.enqueued += tasks.len() as u32;
            tracing::info!(
                chart = %meta.title,
                count = missing.len(),
                "榜单缺失歌曲已加入下载队列"
            );
        }
        Ok(outcome)
    }

    fn retry_key(&self, chart: &str, track: &str) -> String {
        format!("{chart}:{track}")
    }

    fn retry_due(&self, chart: &str, track: &str) -> bool {
        let key = self.retry_key(chart, track);
        let retries = self.retries.lock();
        retries
            .get(&key)
            .map(|state| Local::now() >= state.next_at)
            .unwrap_or(true)
    }

    fn note_retry(&self, chart: &str, track: &str) {
        let key = self.retry_key(chart, track);
        let mut retries = self.retries.lock();
        let entry = retries.entry(key).or_insert(RetryState {
            attempts: 0,
            next_at: Local::now(),
        });
        entry.attempts = entry.attempts.saturating_add(1);
        let minutes = RETRY_BASE_MINUTES
            .saturating_mul(1_i64 << entry.attempts.min(6))
            .min(RETRY_MAX_MINUTES);
        entry.next_at = Local::now() + chrono::Duration::minutes(minutes);
    }

    fn clear_retry(&self, chart: &str, track: &str) {
        let key = self.retry_key(chart, track);
        self.retries.lock().remove(&key);
    }
}

#[derive(Debug, Default)]
struct CompleteOutcome {
    enqueued: u32,
    retried: u32,
    waiting: u32,
    completed: u32,
}

/// Task label used for chart downloads. Kept in one place so the queue page
/// shows a stable name and the sync worker can find its own tasks.
pub fn sync_label(playlist_name: &str) -> String {
    format!("{playlist_name} · 自动同步")
}
