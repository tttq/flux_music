//! Executes a scheduled task according to its kind.

use std::sync::Arc;

use crate::{
    config::loader::ConfigManager,
    core::{parse_playlist_refs, PlaylistRef, ScheduleTask, TaskKind, Track},
    download_engine::{DownloadEngine, EnqueueOptions},
    error::{AppError, Result},
    playlists::PlaylistService,
    providers::manager::ProviderManager,
    scheduler::source_service::SourceService,
};

#[derive(Debug, Clone, Default)]
pub struct ExecutionReport {
    pub downloaded: u32,
    pub skipped: u32,
    pub failed: u32,
    pub message: String,
}

pub struct TaskExecutor {
    config: Arc<ConfigManager>,
    providers: Arc<ProviderManager>,
    engine: Arc<DownloadEngine>,
    sources: Arc<SourceService>,
    playlists: Arc<PlaylistService>,
}

impl std::fmt::Debug for TaskExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskExecutor").finish()
    }
}

impl TaskExecutor {
    pub fn new(
        config: Arc<ConfigManager>,
        providers: Arc<ProviderManager>,
        engine: Arc<DownloadEngine>,
        sources: Arc<SourceService>,
        playlists: Arc<PlaylistService>,
    ) -> Self {
        Self {
            config,
            providers,
            engine,
            sources,
            playlists,
        }
    }

    pub async fn execute(&self, task: &ScheduleTask) -> Result<ExecutionReport> {
        match task.kind {
            TaskKind::PlaylistSync => self.playlist_sync(task).await,
            TaskKind::DailyRecommend => self.daily_recommend(task).await,
            TaskKind::Chart => self.chart(task).await,
            TaskKind::SourceUpdate => self.source_update().await,
        }
    }

    fn paths_root(&self) -> Result<String> {
        Ok(self
            .config
            .resolved_paths()?
            .download_root
            .to_string_lossy()
            .to_string())
    }

    /// Returns the user's explicit save path, or `None` so the download engine
    /// uses the canonical `{artist}/{album}` library layout.
    fn base_dir(&self, task: &ScheduleTask) -> Result<Option<String>> {
        if task
            .save_path
            .as_deref()
            .map(|path| !path.trim().is_empty())
            .unwrap_or(false)
        {
            let root = self.paths_root()?;
            Ok(Some(task.effective_save_path(&root)))
        } else {
            Ok(None)
        }
    }

    async fn enqueue(
        &self,
        task: &ScheduleTask,
        tracks: Vec<Track>,
        name: &str,
        custom_dir: Option<String>,
    ) -> Result<ExecutionReport> {
        if tracks.is_empty() {
            return Ok(ExecutionReport {
                message: "没有可下载的歌曲".to_string(),
                ..Default::default()
            });
        }
        let total = tracks.len() as u32;
        let tasks = self
            .engine
            .enqueue(
                &tracks,
                EnqueueOptions {
                    playlist_name: name.to_string(),
                    quality: task.quality,
                    custom_dir,
                    start: true,
                },
            )
            .await?;
        let skipped = tasks
            .iter()
            .filter(|task| matches!(task.status, crate::core::DownloadStatus::Skipped))
            .count() as u32;
        Ok(ExecutionReport {
            downloaded: total.saturating_sub(skipped),
            skipped,
            failed: 0,
            message: format!("已加入下载队列：{total} 首，跳过 {skipped} 首"),
        })
    }

    async fn playlist_sync(&self, task: &ScheduleTask) -> Result<ExecutionReport> {
        let input = task
            .playlist_input
            .as_deref()
            .ok_or_else(|| AppError::bad_request("歌单同步任务缺少歌单地址"))?;
        let refs: Vec<PlaylistRef> = parse_playlist_refs(input)
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        if refs.is_empty() {
            return Err(AppError::bad_request("没有解析到有效的歌单地址"));
        }
        let mut report = ExecutionReport::default();
        let mut messages = Vec::new();
        for reference in refs {
            let playlist = self
                .providers
                .playlist_detail(reference.platform, &reference.id)
                .await?;
            let dir = self.base_dir(task)?;
            let partial = self
                .enqueue(task, playlist.tracks.clone(), &playlist.name, dir)
                .await?;
            report.downloaded += partial.downloaded;
            report.skipped += partial.skipped;
            report.failed += partial.failed;
            messages.push(format!("{}：{}", playlist.name, partial.message));
        }
        report.message = messages.join("；");
        Ok(report)
    }

    async fn daily_recommend(&self, task: &ScheduleTask) -> Result<ExecutionReport> {
        let tracks = self.providers.daily_recommend(task.platform).await?;
        if tracks.is_empty() {
            return Ok(ExecutionReport {
                message: "每日推荐没有返回歌曲，保留上一期歌单".to_string(),
                ..Default::default()
            });
        }
        // One stable playlist holds the newest issue; the previous issue is
        // appended to its archive playlist instead of leaving a new playlist
        // behind on every run.
        let playlist_name = task.daily_playlist_name();
        let history_name = task.daily_history_name();
        let update = self
            .playlists
            .sync_daily_recommend(task.platform, &playlist_name, &history_name, tracks.clone())
            .await?;
        let dir = self.base_dir(task)?;
        let mut report = self.enqueue(task, tracks, &playlist_name, dir).await?;
        let mut message = format!(
            "{}；《{}》已更新为最新一期",
            report.message, update.playlist.name
        );
        if let Some(history) = &update.history {
            if update.archived > 0 {
                message.push_str(&format!(
                    "，往期 {} 首已归档到《{}》",
                    update.archived, history.name
                ));
            } else {
                message.push_str(&format!("，往期歌曲归档在《{}》", history.name));
            }
        }
        report.message = message;
        Ok(report)
    }

    async fn chart(&self, task: &ScheduleTask) -> Result<ExecutionReport> {
        let chart = task.chart_name.as_deref().unwrap_or("热歌榜");
        let tracks = self.providers.chart_tracks(task.platform, chart).await?;
        let dir = self.base_dir(task)?;
        self.enqueue(
            task,
            tracks,
            &format!("{chart} · {}", task.platform.label()),
            dir,
        )
        .await
    }

    async fn source_update(&self) -> Result<ExecutionReport> {
        let report = self.sources.sync_all().await?;
        Ok(ExecutionReport {
            downloaded: report.imported,
            skipped: report.unchanged,
            failed: report.failed,
            message: report.summary(),
        })
    }
}
