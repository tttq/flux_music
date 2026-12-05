//! Scheduled task models and execution history.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{platform::MusicPlatform, quality::Quality};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    DailyRecommend,
    Chart,
    PlaylistSync,
    SourceUpdate,
}

impl TaskKind {
    pub fn all() -> [TaskKind; 4] {
        [
            TaskKind::DailyRecommend,
            TaskKind::Chart,
            TaskKind::PlaylistSync,
            TaskKind::SourceUpdate,
        ]
    }

    pub fn key(self) -> &'static str {
        match self {
            TaskKind::DailyRecommend => "daily_recommend",
            TaskKind::Chart => "chart",
            TaskKind::PlaylistSync => "playlist_sync",
            TaskKind::SourceUpdate => "source_update",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskKind::DailyRecommend => "每日推荐",
            TaskKind::Chart => "官方榜单",
            TaskKind::PlaylistSync => "歌单同步",
            TaskKind::SourceUpdate => "音源仓库更新",
        }
    }

    pub fn needs_playlist(self) -> bool {
        matches!(self, TaskKind::PlaylistSync)
    }

    pub fn default_cron(self) -> &'static str {
        match self {
            TaskKind::DailyRecommend => "10 7 * * *",
            TaskKind::Chart => "30 7 * * *",
            TaskKind::PlaylistSync => "0 3 * * *",
            TaskKind::SourceUpdate => "30 1 * * *",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        TaskKind::all().into_iter().find(|kind| kind.key() == value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScheduleTask {
    pub id: Uuid,
    pub name: String,
    pub kind: TaskKind,
    pub platform: MusicPlatform,
    pub quality: Quality,
    pub cron: String,
    /// Optional save path template, overrides the global download root.
    pub save_path: Option<String>,
    /// Playlist URL/ID for `PlaylistSync`.
    pub playlist_input: Option<String>,
    /// Chart name for `Chart`, e.g. `热歌榜`.
    pub chart_name: Option<String>,
    pub enabled: bool,
    pub last_run_at: Option<DateTime<Local>>,
    pub next_run_at: Option<DateTime<Local>>,
    pub created_at: DateTime<Local>,
    pub updated_at: DateTime<Local>,
}

impl ScheduleTask {
    pub fn new(name: impl Into<String>, kind: TaskKind) -> Self {
        let now = Local::now();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            platform: MusicPlatform::Netease,
            quality: Quality::Lossless,
            cron: kind.default_cron().to_string(),
            save_path: None,
            playlist_input: None,
            chart_name: None,
            enabled: true,
            last_run_at: None,
            next_run_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// The effective save directory template. Supports `{download_root}`.
    pub fn effective_save_path(&self, download_root: &str) -> String {
        match &self.save_path {
            Some(path) if !path.trim().is_empty() => path.replace("{download_root}", download_root),
            _ => download_root.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScheduleRun {
    pub id: Uuid,
    pub schedule_id: Uuid,
    pub task_name: String,
    pub started_at: DateTime<Local>,
    pub finished_at: Option<DateTime<Local>>,
    pub success: bool,
    pub message: String,
    pub downloaded: u32,
    pub skipped: u32,
    pub failed: u32,
}

impl ScheduleRun {
    pub fn new(task: &ScheduleTask) -> Self {
        Self {
            id: Uuid::new_v4(),
            schedule_id: task.id,
            task_name: task.name.clone(),
            started_at: Local::now(),
            finished_at: None,
            success: false,
            message: String::new(),
            downloaded: 0,
            skipped: 0,
            failed: 0,
        }
    }

    pub fn duration_display(&self) -> String {
        let end = self.finished_at.unwrap_or_else(Local::now);
        let seconds = (end - self.started_at).num_seconds().max(0);
        if seconds < 60 {
            format!("{seconds} 秒")
        } else {
            format!("{} 分 {} 秒", seconds / 60, seconds % 60)
        }
    }
}
