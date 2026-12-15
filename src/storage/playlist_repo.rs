//! Persisted account and imported playlist snapshots.

use std::str::FromStr;

use sqlx::{Row, Sqlite, Transaction};

use crate::{
    core::{MusicPlatform, PlaylistOrigin, PlaylistSummary, SavedPlaylist, Track},
    error::{AppError, Result},
    storage::db::{bool_to_int, int_to_bool, parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone)]
pub struct PlaylistRepo {
    db: Database,
}

impl PlaylistRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn upsert(&self, playlist: &SavedPlaylist) -> Result<SavedPlaylist> {
        let tracks_json = serde_json::to_string(&playlist.tracks)
            .map_err(|error| AppError::internal(format!("序列化歌单歌曲失败：{error}")))?;
        sqlx::query(
            r#"
            INSERT INTO playlists
                (id, platform, remote_id, name, cover_url, creator, description,
                 track_count, origin, account_id, subscribed, tracks_json,
                 last_synced_at, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            ON CONFLICT(platform, remote_id, origin, account_id) DO UPDATE SET
                name = excluded.name,
                cover_url = excluded.cover_url,
                creator = excluded.creator,
                description = excluded.description,
                track_count = excluded.track_count,
                subscribed = excluded.subscribed,
                tracks_json = excluded.tracks_json,
                last_synced_at = excluded.last_synced_at,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&playlist.id)
        .bind(playlist.platform.key())
        .bind(&playlist.remote_id)
        .bind(&playlist.name)
        .bind(&playlist.cover_url)
        .bind(&playlist.creator)
        .bind(&playlist.description)
        .bind(playlist.track_count as i64)
        .bind(playlist.origin.key())
        .bind(&playlist.account_id)
        .bind(bool_to_int(playlist.subscribed))
        .bind(&tracks_json)
        .bind(playlist.last_synced_at.map(timestamp))
        .bind(timestamp(playlist.created_at))
        .bind(timestamp(playlist.updated_at))
        .execute(&self.db.pool)
        .await?;
        self.find_unique(
            playlist.platform,
            &playlist.remote_id,
            playlist.origin,
            &playlist.account_id,
        )
        .await?
        .ok_or_else(|| AppError::internal("保存歌单后无法读取"))
    }

    pub async fn get(&self, id: &str) -> Result<Option<SavedPlaylist>> {
        let row = sqlx::query("SELECT * FROM playlists WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_playlist).transpose()
    }

    pub async fn find_unique(
        &self,
        platform: MusicPlatform,
        remote_id: &str,
        origin: PlaylistOrigin,
        account_id: &str,
    ) -> Result<Option<SavedPlaylist>> {
        let row = sqlx::query(
            r#"SELECT * FROM playlists
               WHERE platform = ?1 AND remote_id = ?2 AND origin = ?3 AND account_id = ?4"#,
        )
        .bind(platform.key())
        .bind(remote_id)
        .bind(origin.key())
        .bind(account_id)
        .fetch_optional(&self.db.pool)
        .await?;
        row.map(map_playlist).transpose()
    }

    pub async fn list(
        &self,
        origin: PlaylistOrigin,
        platform: Option<MusicPlatform>,
        limit: u32,
    ) -> Result<Vec<SavedPlaylist>> {
        let limit = limit.clamp(1, 500) as i64;
        let rows = match platform {
            Some(platform) => {
                sqlx::query(
                    r#"SELECT * FROM playlists WHERE origin = ?1 AND platform = ?2
                       ORDER BY updated_at DESC LIMIT ?3"#,
                )
                .bind(origin.key())
                .bind(platform.key())
                .bind(limit)
                .fetch_all(&self.db.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"SELECT * FROM playlists WHERE origin = ?1
                       ORDER BY updated_at DESC LIMIT ?2"#,
                )
                .bind(origin.key())
                .bind(limit)
                .fetch_all(&self.db.pool)
                .await?
            }
        };
        rows.into_iter().map(map_playlist).collect()
    }

    /// 兼容层列出用户能看到的全部本地歌单（导入歌单 + 账号歌单）。
    pub async fn list_all(&self, limit: u32) -> Result<Vec<SavedPlaylist>> {
        let limit = limit.clamp(1, 500) as i64;
        let rows = sqlx::query(
            r#"SELECT * FROM playlists
               ORDER BY updated_at DESC LIMIT ?1"#,
        )
        .bind(limit)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_playlist).collect()
    }

