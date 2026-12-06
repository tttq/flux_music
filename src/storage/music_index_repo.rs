//! Persistent music index: one row per normalized song + quality + file.
//!
//! Unlike `download_tasks`, this table is a library catalog.  Clearing task
//! history does not remove it, and a completed task can be reconstructed from
//! it without contacting any provider.

use std::{path::Path, str::FromStr};

use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{
    core::{Quality, Track},
    error::{AppError, Result},
    storage::db::{now_string, Database},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MusicIndexEntry {
    pub song_key: String,
    pub quality: Quality,
    pub platform: String,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub path: String,
    pub file_size: u64,
    pub ext: String,
    pub duration_secs: u32,
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
}

impl MusicIndexEntry {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        song_key: impl Into<String>,
        quality: Quality,
        platform: impl Into<String>,
        track_id: impl Into<String>,
        title: impl Into<String>,
        artist: impl Into<String>,
        album: impl Into<String>,
        path: impl Into<String>,
        file_size: u64,
        ext: impl Into<String>,
        duration_secs: u32,
        source: impl Into<String>,
    ) -> Self {
        let now = now_string();
        Self {
            song_key: song_key.into(),
            quality,
            platform: platform.into(),
            track_id: track_id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            path: path.into(),
            file_size,
            ext: ext.into(),
            duration_secs,
            source: source.into(),
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// Builds an entry from a completed/downloaded track.
    pub fn from_track(
        track: &Track,
        quality: Quality,
        path: &Path,
        file_size: u64,
        source: impl Into<String>,
    ) -> Self {
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        Self::new(
            track.match_key(),
            quality,
            track.platform.key(),
            &track.id,
            &track.title,
            &track.artist,
            &track.album,
            path.to_string_lossy().to_string(),
            file_size,
            ext,
            track.duration_secs,
            source,
        )
    }
}

#[derive(Debug, Clone)]
pub struct MusicIndexRepo {
    db: Database,
}

impl MusicIndexRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn all(&self) -> Result<Vec<MusicIndexEntry>> {
        let rows = sqlx::query("SELECT * FROM music_index ORDER BY artist, album, title, quality")
            .fetch_all(&self.db.pool)
            .await?;
        rows.into_iter().map(map_entry).collect()
    }

    pub async fn find(&self, song_key: &str, quality: Quality) -> Result<Option<MusicIndexEntry>> {
        let row =
            sqlx::query("SELECT * FROM music_index WHERE song_key = ?1 AND quality = ?2 LIMIT 1")
                .bind(song_key)
                .bind(quality.key())
                .fetch_optional(&self.db.pool)
                .await?;
        row.map(map_entry).transpose()
    }

    pub async fn best_for_song(&self, song_key: &str) -> Result<Option<MusicIndexEntry>> {
        let rows = sqlx::query("SELECT * FROM music_index WHERE song_key = ?1")
            .bind(song_key)
            .fetch_all(&self.db.pool)
            .await?;
        let mut entries = rows
            .into_iter()
            .map(map_entry)
            .collect::<Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.quality.rank()));
        Ok(entries.into_iter().next())
    }

    pub async fn count(&self) -> Result<u64> {
        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM music_index")
            .fetch_one(&self.db.pool)
            .await?;
        Ok(count.max(0) as u64)
    }

    pub async fn upsert(&self, entry: &MusicIndexEntry) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO music_index
                (song_key, quality, platform, track_id, title, artist, album, path,
                 file_size, ext, duration_secs, source, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            ON CONFLICT(song_key, quality) DO UPDATE SET
                platform = excluded.platform,
                track_id = excluded.track_id,
                title = excluded.title,
                artist = excluded.artist,
                album = excluded.album,
                path = excluded.path,
                file_size = excluded.file_size,
                ext = excluded.ext,
                duration_secs = excluded.duration_secs,
                source = excluded.source,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&entry.song_key)
        .bind(entry.quality.key())
        .bind(&entry.platform)
        .bind(&entry.track_id)
        .bind(&entry.title)
        .bind(&entry.artist)
        .bind(&entry.album)
        .bind(&entry.path)
        .bind(entry.file_size as i64)
        .bind(&entry.ext)
        .bind(entry.duration_secs as i64)
        .bind(&entry.source)
        .bind(&entry.created_at)
        .bind(&entry.updated_at)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    /// Replaces the whole table in one transaction.  Used by the "rebuild
    /// index" action; a scan failure must never leave a half-written catalog.
    pub async fn replace_all(&self, entries: &[MusicIndexEntry]) -> Result<usize> {
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("DELETE FROM music_index")
            .execute(&mut *tx)
            .await?;
        for entry in entries {
            sqlx::query(
                r#"
                INSERT INTO music_index
                    (song_key, quality, platform, track_id, title, artist, album, path,
                     file_size, ext, duration_secs, source, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                ON CONFLICT(song_key, quality) DO UPDATE SET
                    platform = excluded.platform,
                    track_id = excluded.track_id,
                    title = excluded.title,
                    artist = excluded.artist,
                    album = excluded.album,
                    path = excluded.path,
                    file_size = excluded.file_size,
                    ext = excluded.ext,
                    duration_secs = excluded.duration_secs,
                    source = excluded.source,
                    updated_at = excluded.updated_at
                "#,
            )
            .bind(&entry.song_key)
            .bind(entry.quality.key())
            .bind(&entry.platform)
            .bind(&entry.track_id)
            .bind(&entry.title)
            .bind(&entry.artist)
            .bind(&entry.album)
            .bind(&entry.path)
            .bind(entry.file_size as i64)
            .bind(&entry.ext)
            .bind(entry.duration_secs as i64)
            .bind(&entry.source)
            .bind(&entry.created_at)
            .bind(&entry.updated_at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(entries.len())
    }

    pub async fn clear(&self) -> Result<u64> {
        let result = sqlx::query("DELETE FROM music_index")
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }

    pub async fn delete_by_id(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM music_index WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }

    pub async fn id_for(&self, song_key: &str, quality: Quality) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT id FROM music_index WHERE song_key = ?1 AND quality = ?2 LIMIT 1",
        )
        .bind(song_key)
        .bind(quality.key())
        .fetch_optional(&self.db.pool)
        .await?)
    }

    pub async fn delete_by_song_quality(&self, song_key: &str, quality: Quality) -> Result<()> {
        sqlx::query("DELETE FROM music_index WHERE song_key = ?1 AND quality = ?2")
            .bind(song_key)
            .bind(quality.key())
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }
}

