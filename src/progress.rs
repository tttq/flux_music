//! Small in-memory progress hub shared by long-running UI actions.
//!
//! The HTTP handlers start a job, update it from background work, and the
//! browser polls `/api/progress` to render the same state without reloading
//! the page.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local};
use parking_lot::RwLock;
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgressJob {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub percent: u8,
    pub status: ProgressStatus,
    pub reload_on_done: bool,
    pub started_at: DateTime<Local>,
    pub finished_at: Option<DateTime<Local>>,
    #[serde(skip)]
    pub finished_instant: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct ProgressHub {
    jobs: Arc<RwLock<Vec<ProgressJob>>>,
}

impl ProgressHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&self, kind: &str, title: &str, detail: &str) -> String {
        let mut jobs = self.jobs.write();
        Self::prune(&mut jobs);
        let id = Uuid::new_v4().to_string();
        jobs.push(ProgressJob {
            id: id.clone(),
            kind: kind.to_string(),
            title: title.to_string(),
            detail: detail.to_string(),
            percent: 0,
            status: ProgressStatus::Running,
            reload_on_done: false,
            started_at: Local::now(),
            finished_at: None,
            finished_instant: None,
        });
        id
    }

    pub fn set_reload(&self, id: &str, reload: bool) {
        if let Some(job) = self.jobs.write().iter_mut().find(|job| job.id == id) {
            job.reload_on_done = reload;
        }
    }

    pub fn update(&self, id: &str, percent: u8, detail: &str) {
        if let Some(job) = self.jobs.write().iter_mut().find(|job| job.id == id) {
            job.percent = percent.min(99);
            if !detail.trim().is_empty() {
                job.detail = detail.to_string();
            }
        }
    }

    pub fn finish(&self, id: &str, success: bool, detail: &str) {
        if let Some(job) = self.jobs.write().iter_mut().find(|job| job.id == id) {
            job.percent = 100;
            job.status = if success {
                ProgressStatus::Completed
            } else {
                ProgressStatus::Failed
            };
            if !detail.trim().is_empty() {
                job.detail = detail.to_string();
            }
            job.finished_at = Some(Local::now());
            job.finished_instant = Some(Instant::now());
        }
    }

    /// Running jobs plus jobs that finished a few seconds ago. The short tail
    /// lets the browser observe the transition and show a completion toast.
    pub fn visible(&self) -> Vec<ProgressJob> {
        let mut jobs = self.jobs.write();
        Self::prune(&mut jobs);
        jobs.iter().rev().take(6).cloned().collect()
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .read()
            .iter()
            .filter(|job| job.status == ProgressStatus::Running)
            .count()
    }

    fn prune(jobs: &mut Vec<ProgressJob>) {
        jobs.retain(|job| {
            job.status == ProgressStatus::Running
                || job
                    .finished_instant
                    .map(|finished| finished.elapsed() < Duration::from_secs(12))
                    .unwrap_or(false)
        });
        if jobs.len() > 20 {
            let excess = jobs.len() - 20;
            jobs.drain(0..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_and_finishes_a_job() {
        let hub = ProgressHub::new();
        let id = hub.start("source_sync", "同步音源", "准备中");
        hub.set_reload(&id, true);
        hub.update(&id, 42, "正在处理第 2 个音源");
        let job = hub.visible().into_iter().next().unwrap();
        assert_eq!(job.percent, 42);
        assert_eq!(job.status, ProgressStatus::Running);
        assert!(job.reload_on_done);

        hub.finish(&id, true, "完成");
        let job = hub.visible().into_iter().next().unwrap();
        assert_eq!(job.percent, 100);
        assert_eq!(job.status, ProgressStatus::Completed);
        assert_eq!(job.detail, "完成");
    }

    #[test]
    fn hides_terminal_jobs_after_the_visible_tail() {
        let hub = ProgressHub::new();
        let id = hub.start("playlist_sync", "同步歌单", "准备中");
        hub.finish(&id, false, "失败");
        {
            let mut jobs = hub.jobs.write();
            jobs[0].finished_instant = Some(Instant::now() - Duration::from_secs(30));
        }
        assert!(hub.visible().is_empty());
    }
}
