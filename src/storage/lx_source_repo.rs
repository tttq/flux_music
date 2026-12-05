//! LX source and version persistence.

use std::str::FromStr;

use sqlx::Row;

use crate::{
    core::{HealthReport, LxSource, LxSourceVersion, Quality, SourceKind, SourceStatus},
    error::{AppError, Result},
    storage::db::{bool_to_int, int_to_bool, parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone)]
pub struct LxSourceRepo {
    db: Database,
}

impl LxSourceRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn upsert(&self, source: &LxSource) -> Result<()> {
        let qualities = serde_json::to_string(&source.supported_qualities)?;
        sqlx::query(
            r#"
            INSERT INTO lx_sources
                (id, name, version, author, description, homepage, kind, status,
                 supported_qualities, script_path, script_hash, is_enabled,
                 last_tested_at, last_score, consecutive_failures, priority,
                 created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                version = excluded.version,
                author = excluded.author,
                description = excluded.description,
                homepage = excluded.homepage,
                kind = excluded.kind,
                supported_qualities = excluded.supported_qualities,
                script_path = excluded.script_path,
                script_hash = excluded.script_hash,
                priority = excluded.priority,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&source.id)
        .bind(&source.name)
        .bind(&source.version)
        .bind(&source.author)
        .bind(&source.description)
        .bind(&source.homepage)
        .bind(source.kind.key())
        .bind(source.status.key())
        .bind(qualities)
        .bind(&source.script_path)
        .bind(&source.script_hash)
        .bind(bool_to_int(source.is_enabled))
        .bind(source.last_tested_at.map(timestamp))
        .bind(source.last_score)
        .bind(source.consecutive_failures as i64)
        .bind(source.priority)
        .bind(timestamp(source.created_at))
        .bind(timestamp(source.updated_at))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<LxSource>> {
        let rows =
            sqlx::query("SELECT * FROM lx_sources ORDER BY kind ASC, priority DESC, name ASC")
                .fetch_all(&self.db.pool)
                .await?;
        rows.into_iter().map(map_source).collect()
    }

    pub async fn list_usable(&self) -> Result<Vec<LxSource>> {
        let mut sources = self.list().await?;
        sources.retain(LxSource::is_usable);
        sources.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(sources)
    }

    pub async fn get(&self, id: &str) -> Result<Option<LxSource>> {
        let row = sqlx::query("SELECT * FROM lx_sources WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_source).transpose()
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let status = if enabled {
            SourceStatus::Unknown.key()
        } else {
            SourceStatus::Disabled.key()
        };
        sqlx::query(
            "UPDATE lx_sources SET is_enabled = ?2, status = ?3, updated_at = ?4 WHERE id = ?1",
        )
        .bind(id)
        .bind(bool_to_int(enabled))
        .bind(status)
        .bind(timestamp(chrono::Local::now()))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn record_test(&self, report: &HealthReport) -> Result<()> {
        let failures = if report.passed {
            0
        } else {
            let current: Option<i64> =
                sqlx::query_scalar("SELECT consecutive_failures FROM lx_sources WHERE id = ?1")
                    .bind(&report.source_id)
                    .fetch_optional(&self.db.pool)
                    .await?;
            current.unwrap_or(0) + 1
        };
        sqlx::query(
            r#"
            UPDATE lx_sources SET
                status = ?2, last_score = ?3, last_tested_at = ?4,
                consecutive_failures = ?5, updated_at = ?6
            WHERE id = ?1
            "#,
        )
        .bind(&report.source_id)
        .bind(report.status().key())
        .bind(report.score)
        .bind(timestamp(report.tested_at))
        .bind(failures)
        .bind(timestamp(chrono::Local::now()))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn update_status(
        &self,
        id: &str,
        status: SourceStatus,
        score: Option<f64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE lx_sources SET status = ?2, last_score = ?3, updated_at = ?4 WHERE id = ?1",
        )
        .bind(id)
        .bind(status.key())
        .bind(score)
        .bind(timestamp(chrono::Local::now()))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM lx_sources WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Inserts a version, ignoring duplicates by script hash. Returns its id.
    pub async fn insert_version(&self, version: &LxSourceVersion) -> Result<i64> {
        sqlx::query(
            r#"
            INSERT INTO lx_source_versions
                (source_id, version, script_path, script_hash, score, passed, is_current,
                 note, created_at, tested_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(source_id, script_hash) DO UPDATE SET
                version = excluded.version,
                script_path = excluded.script_path
            "#,
        )
        .bind(&version.source_id)
        .bind(&version.version)
        .bind(&version.script_path)
        .bind(&version.script_hash)
        .bind(version.score)
        .bind(bool_to_int(version.passed))
        .bind(bool_to_int(version.is_current))
        .bind(&version.note)
        .bind(timestamp(version.created_at))
        .bind(version.tested_at.map(timestamp))
        .execute(&self.db.pool)
        .await?;
        let id: i64 = sqlx::query_scalar(
            "SELECT id FROM lx_source_versions WHERE source_id = ?1 AND script_hash = ?2",
        )
        .bind(&version.source_id)
        .bind(&version.script_hash)
        .fetch_one(&self.db.pool)
        .await?;
        Ok(id)
    }

    pub async fn list_versions(&self, source_id: &str, limit: u32) -> Result<Vec<LxSourceVersion>> {
        let rows = sqlx::query(
            "SELECT * FROM lx_source_versions WHERE source_id = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
        )
        .bind(source_id)
        .bind(limit as i64)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_version).collect()
    }

    pub async fn get_version(&self, id: i64) -> Result<Option<LxSourceVersion>> {
        let row = sqlx::query("SELECT * FROM lx_source_versions WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_version).transpose()
    }

    pub async fn set_current(&self, source_id: &str, version_id: i64) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("UPDATE lx_source_versions SET is_current = 0 WHERE source_id = ?1")
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE lx_source_versions SET is_current = 1 WHERE id = ?1 AND source_id = ?2",
        )
        .bind(version_id)
        .bind(source_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_version_test(
        &self,
        version_id: i64,
        score: f64,
        passed: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE lx_source_versions SET score = ?2, passed = ?3, tested_at = ?4 WHERE id = ?1",
        )
        .bind(version_id)
        .bind(score)
        .bind(bool_to_int(passed))
        .bind(timestamp(chrono::Local::now()))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    /// Deletes old non-current versions, keeping `keep` newest records.
    pub async fn prune_versions(&self, source_id: &str, keep: u32) -> Result<u64> {
        let result = sqlx::query(
            r#"
            DELETE FROM lx_source_versions
            WHERE source_id = ?1
              AND is_current = 0
              AND id NOT IN (
                  SELECT id FROM lx_source_versions
                  WHERE source_id = ?1
                  ORDER BY created_at DESC, id DESC
                  LIMIT ?2
              )
            "#,
        )
        .bind(source_id)
        .bind(keep as i64)
        .execute(&self.db.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

fn map_source(row: sqlx::sqlite::SqliteRow) -> Result<LxSource> {
    let kind_raw: String = row.try_get("kind")?;
    let kind = match kind_raw.as_str() {
        "official" => SourceKind::Official,
        "custom" => SourceKind::Custom,
        _ => SourceKind::Repo,
    };
    let status_raw: String = row.try_get("status")?;
    let status = match status_raw.as_str() {
        "available" => SourceStatus::Available,
        "degraded" => SourceStatus::Degraded,
        "unavailable" => SourceStatus::Unavailable,
        "disabled" => SourceStatus::Disabled,
        _ => SourceStatus::Unknown,
    };
    let qualities_raw: String = row.try_get("supported_qualities")?;
    let qualities: Vec<String> = serde_json::from_str(&qualities_raw).unwrap_or_default();
    let supported_qualities = qualities
        .iter()
        .filter_map(|value| Quality::from_str(value).ok())
        .collect();
    let last_tested_at: Option<String> = row.try_get("last_tested_at")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    Ok(LxSource {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        version: row.try_get("version")?,
        author: row.try_get("author")?,
        description: row.try_get("description")?,
        homepage: row.try_get("homepage")?,
        kind,
        status,
        supported_qualities,
        script_path: row.try_get("script_path")?,
        script_hash: row.try_get("script_hash")?,
        is_enabled: int_to_bool(row.try_get::<i64, _>("is_enabled")?),
        last_tested_at: parse_timestamp(last_tested_at.as_deref()),
        last_score: row.try_get("last_score")?,
        consecutive_failures: row.try_get::<i64, _>("consecutive_failures")? as u32,
        priority: row.try_get("priority")?,
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的 created_at".to_string()))?,
        updated_at: parse_timestamp(Some(&updated_at)).unwrap_or_else(chrono::Local::now),
    })
}

fn map_version(row: sqlx::sqlite::SqliteRow) -> Result<LxSourceVersion> {
    let created_at: String = row.try_get("created_at")?;
    let tested_at: Option<String> = row.try_get("tested_at")?;
    Ok(LxSourceVersion {
        id: row.try_get("id")?,
        source_id: row.try_get("source_id")?,
        version: row.try_get("version")?,
        script_path: row.try_get("script_path")?,
        script_hash: row.try_get("script_hash")?,
        score: row.try_get("score")?,
        passed: int_to_bool(row.try_get::<i64, _>("passed")?),
        is_current: int_to_bool(row.try_get::<i64, _>("is_current")?),
        note: row.try_get("note")?,
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的 created_at".to_string()))?,
        tested_at: parse_timestamp(tested_at.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_source() -> LxSource {
        let now = chrono::Local::now();
        LxSource {
            id: "demo".to_string(),
            name: "示例音源".to_string(),
            version: "1.0.0".to_string(),
            author: "tester".to_string(),
            description: "demo".to_string(),
            homepage: None,
            kind: SourceKind::Repo,
            status: SourceStatus::Unknown,
            supported_qualities: vec![Quality::High, Quality::Lossless],
            script_path: "/tmp/demo.js".to_string(),
            script_hash: "hash1".to_string(),
            is_enabled: true,
            last_tested_at: None,
            last_score: None,
            consecutive_failures: 0,
            priority: 0,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn source_and_version_lifecycle() {
        let db = Database::connect_memory().await.unwrap();
        let repo = LxSourceRepo::new(db);
        let source = sample_source();
        repo.upsert(&source).await.unwrap();
        let loaded = repo.get("demo").await.unwrap().unwrap();
        assert_eq!(loaded.name, "示例音源");
        assert_eq!(loaded.supported_qualities.len(), 2);

        let mut version = LxSourceVersion {
            id: 0,
            source_id: "demo".to_string(),
            version: "1.0.0".to_string(),
            script_path: "/tmp/demo.js".to_string(),
            script_hash: "hash1".to_string(),
            score: Some(90.0),
            passed: true,
            is_current: true,
            note: String::new(),
            created_at: chrono::Local::now(),
            tested_at: Some(chrono::Local::now()),
        };
        let id = repo.insert_version(&version).await.unwrap();
        let same_id = repo.insert_version(&version).await.unwrap();
        assert_eq!(id, same_id, "same hash must not duplicate");
        repo.set_current("demo", id).await.unwrap();

        version.script_hash = "hash2".to_string();
        version.version = "1.0.1".to_string();
        let second = repo.insert_version(&version).await.unwrap();
        repo.set_current("demo", second).await.unwrap();
        let versions = repo.list_versions("demo", 10).await.unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(
            versions.iter().filter(|version| version.is_current).count(),
            1
        );

        let report = HealthReport::evaluate("demo", true, 1.0, 1.0, 1.0, 500, 0.8);
        repo.record_test(&report).await.unwrap();
        let loaded = repo.get("demo").await.unwrap().unwrap();
        assert_eq!(loaded.status, SourceStatus::Available);
        assert!(loaded.last_score.unwrap() > 90.0);
        assert_eq!(loaded.consecutive_failures, 0);

        let failures = HealthReport::failed("demo", "boom", 100);
        repo.record_test(&failures).await.unwrap();
        let loaded = repo.get("demo").await.unwrap().unwrap();
        assert_eq!(loaded.status, SourceStatus::Unavailable);
        assert_eq!(loaded.consecutive_failures, 1);
    }

    #[tokio::test]
    async fn pruning_keeps_current_version() {
        let db = Database::connect_memory().await.unwrap();
        let repo = LxSourceRepo::new(db);
        repo.upsert(&sample_source()).await.unwrap();
        let mut ids = Vec::new();
        for index in 0..5 {
            let version = LxSourceVersion {
                id: 0,
                source_id: "demo".to_string(),
                version: format!("1.0.{index}"),
                script_path: format!("/tmp/demo{index}.js"),
                script_hash: format!("hash{index}"),
                score: None,
                passed: false,
                is_current: false,
                note: String::new(),
                created_at: chrono::Local::now() + chrono::Duration::seconds(index as i64),
                tested_at: None,
            };
            ids.push(repo.insert_version(&version).await.unwrap());
        }
        repo.set_current("demo", ids[0]).await.unwrap();
        let deleted = repo.prune_versions("demo", 2).await.unwrap();
        assert!(deleted >= 2);
        let versions = repo.list_versions("demo", 10).await.unwrap();
        assert!(
            versions.len() <= 3,
            "current + 2 kept, got {}",
            versions.len()
        );
        assert!(versions.iter().any(|version| version.is_current));
    }
}