fn map_entry(row: sqlx::sqlite::SqliteRow) -> Result<MusicIndexEntry> {
    let quality: String = row.try_get("quality")?;
    let quality = Quality::from_str(&quality)
        .map_err(|_| AppError::internal(format!("music_index 中存在未知音质：{quality}")))?;
    Ok(MusicIndexEntry {
        song_key: row.try_get("song_key")?,
        quality,
        platform: row.try_get("platform")?,
        track_id: row.try_get("track_id")?,
        title: row.try_get("title")?,
        artist: row.try_get("artist")?,
        album: row.try_get("album")?,
        path: row.try_get("path")?,
        file_size: row.try_get::<i64, _>("file_size")?.max(0) as u64,
        ext: row.try_get("ext")?,
        duration_secs: row.try_get::<i64, _>("duration_secs")?.max(0) as u32,
        source: row.try_get("source")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MusicPlatform;

    fn entry(title: &str, quality: Quality, path: &str) -> MusicIndexEntry {
        let track = Track::new("1", MusicPlatform::Netease, title, "周杰伦");
        MusicIndexEntry::from_track(&track, quality, Path::new(path), 123, "download")
    }

    #[tokio::test]
    async fn upserts_finds_and_clears() {
        let db = Database::connect_memory().await.unwrap();
        let repo = MusicIndexRepo::new(db);
        let lossless = entry("晴天", Quality::Lossless, "/music/晴天.flac");
        repo.upsert(&lossless).await.unwrap();
        let found = repo
            .find(&lossless.song_key, Quality::Lossless)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.title, "晴天");
        assert_eq!(found.file_size, 123);
        assert!(repo
            .find(&lossless.song_key, Quality::High)
            .await
            .unwrap()
            .is_none());

        let high = entry("晴天", Quality::High, "/music/晴天.mp3");
        repo.upsert(&high).await.unwrap();
        assert_eq!(repo.count().await.unwrap(), 2);
        let best = repo
            .best_for_song(&lossless.song_key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(best.quality, Quality::Lossless);

        repo.upsert(&entry("晴天", Quality::Lossless, "/music/新晴天.flac"))
            .await
            .unwrap();
        assert_eq!(repo.count().await.unwrap(), 2);
        let found = repo
            .find(&lossless.song_key, Quality::Lossless)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.path, "/music/新晴天.flac");

        assert_eq!(repo.clear().await.unwrap(), 2);
        assert_eq!(repo.count().await.unwrap(), 0);
    }
}
