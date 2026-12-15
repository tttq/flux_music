//! Download task persistence.

use std::str::FromStr;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{
    core::{DownloadStatus, DownloadTask, Quality, TaskStats, Track},
    error::{AppError, Result},
    storage::db::{parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskQuery {
    /// all | active | pending | downloading | completed | failed | skipped | cancelled
    pub status: Option<String>,
    pub batch_id: Option<String>,
    /// Exact playlist label, used by chart sync to find its own tasks.
    pub playlist_name: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

impl TaskQuery {
    pub fn page(limit: u32, offset: u32) -> Self {
        Self {
            limit,
            offset,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskBatch {
    pub batch_id: String,
    pub playlist_name: String,
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
    pub active: u64,
    pub paused: u64,
    pub skipped: u64,
    pub cancelled: u64,
    pub created_at: Option<DateTime<Local>>,
}

#[derive(Debug, Clone)]
pub struct TaskRepo {
    db: Database,
}

impl TaskRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn insert(&self, task: &DownloadTask) -> Result<()> {
        let (status, detail) = task.status.to_db();
        let track_json = serde_json::to_string(&task.track)?;
        sqlx::query(
            r#"
            INSERT INTO download_tasks
                (id, batch_id, playlist_name, track_json, quality, status, status_detail,
                 target_path, custom_dir, source_used, attempts, error, total_bytes,
                 created_at, started_at, finished_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            "#,
        )
        .bind(task.id.to_string())
        .bind(&task.batch_id)
        .bind(&task.playlist_name)
        .bind(track_json)
        .bind(task.quality.key())
        .bind(status)
        .bind(detail)
        .bind(&task.target_path)
        .bind(&task.custom_dir)
        .bind(&task.source_used)
        .bind(task.attempts as i64)
        .bind(&task.error)
        .bind(task.total_bytes.map(|value| value as i64))
        .bind(timestamp(task.created_at))
        .bind(task.started_at.map(timestamp))
        .bind(task.finished_at.map(timestamp))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn insert_many(&self, tasks: &[DownloadTask]) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        for task in tasks {
            let (status, detail) = task.status.to_db();
            let track_json = serde_json::to_string(&task.track)?;
            sqlx::query(
                r#"
                INSERT INTO download_tasks
                    (id, batch_id, playlist_name, track_json, quality, status, status_detail,
                     target_path, custom_dir, source_used, attempts, error, total_bytes,
                     created_at, started_at, finished_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                "#,
            )
            .bind(task.id.to_string())
            .bind(&task.batch_id)
            .bind(&task.playlist_name)
            .bind(track_json)
            .bind(task.quality.key())
            .bind(status)
            .bind(detail)
            .bind(&task.target_path)
            .bind(&task.custom_dir)
            .bind(&task.source_used)
            .bind(task.attempts as i64)
            .bind(&task.error)
            .bind(task.total_bytes.map(|value| value as i64))
            .bind(timestamp(task.created_at))
            .bind(task.started_at.map(timestamp))
            .bind(task.finished_at.map(timestamp))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn update(&self, task: &DownloadTask) -> Result<()> {
        let (status, detail) = task.status.to_db();
        sqlx::query(
            r#"
            UPDATE download_tasks SET
                status = ?2,
                status_detail = ?3,
                target_path = ?4,
                source_used = ?5,
                attempts = ?6,
                error = ?7,
                total_bytes = ?8,
                started_at = ?9,
                finished_at = ?10
            WHERE id = ?1
            "#,
        )
        .bind(task.id.to_string())
        .bind(status)
        .bind(detail)
        .bind(&task.target_path)
        .bind(&task.source_used)
        .bind(task.attempts as i64)
        .bind(&task.error)
        .bind(task.total_bytes.map(|value| value as i64))
        .bind(task.started_at.map(timestamp))
        .bind(task.finished_at.map(timestamp))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn get(&self, id: &str) -> Result<Option<DownloadTask>> {
        let row = sqlx::query("SELECT * FROM download_tasks WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_task).transpose()
    }

    pub async fn list(&self, query: &TaskQuery) -> Result<Vec<DownloadTask>> {
        let status = query.status.as_deref().unwrap_or("all");
        let batch_id = query.batch_id.as_deref().unwrap_or("");
        let playlist_name = query.playlist_name.as_deref().unwrap_or("");
        let limit = if query.limit == 0 {
            200
        } else {
            query.limit.min(1000)
        } as i64;
        let offset = query.offset as i64;
        let rows = sqlx::query(
            r#"
            SELECT * FROM download_tasks
            WHERE (?1 = 'all'
                   OR status = ?1
                   OR (?1 = 'active' AND status IN ('pending','resolving','downloading','writing_tag','paused')))
              AND (?2 = '' OR batch_id = ?2)
              AND (?5 = '' OR playlist_name = ?5)
            ORDER BY created_at DESC, rowid DESC
            LIMIT ?3 OFFSET ?4
            "#,
        )
        .bind(status)
        .bind(batch_id)
        .bind(limit)
        .bind(offset)
        .bind(playlist_name)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_task).collect()
    }

    pub async fn active(&self) -> Result<Vec<DownloadTask>> {
        self.list(&TaskQuery {
            status: Some("active".to_string()),
            limit: 500,
            ..Default::default()
        })
        .await
    }

    pub async fn stats(&self) -> Result<TaskStats> {
        let rows =
            sqlx::query("SELECT status, COUNT(*) AS count FROM download_tasks GROUP BY status")
                .fetch_all(&self.db.pool)
                .await?;
        let mut stats = TaskStats::default();
        for row in rows {
            let status_key: String = row.try_get("status")?;
            let count: i64 = row.try_get("count")?;
            let status = DownloadStatus::from_db(&status_key, None);
            for _ in 0..count {
                stats.add(&status);
            }
        }
        Ok(stats)
    }

    pub async fn batches(&self, limit: u32) -> Result<Vec<TaskBatch>> {
        let rows = sqlx::query(
            r#"
            SELECT batch_id,
                   MAX(playlist_name) AS playlist_name,
                   COUNT(*) AS total,
                   SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END) AS completed,
                   SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END) AS failed,
                   SUM(CASE WHEN status IN ('pending','resolving','downloading','writing_tag') THEN 1 ELSE 0 END) AS active,
                   SUM(CASE WHEN status = 'paused' THEN 1 ELSE 0 END) AS paused,
                   SUM(CASE WHEN status = 'skipped' THEN 1 ELSE 0 END) AS skipped,
                   SUM(CASE WHEN status = 'cancelled' THEN 1 ELSE 0 END) AS cancelled,
                   MIN(created_at) AS created_at
            FROM download_tasks
            GROUP BY batch_id
            ORDER BY MAX(created_at) DESC
            LIMIT ?1
            "#,
        )
        .bind(limit as i64)
        .fetch_all(&self.db.pool)
        .await?;
        let mut batches = Vec::new();
        for row in rows {
            let created: Option<String> = row.try_get("created_at")?;
            batches.push(TaskBatch {
                batch_id: row.try_get("batch_id")?,
                playlist_name: row.try_get("playlist_name")?,
                total: row.try_get::<i64, _>("total")? as u64,
                completed: row.try_get::<i64, _>("completed")? as u64,
                failed: row.try_get::<i64, _>("failed")? as u64,
                active: row.try_get::<i64, _>("active")? as u64,
                paused: row.try_get::<i64, _>("paused")? as u64,
                skipped: row.try_get::<i64, _>("skipped")? as u64,
                cancelled: row.try_get::<i64, _>("cancelled")? as u64,
                created_at: parse_timestamp(created.as_deref()),
            });
        }
        Ok(batches)
    }

    pub async fn delete_batch(&self, batch_id: &str) -> Result<u64> {
        let result = sqlx::query("DELETE FROM download_tasks WHERE batch_id = ?1")
            .bind(batch_id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// Removes task records by id. Downloaded audio files are deliberately
    /// left on disk; deleting a queue entry is not the same as deleting media.
    pub async fn delete(&self, id: &str) -> Result<u64> {
        let result = sqlx::query("DELETE FROM download_tasks WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }

    pub async fn clear_finished(&self) -> Result<u64> {
        let result = sqlx::query(
            "DELETE FROM download_tasks WHERE status IN ('completed','skipped','cancelled','failed')",
        )
        .execute(&self.db.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub async fn reset_active_to_pending(&self) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE download_tasks SET status = 'pending', status_detail = NULL WHERE status IN ('resolving','downloading','writing_tag')",
        )
        .execute(&self.db.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

fn map_task(row: sqlx::sqlite::SqliteRow) -> Result<DownloadTask> {
    let track_json: String = row.try_get("track_json")?;
    let track: Track = serde_json::from_str(&track_json)?;
    let quality_raw: String = row.try_get("quality")?;
    let quality = Quality::from_str(&quality_raw).unwrap_or(Quality::Lossless);
    let status_key: String = row.try_get("status")?;
    let detail: Option<String> = row.try_get("status_detail")?;
    let created_at: String = row.try_get("created_at")?;
    let started_at: Option<String> = row.try_get("started_at")?;
    let finished_at: Option<String> = row.try_get("finished_at")?;
    Ok(DownloadTask {
        id: uuid::Uuid::parse_str(&row.try_get::<String, _>("id")?)
            .map_err(|error| AppError::Internal(error.to_string()))?,
        batch_id: row.try_get("batch_id")?,
        playlist_name: row.try_get("playlist_name")?,
        track,
        quality,
        status: DownloadStatus::from_db(&status_key, detail.as_deref()),
        target_path: row.try_get("target_path")?,
        custom_dir: row.try_get("custom_dir")?,
        source_used: row.try_get("source_used")?,
        attempts: row.try_get::<i64, _>("attempts")? as u32,
        error: row.try_get("error")?,
        total_bytes: row
            .try_get::<Option<i64>, _>("total_bytes")?
            .map(|value| value as u64),
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的 created_at".to_string()))?,
        started_at: parse_timestamp(started_at.as_deref()),
        finished_at: parse_timestamp(finished_at.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{MusicPlatform, Track};

    fn task(batch: &str, title: &str) -> DownloadTask {
        let track = Track::new(title, MusicPlatform::Netease, title, "artist");
        DownloadTask::new(batch, "每日推荐", track, Quality::Lossless, None)
    }

    #[tokio::test]
    async fn insert_update_and_filter_tasks() {
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let mut first = task("batch-a", "A");
        let second = task("batch-a", "B");
        repo.insert_many(&[first.clone(), second.clone()])
            .await
            .unwrap();

        assert_eq!(repo.list(&TaskQuery::default()).await.unwrap().len(), 2);
        assert_eq!(
            repo.list(&TaskQuery {
                status: Some("pending".to_string()),
                ..Default::default()
            })
            .await
            .unwrap()
            .len(),
            2
        );

        first.finish(DownloadStatus::Completed {
            path: "D:/music/a.flac".to_string(),
            size: 123,
        });
        first.target_path = Some("D:/music/a.flac".to_string());
        repo.update(&first).await.unwrap();

        let completed = repo
            .list(&TaskQuery {
                status: Some("completed".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, first.id);

        let stats = repo.stats().await.unwrap();
        assert_eq!(stats.total, 2);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.pending, 1);

        let batches = repo.batches(10).await.unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].completed, 1);
        assert_eq!(batches[0].active, 1);
        assert_eq!(batches[0].paused, 0);
        assert_eq!(batches[0].total, 2);
    }

    #[tokio::test]
    async fn reset_active_and_clear_finished() {
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let mut running = task("b", "A");
        running.status = DownloadStatus::Downloading {
            progress: 10.0,
            speed_bps: 1,
            downloaded: 1,
        };
        repo.insert(&running).await.unwrap();
        assert_eq!(repo.active().await.unwrap().len(), 1);
        assert_eq!(repo.reset_active_to_pending().await.unwrap(), 1);
        let active = repo.active().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].status, DownloadStatus::Pending);

        let mut done = task("b", "B");
        done.finish(DownloadStatus::Skipped);
        repo.insert(&done).await.unwrap();
        assert_eq!(repo.clear_finished().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn deletes_only_the_selected_task() {
        let db = Database::connect_memory().await.unwrap();
        let repo = TaskRepo::new(db);
        let first = task("b", "A");
        let second = task("b", "B");
        repo.insert_many(&[first.clone(), second.clone()])
            .await
            .unwrap();

        assert_eq!(repo.delete(&first.id.to_string()).await.unwrap(), 1);
        let remaining = repo.list(&TaskQuery::default()).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);
        assert_eq!(repo.delete(&first.id.to_string()).await.unwrap(), 0);
    }
}