    pub async fn list_for_account(
        &self,
        platform: MusicPlatform,
        account_id: &str,
    ) -> Result<Vec<SavedPlaylist>> {
        let rows = sqlx::query(
            r#"SELECT * FROM playlists
               WHERE origin = 'account' AND platform = ?1 AND account_id = ?2
               ORDER BY subscribed ASC, updated_at DESC"#,
        )
        .bind(platform.key())
        .bind(account_id)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_playlist).collect()
    }

    /// Replaces the cached account playlist list atomically. A failed upstream
    /// fetch must never call this method, so existing rows stay available.
    pub async fn replace_account(
        &self,
        platform: MusicPlatform,
        account_id: &str,
        summaries: &[PlaylistSummary],
    ) -> Result<Vec<SavedPlaylist>> {
        let mut tx = self.db.pool.begin().await?;
        sqlx::query(
            "DELETE FROM playlists WHERE origin = 'account' AND platform = ?1 AND account_id = ?2",
        )
        .bind(platform.key())
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
        for summary in summaries {
            let playlist = SavedPlaylist::from_summary(summary, account_id);
            insert_playlist(&mut tx, &playlist).await?;
        }
        tx.commit().await?;
        self.list_for_account(platform, account_id).await
    }

    pub async fn delete(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM playlists WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn delete_account_playlists(
        &self,
        platform: MusicPlatform,
        account_id: &str,
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM playlists WHERE origin = 'account' AND platform = ?1 AND account_id = ?2",
        )
        .bind(platform.key())
        .bind(account_id)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn counts(&self) -> Result<(u64, u64)> {
        let account: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM playlists WHERE origin = 'account'")
                .fetch_one(&self.db.pool)
                .await?;
        let imported: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM playlists WHERE origin = 'imported'")
                .fetch_one(&self.db.pool)
                .await?;
        Ok((account as u64, imported as u64))
    }
}

