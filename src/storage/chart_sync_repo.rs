//! Persisted per-chart sync state.
//!
//! The playlist snapshot itself lives in `playlists.tracks_json`; this table
//! only records which official issue has already been applied so the sync
//! worker can tell "QQ 已经换榜" from "还是同一期".

use chrono::{DateTime, Local};
use sqlx::Row;

use crate::{
    core::MusicPlatform,
    error::Result,
    storage::db::{parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone, PartialEq)]
pub struct ChartSyncState {
    pub platform: MusicPlatform,
    pub remote_id: String,
    pub title: String,
    /// Published issue, e.g. `2026-12-15` or `2026_50`.
    pub period: String,
    pub update_time: String,
    pub last_checked_at: Option<DateTime<Local>>,
    pub last_synced_at: Option<DateTime<Local>>,
    pub last_error: Option<String>,
}

impl ChartSyncState {
    pub fn new(platform: MusicPlatform, remote_id: impl Into<String>) -> Self {
        Self {
            platform,
            remote_id: remote_id.into(),
            title: String::new(),
            period: String::new(),
            update_time: String::new(),
            last_checked_at: None,
            last_synced_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChartSyncRepo {
    db: Database,
}

impl ChartSyncRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn get(
        &self,
        platform: MusicPlatform,
        remote_id: &str,
    ) -> Result<Option<ChartSyncState>> {
        let row = sqlx::query("SELECT * FROM chart_sync WHERE platform = ?1 AND remote_id = ?2")
            .bind(platform.key())
            .bind(remote_id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_state).transpose()
    }

    pub async fn upsert(&self, state: &ChartSyncState) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO chart_sync
                (platform, remote_id, title, period, update_time,
                 last_checked_at, last_synced_at, last_error)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(platform, remote_id) DO UPDATE SET
                title = excluded.title,
                period = excluded.period,
                update_time = excluded.update_time,
                last_checked_at = excluded.last_checked_at,
                last_synced_at = excluded.last_synced_at,
                last_error = excluded.last_error
            "#,
        )
        .bind(state.platform.key())
        .bind(&state.remote_id)
        .bind(&state.title)
        .bind(&state.period)
        .bind(&state.update_time)
        .bind(state.last_checked_at.map(timestamp))
        .bind(state.last_synced_at.map(timestamp))
        .bind(&state.last_error)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }
}

fn map_state(row: sqlx::sqlite::SqliteRow) -> Result<ChartSyncState> {
    let platform: String = row.try_get("platform")?;
    Ok(ChartSyncState {
        platform: platform.parse().unwrap_or(MusicPlatform::QQMusic),
        remote_id: row.try_get("remote_id")?,
        title: row.try_get("title")?,
        period: row.try_get("period")?,
        update_time: row.try_get("update_time")?,
        last_checked_at: parse_timestamp(row.try_get::<Option<&str>, _>("last_checked_at")?),
        last_synced_at: parse_timestamp(row.try_get::<Option<&str>, _>("last_synced_at")?),
        last_error: row.try_get("last_error")?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upserts_and_reads_issue() {
        let db = Database::connect_memory().await.unwrap();
        let repo = ChartSyncRepo::new(db);
        let mut state = ChartSyncState::new(MusicPlatform::QQMusic, "26");
        state.title = "热歌榜".to_string();
        state.period = "2026-12-15".to_string();
        state.update_time = "2026-12-15".to_string();
        state.last_synced_at = Some(Local::now());
        repo.upsert(&state).await.unwrap();

        let loaded = repo
            .get(MusicPlatform::QQMusic, "26")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.period, "2026-12-15");
        assert_eq!(loaded.title, "热歌榜");
        assert!(loaded.last_synced_at.is_some());

        state.period = "2026-12-16".to_string();
        repo.upsert(&state).await.unwrap();
        let loaded = repo
            .get(MusicPlatform::QQMusic, "26")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.period, "2026-12-16");
    }
}
