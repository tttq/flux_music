//! Application event log used for sync/test/download history.

use sqlx::Row;

use crate::{
    error::Result,
    storage::db::{now_string, Database},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub id: i64,
    pub level: String,
    pub category: String,
    pub message: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct EventRepo {
    db: Database,
}

impl EventRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn add(&self, level: &str, category: &str, message: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO events (level, category, message, created_at) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(level)
        .bind(category)
        .bind(message)
        .bind(now_string())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list(&self, limit: u32) -> Result<Vec<EventRecord>> {
        let rows = sqlx::query(
            "SELECT id, level, category, message, created_at FROM events ORDER BY id DESC LIMIT ?1",
        )
        .bind(limit as i64)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(EventRecord {
                    id: row.try_get("id")?,
                    level: row.try_get("level")?,
                    category: row.try_get("category")?,
                    message: row.try_get("message")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    pub async fn prune(&self, keep: u32) -> Result<u64> {
        let result = sqlx::query(
            "DELETE FROM events WHERE id NOT IN (SELECT id FROM events ORDER BY id DESC LIMIT ?1)",
        )
        .bind(keep as i64)
        .execute(&self.db.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn events_are_listed_newest_first() {
        let db = Database::connect_memory().await.unwrap();
        let repo = EventRepo::new(db);
        repo.add("info", "download", "first").await.unwrap();
        repo.add("error", "source", "second").await.unwrap();
        let events = repo.list(10).await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].message, "second");
        assert_eq!(events[1].level, "info");
    }
}