async fn insert_playlist(tx: &mut Transaction<'_, Sqlite>, playlist: &SavedPlaylist) -> Result<()> {
    let tracks_json = serde_json::to_string(&playlist.tracks)
        .map_err(|error| AppError::internal(format!("序列化歌单歌曲失败：{error}")))?;
    sqlx::query(
        r#"
        INSERT INTO playlists
            (id, platform, remote_id, name, cover_url, creator, description,
             track_count, origin, account_id, subscribed, tracks_json,
             last_synced_at, created_at, updated_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        ON CONFLICT(platform, remote_id, origin, account_id) DO UPDATE SET
            name = excluded.name,
            cover_url = excluded.cover_url,
            creator = excluded.creator,
            description = excluded.description,
            track_count = excluded.track_count,
            subscribed = excluded.subscribed,
            tracks_json = excluded.tracks_json,
            last_synced_at = excluded.last_synced_at,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(&playlist.id)
    .bind(playlist.platform.key())
    .bind(&playlist.remote_id)
    .bind(&playlist.name)
    .bind(&playlist.cover_url)
    .bind(&playlist.creator)
    .bind(&playlist.description)
    .bind(playlist.track_count as i64)
    .bind(playlist.origin.key())
    .bind(&playlist.account_id)
    .bind(bool_to_int(playlist.subscribed))
    .bind(&tracks_json)
    .bind(playlist.last_synced_at.map(timestamp))
    .bind(timestamp(playlist.created_at))
    .bind(timestamp(playlist.updated_at))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn map_playlist(row: sqlx::sqlite::SqliteRow) -> Result<SavedPlaylist> {
    let platform_raw: String = row.try_get("platform")?;
    let platform = MusicPlatform::from_str(&platform_raw)
        .map_err(|_| AppError::Internal(format!("数据库中存在未知平台：{platform_raw}")))?;
    let origin_raw: String = row.try_get("origin")?;
    let origin = PlaylistOrigin::from_key(&origin_raw)
        .ok_or_else(|| AppError::Internal(format!("数据库中存在未知歌单来源：{origin_raw}")))?;
    let tracks_json: String = row.try_get("tracks_json")?;
    let tracks: Vec<Track> = serde_json::from_str(&tracks_json)
        .map_err(|error| AppError::Internal(format!("歌单歌曲数据损坏：{error}")))?;
    let last_synced_at: Option<String> = row.try_get("last_synced_at")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    Ok(SavedPlaylist {
        id: row.try_get("id")?,
        platform,
        remote_id: row.try_get("remote_id")?,
        name: row.try_get("name")?,
        cover_url: row.try_get("cover_url")?,
        creator: row.try_get("creator")?,
        description: row.try_get("description")?,
        track_count: row.try_get::<i64, _>("track_count")? as u32,
        origin,
        account_id: row.try_get("account_id")?,
        subscribed: int_to_bool(row.try_get::<i64, _>("subscribed")?),
        tracks,
        last_synced_at: parse_timestamp(last_synced_at.as_deref()),
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的歌单 created_at".to_string()))?,
        updated_at: parse_timestamp(Some(&updated_at))
            .ok_or_else(|| AppError::Internal("无效的歌单 updated_at".to_string()))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(id: &str, name: &str) -> PlaylistSummary {
        let mut summary = PlaylistSummary::new(id, MusicPlatform::Netease, name);
        summary.creator = "我".to_string();
        summary.track_count = 2;
        summary.subscribed = id == "2";
        summary
    }

    #[tokio::test]
    async fn replaces_account_snapshot_and_keeps_imported_rows() {
        let db = Database::connect_memory().await.unwrap();
        let repo = PlaylistRepo::new(db);
        repo.replace_account(
            MusicPlatform::Netease,
            "account-1",
            &[summary("1", "我喜欢的音乐"), summary("2", "收藏的歌单")],
        )
        .await
        .unwrap();
        let rows = repo
            .list_for_account(MusicPlatform::Netease, "account-1")
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.subscribed));

        let playlist =
            crate::core::Playlist::new("99", MusicPlatform::Netease, "分享歌单").with_tracks(vec![
                Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦"),
            ]);
        repo.upsert(&SavedPlaylist::from_detail(&playlist))
            .await
            .unwrap();

        repo.replace_account(
            MusicPlatform::Netease,
            "account-1",
            &[summary("3", "新收藏")],
        )
        .await
        .unwrap();
        let all = repo.list(PlaylistOrigin::Account, None, 20).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].remote_id, "3");
        let imported = repo.list(PlaylistOrigin::Imported, None, 20).await.unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].tracks.len(), 1);
    }

    #[tokio::test]
    async fn imports_twice_updates_the_same_row() {
        let db = Database::connect_memory().await.unwrap();
        let repo = PlaylistRepo::new(db);
        let playlist = crate::core::Playlist::new("42", MusicPlatform::QQMusic, "歌单")
            .with_tracks(vec![Track::new("a", MusicPlatform::QQMusic, "歌", "手")]);
        let first = repo
            .upsert(&SavedPlaylist::from_detail(&playlist))
            .await
            .unwrap();
        let second = repo
            .upsert(&SavedPlaylist::from_detail(&playlist))
            .await
            .unwrap();
        assert_eq!(first.id, second.id);
        let (_, imported) = repo.counts().await.unwrap();
        assert_eq!(imported, 1);
    }
}
