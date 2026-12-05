//! Scheduled task and execution history persistence.

use std::str::FromStr;

use sqlx::Row;

use crate::{
    core::{MusicPlatform, Quality, ScheduleRun, ScheduleTask, TaskKind},
    error::{AppError, Result},
    storage::db::{bool_to_int, int_to_bool, parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone)]
pub struct ScheduleRepo {
    db: Database,
}

impl ScheduleRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn insert(&self, task: &ScheduleTask) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO schedule_tasks
                (id, name, kind, platform, quality, cron, save_path, playlist_input,
                 chart_name, enabled, last_run_at, next_run_at, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            "#,
        )
        .bind(task.id.to_string())
        .bind(&task.name)
        .bind(task.kind.key())
        .bind(task.platform.key())
        .bind(task.quality.key())
        .bind(&task.cron)
        .bind(&task.save_path)
        .bind(&task.playlist_input)
        .bind(&task.chart_name)
        .bind(bool_to_int(task.enabled))
        .bind(task.last_run_at.map(timestamp))
        .bind(task.next_run_at.map(timestamp))
        .bind(timestamp(task.created_at))
        .bind(timestamp(task.updated_at))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn update(&self, task: &ScheduleTask) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE schedule_tasks SET
                name = ?2, kind = ?3, platform = ?4, quality = ?5, cron = ?6,
                save_path = ?7, playlist_input = ?8, chart_name = ?9, enabled = ?10,
                last_run_at = ?11, next_run_at = ?12, updated_at = ?13
            WHERE id = ?1
            "#,
        )
        .bind(task.id.to_string())
        .bind(&task.name)
        .bind(task.kind.key())
        .bind(task.platform.key())
        .bind(task.quality.key())
        .bind(&task.cron)
        .bind(&task.save_path)
        .bind(&task.playlist_input)
        .bind(&task.chart_name)
        .bind(bool_to_int(task.enabled))
        .bind(task.last_run_at.map(timestamp))
        .bind(task.next_run_at.map(timestamp))
        .bind(timestamp(chrono::Local::now()))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<ScheduleTask>> {
        let rows = sqlx::query("SELECT * FROM schedule_tasks ORDER BY created_at ASC")
            .fetch_all(&self.db.pool)
            .await?;
        rows.into_iter().map(map_schedule).collect()
    }

    pub async fn list_enabled(&self) -> Result<Vec<ScheduleTask>> {
        let rows =
            sqlx::query("SELECT * FROM schedule_tasks WHERE enabled = 1 ORDER BY created_at ASC")
                .fetch_all(&self.db.pool)
                .await?;
        rows.into_iter().map(map_schedule).collect()
    }

    pub async fn get(&self, id: &str) -> Result<Option<ScheduleTask>> {
        let row = sqlx::query("SELECT * FROM schedule_tasks WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_schedule).transpose()
    }

    pub async fn delete(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM schedule_tasks WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE schedule_tasks SET enabled = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(bool_to_int(enabled))
            .bind(timestamp(chrono::Local::now()))
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }

    pub async fn update_run_times(
        &self,
        id: &str,
        last_run_at: Option<chrono::DateTime<chrono::Local>>,
        next_run_at: Option<chrono::DateTime<chrono::Local>>,
    ) -> Result<()> {
        sqlx::query("UPDATE schedule_tasks SET last_run_at = ?2, next_run_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(last_run_at.map(timestamp))
            .bind(next_run_at.map(timestamp))
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }

    pub async fn insert_run(&self, run: &ScheduleRun) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO schedule_runs
                (id, schedule_id, task_name, started_at, finished_at, success, message,
                 downloaded, skipped, failed)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
        )
        .bind(run.id.to_string())
        .bind(run.schedule_id.to_string())
        .bind(&run.task_name)
        .bind(timestamp(run.started_at))
        .bind(run.finished_at.map(timestamp))
        .bind(bool_to_int(run.success))
        .bind(&run.message)
        .bind(run.downloaded as i64)
        .bind(run.skipped as i64)
        .bind(run.failed as i64)
        .execute(&self.db.pool)
        .await?;
        self.prune_runs(100).await?;
        Ok(())
    }

    pub async fn update_run(&self, run: &ScheduleRun) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE schedule_runs SET
                finished_at = ?2, success = ?3, message = ?4,
                downloaded = ?5, skipped = ?6, failed = ?7
            WHERE id = ?1
            "#,
        )
        .bind(run.id.to_string())
        .bind(run.finished_at.map(timestamp))
        .bind(bool_to_int(run.success))
        .bind(&run.message)
        .bind(run.downloaded as i64)
        .bind(run.skipped as i64)
        .bind(run.failed as i64)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list_runs(&self, limit: u32) -> Result<Vec<ScheduleRun>> {
        let rows = sqlx::query("SELECT * FROM schedule_runs ORDER BY started_at DESC LIMIT ?1")
            .bind(limit as i64)
            .fetch_all(&self.db.pool)
            .await?;
        rows.into_iter().map(map_run).collect()
    }

    pub async fn list_runs_for(&self, schedule_id: &str, limit: u32) -> Result<Vec<ScheduleRun>> {
        let rows = sqlx::query(
            "SELECT * FROM schedule_runs WHERE schedule_id = ?1 ORDER BY started_at DESC LIMIT ?2",
        )
        .bind(schedule_id)
        .bind(limit as i64)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_run).collect()
    }

    async fn prune_runs(&self, keep: u32) -> Result<()> {
        sqlx::query(
            r#"
            DELETE FROM schedule_runs WHERE id NOT IN (
                SELECT id FROM schedule_runs ORDER BY started_at DESC LIMIT ?1
            )
            "#,
        )
        .bind(keep as i64)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }
}

