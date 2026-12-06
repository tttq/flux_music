//! Key/value application settings stored in SQLite.

use sqlx::Row;

use crate::{
    error::Result,
    storage::db::{now_string, Database},
};

#[derive(Debug, Clone)]
pub struct SettingsRepo {
    db: Database,
}

impl SettingsRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn get(&self, key: &str) -> Result<Option<String>> {
        let value = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.db.pool)
            .await?;
        Ok(value)
    }

    pub async fn set(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
            "#,
        )
        .bind(key)
        .bind(value)
        .bind(now_string())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM app_settings WHERE key = ?1")
            .bind(key)
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }

    pub async fn all(&self) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query("SELECT key, value FROM app_settings ORDER BY key")
            .fetch_all(&self.db.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("key")?, row.try_get("value")?)))
            .collect()
    }
}

pub const KEY_LAST_SOURCE_SYNC: &str = "source.last_sync_at";
pub const KEY_LAST_SOURCE_SYNC_REPORT: &str = "source.last_sync_report";
pub const KEY_LAST_SOURCE_ERROR: &str = "source.last_error";
pub const KEY_LAST_BACKUP_AT: &str = "backup.last_at";
/// Set after the one-time upgrade seed from completed tasks.  Its presence
/// prevents a user-cleared index from being repopulated on the next restart.
pub const KEY_MUSIC_INDEX_INITIALIZED: &str = "music.index_initialized";

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_roundtrip() {
        let db = Database::connect_memory().await.unwrap();
        let repo = SettingsRepo::new(db);
        assert!(repo.get("missing").await.unwrap().is_none());
        repo.set("a", "1").await.unwrap();
        repo.set("a", "2").await.unwrap();
        assert_eq!(repo.get("a").await.unwrap().as_deref(), Some("2"));
        assert_eq!(repo.all().await.unwrap().len(), 1);
        repo.delete("a").await.unwrap();
        assert!(repo.get("a").await.unwrap().is_none());
    }
}
