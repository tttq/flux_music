//! Download task domain model and state machine.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{quality::Quality, track::Track};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DownloadStatus {
    Pending,
    Resolving,
    Downloading {
        progress: f32,
        speed_bps: u64,
        downloaded: u64,
    },
    WritingTag,
    Paused,
    Completed {
        path: String,
        size: u64,
    },
    Failed {
        reason: String,
    },
    Skipped,
    Cancelled,
}

impl DownloadStatus {
    pub fn key(&self) -> &'static str {
        match self {
            DownloadStatus::Pending => "pending",
            DownloadStatus::Resolving => "resolving",
            DownloadStatus::Downloading { .. } => "downloading",
            DownloadStatus::WritingTag => "writing_tag",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Completed { .. } => "completed",
            DownloadStatus::Failed { .. } => "failed",
            DownloadStatus::Skipped => "skipped",
            DownloadStatus::Cancelled => "cancelled",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            DownloadStatus::Pending => "等待中",
            DownloadStatus::Resolving => "解析地址",
            DownloadStatus::Downloading { .. } => "下载中",
            DownloadStatus::WritingTag => "写入标签",
            DownloadStatus::Paused => "已暂停",
            DownloadStatus::Completed { .. } => "已完成",
            DownloadStatus::Failed { .. } => "失败",
            DownloadStatus::Skipped => "已跳过",
            DownloadStatus::Cancelled => "已取消",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            DownloadStatus::Completed { .. }
                | DownloadStatus::Failed { .. }
                | DownloadStatus::Skipped
                | DownloadStatus::Cancelled
        )
    }

    pub fn progress_percent(&self) -> f32 {
        match self {
            DownloadStatus::Downloading { progress, .. } => *progress,
            DownloadStatus::Completed { .. } | DownloadStatus::Skipped => 100.0,
            _ => 0.0,
        }
    }

    /// Persisted representation: status key plus optional detail JSON.
    pub fn to_db(&self) -> (String, Option<String>) {
        match self {
            DownloadStatus::Completed { path, size } => (
                self.key().to_string(),
                Some(serde_json::json!({ "path": path, "size": size }).to_string()),
            ),
            DownloadStatus::Failed { reason } => (
                self.key().to_string(),
                Some(serde_json::json!({ "reason": reason }).to_string()),
            ),
            DownloadStatus::Downloading {
                progress,
                speed_bps,
                downloaded,
            } => (
                self.key().to_string(),
                Some(
                    serde_json::json!({
                        "progress": progress,
                        "speed_bps": speed_bps,
                        "downloaded": downloaded
                    })
                    .to_string(),
                ),
            ),
            _ => (self.key().to_string(), None),
        }
    }

    pub fn from_db(key: &str, detail: Option<&str>) -> Self {
        let detail = detail.and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok());
        match key {
            "pending" => DownloadStatus::Pending,
            "resolving" => DownloadStatus::Resolving,
            "downloading" => DownloadStatus::Downloading {
                progress: detail
                    .as_ref()
                    .and_then(|value| value["progress"].as_f64())
                    .unwrap_or(0.0) as f32,
                speed_bps: detail
                    .as_ref()
                    .and_then(|value| value["speed_bps"].as_u64())
                    .unwrap_or(0),
                downloaded: detail
                    .as_ref()
                    .and_then(|value| value["downloaded"].as_u64())
                    .unwrap_or(0),
            },
            "writing_tag" => DownloadStatus::WritingTag,
            "paused" => DownloadStatus::Paused,
            "completed" => DownloadStatus::Completed {
                path: detail
                    .as_ref()
                    .and_then(|value| value["path"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                size: detail
                    .as_ref()
                    .and_then(|value| value["size"].as_u64())
                    .unwrap_or(0),
            },
            "failed" => DownloadStatus::Failed {
                reason: detail
                    .as_ref()
                    .and_then(|value| value["reason"].as_str())
                    .unwrap_or("未知错误")
                    .to_string(),
            },
            "skipped" => DownloadStatus::Skipped,
            "cancelled" => DownloadStatus::Cancelled,
            _ => DownloadStatus::Failed {
                reason: "未知状态".to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: Uuid,
    pub batch_id: String,
    pub playlist_name: String,
    pub track: Track,
    pub quality: Quality,
    pub status: DownloadStatus,
    pub target_path: Option<String>,
    pub custom_dir: Option<String>,
    pub source_used: Option<String>,
    pub attempts: u32,
    pub error: Option<String>,
    pub total_bytes: Option<u64>,
    pub created_at: DateTime<Local>,
    pub started_at: Option<DateTime<Local>>,
    pub finished_at: Option<DateTime<Local>>,
}

impl DownloadTask {
    pub fn new(
        batch_id: impl Into<String>,
        playlist_name: impl Into<String>,
        track: Track,
        quality: Quality,
        custom_dir: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            batch_id: batch_id.into(),
            playlist_name: playlist_name.into(),
            track,
            quality,
            status: DownloadStatus::Pending,
            target_path: None,
            custom_dir,
            source_used: None,
            attempts: 0,
            error: None,
            total_bytes: None,
            created_at: Local::now(),
            started_at: None,
            finished_at: None,
        }
    }

    pub fn display_name(&self) -> String {
        self.track.display_name()
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    pub fn finish(&mut self, status: DownloadStatus) {
        self.status = status;
        self.finished_at = Some(Local::now());
    }

    pub fn fail(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.error = Some(reason.clone());
        self.finish(DownloadStatus::Failed { reason });
    }
}

/// Aggregated counts used by the dashboard and task filters.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskStats {
    pub total: u64,
    pub pending: u64,
    pub downloading: u64,
    pub paused: u64,
    pub completed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub cancelled: u64,
}

impl TaskStats {
    pub fn add(&mut self, status: &DownloadStatus) {
        self.total += 1;
        match status {
            DownloadStatus::Pending | DownloadStatus::Resolving | DownloadStatus::WritingTag => {
                self.pending += 1
            }
            DownloadStatus::Downloading { .. } => self.downloading += 1,
            DownloadStatus::Paused => self.paused += 1,
            DownloadStatus::Completed { .. } => self.completed += 1,
            DownloadStatus::Failed { .. } => self.failed += 1,
            DownloadStatus::Skipped => self.skipped += 1,
            DownloadStatus::Cancelled => self.cancelled += 1,
        }
    }

    pub fn finished(&self) -> u64 {
        self.completed + self.failed + self.skipped + self.cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{platform::MusicPlatform, track::Track};

    #[test]
    fn status_roundtrip_through_db() {
        let statuses = vec![
            DownloadStatus::Pending,
            DownloadStatus::Downloading {
                progress: 42.5,
                speed_bps: 1024,
                downloaded: 2048,
            },
            DownloadStatus::Completed {
                path: "D:/music/a.flac".to_string(),
                size: 10,
            },
            DownloadStatus::Failed {
                reason: "403".to_string(),
            },
            DownloadStatus::Skipped,
            DownloadStatus::Paused,
            DownloadStatus::Cancelled,
        ];
        for status in statuses {
            let (key, detail) = status.to_db();
            assert_eq!(DownloadStatus::from_db(&key, detail.as_deref()), status);
        }
    }

    #[test]
    fn task_stats_counts_states() {
        let track = Track::new("1", MusicPlatform::Netease, "A", "B");
        let mut task = DownloadTask::new("b", "p", track, Quality::Lossless, None);
        let mut stats = TaskStats::default();
        stats.add(&task.status);
        task.finish(DownloadStatus::Completed {
            path: "a".into(),
            size: 1,
        });
        stats.add(&task.status);
        assert_eq!(stats.total, 2);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.pending, 1);
        stats.add(&DownloadStatus::Paused);
        assert_eq!(stats.paused, 1);
        assert_eq!(stats.finished(), 1);
    }
}