fn map_schedule(row: sqlx::sqlite::SqliteRow) -> Result<ScheduleTask> {
    let kind_raw: String = row.try_get("kind")?;
    let kind = TaskKind::from_key(&kind_raw)
        .ok_or_else(|| AppError::Internal(format!("未知的定时任务类型：{kind_raw}")))?;
    let platform_raw: String = row.try_get("platform")?;
    let platform = MusicPlatform::from_str(&platform_raw).unwrap_or(MusicPlatform::Netease);
    let quality_raw: String = row.try_get("quality")?;
    let quality = Quality::from_str(&quality_raw).unwrap_or(Quality::Lossless);
    let last_run_at: Option<String> = row.try_get("last_run_at")?;
    let next_run_at: Option<String> = row.try_get("next_run_at")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    Ok(ScheduleTask {
        id: uuid::Uuid::parse_str(&row.try_get::<String, _>("id")?)
            .map_err(|error| AppError::Internal(error.to_string()))?,
        name: row.try_get("name")?,
        kind,
        platform,
        quality,
        cron: row.try_get("cron")?,
        save_path: row.try_get("save_path")?,
        playlist_input: row.try_get("playlist_input")?,
        chart_name: row.try_get("chart_name")?,
        enabled: int_to_bool(row.try_get::<i64, _>("enabled")?),
        last_run_at: parse_timestamp(last_run_at.as_deref()),
        next_run_at: parse_timestamp(next_run_at.as_deref()),
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的 created_at".to_string()))?,
        updated_at: parse_timestamp(Some(&updated_at)).unwrap_or_else(chrono::Local::now),
    })
}

fn map_run(row: sqlx::sqlite::SqliteRow) -> Result<ScheduleRun> {
    let started_at: String = row.try_get("started_at")?;
    let finished_at: Option<String> = row.try_get("finished_at")?;
    Ok(ScheduleRun {
        id: uuid::Uuid::parse_str(&row.try_get::<String, _>("id")?)
            .map_err(|error| AppError::Internal(error.to_string()))?,
        schedule_id: uuid::Uuid::parse_str(&row.try_get::<String, _>("schedule_id")?)
            .map_err(|error| AppError::Internal(error.to_string()))?,
        task_name: row.try_get("task_name")?,
        started_at: parse_timestamp(Some(&started_at))
            .ok_or_else(|| AppError::Internal("无效的 started_at".to_string()))?,
        finished_at: parse_timestamp(finished_at.as_deref()),
        success: int_to_bool(row.try_get::<i64, _>("success")?),
        message: row.try_get("message")?,
        downloaded: row.try_get::<i64, _>("downloaded")? as u32,
        skipped: row.try_get::<i64, _>("skipped")? as u32,
        failed: row.try_get::<i64, _>("failed")? as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn schedule_crud_and_runs() {
        let db = Database::connect_memory().await.unwrap();
        let repo = ScheduleRepo::new(db);
        let mut task = ScheduleTask::new("每日推荐下载", TaskKind::DailyRecommend);
        task.save_path = Some("{download_root}/每日推荐/{date}".to_string());
        repo.insert(&task).await.unwrap();

        let loaded = repo.get(&task.id.to_string()).await.unwrap().unwrap();
        assert_eq!(loaded.name, "每日推荐下载");
        assert_eq!(loaded.kind, TaskKind::DailyRecommend);
        assert_eq!(loaded.quality, Quality::Lossless);

        task.enabled = false;
        repo.update(&task).await.unwrap();
        assert!(repo.list_enabled().await.unwrap().is_empty());

        let mut run = ScheduleRun::new(&task);
        repo.insert_run(&run).await.unwrap();
        run.finished_at = Some(chrono::Local::now());
        run.success = true;
        run.message = "ok".to_string();
        run.downloaded = 3;
        repo.update_run(&run).await.unwrap();

        let runs = repo.list_runs_for(&task.id.to_string(), 20).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].success);
        assert_eq!(runs[0].downloaded, 3);

        assert!(repo.delete(&task.id.to_string()).await.unwrap());
        assert!(
            repo.list_runs(20).await.unwrap().is_empty(),
            "runs cascade on delete"
        );
    }

    #[tokio::test]
    async fn allows_one_daily_recommend_per_platform() {
        let db = Database::connect_memory().await.unwrap();
        let repo = ScheduleRepo::new(db);
        let mut netease = ScheduleTask::new("每日推荐 · 网易云", TaskKind::DailyRecommend);
        netease.platform = MusicPlatform::Netease;
        netease.cron = "10 7 * * *".to_string();
        let mut qq = ScheduleTask::new("每日推荐 · QQ", TaskKind::DailyRecommend);
        qq.platform = MusicPlatform::QQMusic;
        qq.cron = "20 7 * * *".to_string();
        repo.insert(&netease).await.unwrap();
        repo.insert(&qq).await.unwrap();

        let tasks = repo.list().await.unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks
                .iter()
                .filter(|task| task.kind == TaskKind::DailyRecommend)
                .count(),
            2
        );
        assert!(tasks
            .iter()
            .any(|task| task.platform == MusicPlatform::QQMusic));
    }
}
