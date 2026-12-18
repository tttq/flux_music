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

    /// Task name without a trailing platform suffix, used as the base for the
    /// persistent daily-recommendation playlists.
    fn daily_recommend_base(&self) -> String {
        let platform = self.platform.label();
        let name = self.name.trim();
        let base = match name.strip_suffix(platform) {
            Some(prefix) => prefix.trim_end_matches([' ', '·', '-']).trim(),
            None => name,
        };
        if base.is_empty() {
            "每日推荐".to_string()
        } else {
            base.to_string()
        }
    }

    /// The local playlist that always holds the newest daily issue. Running the
    /// task again replaces its tracks instead of creating another playlist.
    pub fn daily_playlist_name(&self) -> String {
        format!(
            "{} · {}",
            self.daily_recommend_base(),
            self.platform.label()
        )
    }

    /// The local playlist that archives every previous daily issue.
    pub fn daily_history_name(&self) -> String {
        format!(
            "{}历史 · {}",
            self.daily_recommend_base(),
            self.platform.label()
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_recommend_playlist_names_are_stable() {
        let mut task = ScheduleTask::new("每日推荐", TaskKind::DailyRecommend);
        task.platform = MusicPlatform::QQMusic;
        assert_eq!(task.daily_playlist_name(), "每日推荐 · QQ 音乐");
        assert_eq!(task.daily_history_name(), "每日推荐历史 · QQ 音乐");

        let mut named = ScheduleTask::new("每日推荐 · 网易云音乐", TaskKind::DailyRecommend);
        named.platform = MusicPlatform::Netease;
        assert_eq!(named.daily_playlist_name(), "每日推荐 · 网易云音乐");
        assert_eq!(named.daily_history_name(), "每日推荐历史 · 网易云音乐");

        let mut custom = ScheduleTask::new("通勤日推", TaskKind::DailyRecommend);
        custom.platform = MusicPlatform::Netease;
        assert_eq!(custom.daily_playlist_name(), "通勤日推 · 网易云音乐");
        assert_eq!(custom.daily_history_name(), "通勤日推历史 · 网易云音乐");
    }
}
