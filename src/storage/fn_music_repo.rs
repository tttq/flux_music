//! 飞牛音乐兼容层的持久化：登录会话、收藏曲目与播放历史。
//!
//! 官方客户端把登录态放在 `music-token` Cookie 里，服务端用一张表保存
//! 令牌与用户的对应关系。这里沿用同样的令牌形态，因此手机端在应用重启后
//! 依然保持登录。

use chrono::{DateTime, Duration, Local};
use sqlx::Row;

use crate::{
    error::Result,
    storage::db::{now_string, Database},
};

/// 一次登录产生的会话。
#[derive(Debug, Clone)]
pub struct FnSession {
    pub token: String,
    pub user_guid: String,
    pub user_name: String,
    pub role: String,
    pub device_id: String,
    /// `local` 表示用本机账号密码登录，`nas` 表示用飞牛账号 OAuth 登录。
    pub source: String,
    pub created_at: String,
    pub expires_at: String,
}

impl FnSession {
    /// 管理员可以执行写操作，普通用户只读。
    pub fn is_admin(&self) -> bool {
        self.role.eq_ignore_ascii_case("admin")
    }

    pub fn is_expired(&self) -> bool {
        match DateTime::parse_from_rfc3339(&self.expires_at) {
            Ok(expires) => expires.with_timezone(&Local) <= Local::now(),
            Err(_) => true,
        }
    }
}

/// 一条播放历史。
#[derive(Debug, Clone)]
pub struct FnPlayHistoryEntry {
    pub track_guid: String,
    pub play_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct FnMusicRepo {
    db: Database,
}

impl FnMusicRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// 保存一个新会话。同一设备重复登录时覆盖旧令牌。
    pub async fn save_session(&self, session: &FnSession) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO fn_music_sessions
                (token, user_guid, user_name, role, device_id, source, created_at, expires_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(token) DO UPDATE SET
                user_name = excluded.user_name,
                role = excluded.role,
                device_id = excluded.device_id,
                source = excluded.source,
                expires_at = excluded.expires_at
            "#,
        )
        .bind(&session.token)
        .bind(&session.user_guid)
        .bind(&session.user_name)
        .bind(&session.role)
        .bind(&session.device_id)
        .bind(&session.source)
        .bind(&session.created_at)
        .bind(&session.expires_at)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    /// 按令牌查找会话，并顺带清理过期记录。
    pub async fn session(&self, token: &str) -> Result<Option<FnSession>> {
        if token.trim().is_empty() {
            return Ok(None);
        }
        let row = sqlx::query("SELECT * FROM fn_music_sessions WHERE token = ?1")
            .bind(token)
            .fetch_optional(&self.db.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let session = map_session(&row)?;
        if session.is_expired() {
            self.delete_session(token).await?;
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub async fn delete_session(&self, token: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM fn_music_sessions WHERE token = ?1")
            .bind(token)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 同一用户 + 同一设备再次登录时，注销该设备的旧令牌。
    pub async fn delete_device_sessions(&self, user_guid: &str, device_id: &str) -> Result<u64> {
        if device_id.trim().is_empty() {
            return Ok(0);
        }
        let result =
            sqlx::query("DELETE FROM fn_music_sessions WHERE user_guid = ?1 AND device_id = ?2")
                .bind(user_guid)
                .bind(device_id)
                .execute(&self.db.pool)
                .await?;
        Ok(result.rows_affected())
    }

    pub async fn purge_expired(&self) -> Result<u64> {
        let result = sqlx::query("DELETE FROM fn_music_sessions WHERE expires_at <= ?1")
            .bind(now_string())
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// 收藏的曲目 GUID，按收藏时间倒序。
    pub async fn list_favorites(&self, user_guid: &str) -> Result<Vec<String>> {
        let rows = sqlx::query(
            r#"SELECT track_guid FROM fn_music_favorites
               WHERE user_guid = ?1 ORDER BY created_at DESC"#,
        )
        .bind(user_guid)
        .fetch_all(&self.db.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| row.try_get::<String, _>("track_guid").ok())
            .collect())
    }

    pub async fn add_favorite(&self, user_guid: &str, track_guid: &str) -> Result<()> {
        sqlx::query(
            r#"INSERT INTO fn_music_favorites (user_guid, track_guid, created_at)
               VALUES (?1, ?2, ?3)
               ON CONFLICT(user_guid, track_guid) DO NOTHING"#,
        )
        .bind(user_guid)
        .bind(track_guid)
        .bind(now_string())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn remove_favorite(&self, user_guid: &str, track_guid: &str) -> Result<bool> {
        let result =
            sqlx::query("DELETE FROM fn_music_favorites WHERE user_guid = ?1 AND track_guid = ?2")
                .bind(user_guid)
                .bind(track_guid)
                .execute(&self.db.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 播放历史，按最近播放时间倒序。
    pub async fn list_history(
        &self,
        user_guid: &str,
        limit: u32,
    ) -> Result<Vec<FnPlayHistoryEntry>> {
        let rows = sqlx::query(
            r#"SELECT track_guid, play_count, created_at, updated_at FROM fn_music_play_history
               WHERE user_guid = ?1 ORDER BY updated_at DESC LIMIT ?2"#,
        )
        .bind(user_guid)
        .bind(limit.clamp(1, 1000) as i64)
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(FnPlayHistoryEntry {
                    track_guid: row.try_get::<String, _>("track_guid").unwrap_or_default(),
                    play_count: row.try_get::<i64, _>("play_count").unwrap_or(1),
                    created_at: row.try_get::<String, _>("created_at").unwrap_or_default(),
                    updated_at: row.try_get::<String, _>("updated_at").unwrap_or_default(),
                })
            })
            .collect()
    }

    /// 记录一次播放；同一曲目只累加次数并刷新时间。
    pub async fn record_play(&self, user_guid: &str, track_guid: &str) -> Result<()> {
        let now = now_string();
        sqlx::query(
            r#"INSERT INTO fn_music_play_history
                   (user_guid, track_guid, play_count, created_at, updated_at)
               VALUES (?1, ?2, 1, ?3, ?3)
               ON CONFLICT(user_guid, track_guid) DO UPDATE SET
                   play_count = fn_music_play_history.play_count + 1,
                   updated_at = excluded.updated_at"#,
        )
        .bind(user_guid)
        .bind(track_guid)
        .bind(&now)
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_history(&self, user_guid: &str, track_guid: &str) -> Result<bool> {
        let result = sqlx::query(
            "DELETE FROM fn_music_play_history WHERE user_guid = ?1 AND track_guid = ?2",
        )
        .bind(user_guid)
        .bind(track_guid)
        .execute(&self.db.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn clear_history(&self, user_guid: &str) -> Result<u64> {
        let result = sqlx::query("DELETE FROM fn_music_play_history WHERE user_guid = ?1")
            .bind(user_guid)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }

    // ── 兼容层用户（配置文件里的管理员不写入本表） ──

    pub async fn list_users(&self) -> Result<Vec<FnUser>> {
        let rows = sqlx::query("SELECT * FROM fn_music_users ORDER BY name")
            .fetch_all(&self.db.pool)
            .await?;
        rows.into_iter().map(|row| map_user(&row)).collect()
    }

    pub async fn user_by_name(&self, name: &str) -> Result<Option<FnUser>> {
        let row = sqlx::query("SELECT * FROM fn_music_users WHERE name = ?1 COLLATE NOCASE")
            .bind(name.trim())
            .fetch_optional(&self.db.pool)
            .await?;
        row.as_ref().map(map_user).transpose()
    }

    pub async fn user_by_guid(&self, guid: &str) -> Result<Option<FnUser>> {
        let row = sqlx::query("SELECT * FROM fn_music_users WHERE guid = ?1")
            .bind(guid)
            .fetch_optional(&self.db.pool)
            .await?;
        row.as_ref().map(map_user).transpose()
    }

    pub async fn user_by_nas(
        &self,
        nas_user_id: &str,
        nas_username: &str,
    ) -> Result<Option<FnUser>> {
        let row = sqlx::query(
            r#"SELECT * FROM fn_music_users
               WHERE (trim_nas_user_id IS NOT NULL AND trim_nas_user_id = ?1)
                  OR (trim_nas_username IS NOT NULL AND trim_nas_username = ?2 COLLATE NOCASE)
               LIMIT 1"#,
        )
        .bind(nas_user_id.trim())
        .bind(nas_username.trim())
        .fetch_optional(&self.db.pool)
        .await?;
        row.as_ref().map(map_user).transpose()
    }

    pub async fn upsert_user(&self, user: &FnUser) -> Result<FnUser> {
        sqlx::query(
            r#"
            INSERT INTO fn_music_users
                (guid, name, password, role, trim_nas_user_id, trim_nas_username,
                 created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(guid) DO UPDATE SET
                name = excluded.name,
                password = excluded.password,
                role = excluded.role,
                trim_nas_user_id = excluded.trim_nas_user_id,
                trim_nas_username = excluded.trim_nas_username,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&user.guid)
        .bind(&user.name)
        .bind(&user.password)
        .bind(&user.role)
        .bind(user.trim_nas_user_id.as_deref())
        .bind(user.trim_nas_username.as_deref())
        .bind(&user.created_at)
        .bind(&user.updated_at)
        .execute(&self.db.pool)
        .await?;
        self.user_by_guid(&user.guid)
            .await?
            .ok_or_else(|| crate::error::AppError::internal("保存用户后无法读取"))
    }

    /// 修改已有用户。GUID 保持不变，这样旧的 music-token 会话和收藏不会
    /// 因为改名而全部失效；密码为空表示保留原密码。
    pub async fn update_user(
        &self,
        guid: &str,
        name: &str,
        password: Option<&str>,
        role: &str,
        trim_nas_username: Option<&str>,
    ) -> Result<FnUser> {
        let updated_at = now_string();
        let password = password.unwrap_or("");
        sqlx::query(
            r#"
            UPDATE fn_music_users SET
                name = ?2,
                password = CASE WHEN ?3 = '' THEN password ELSE ?3 END,
                role = ?4,
                trim_nas_username = ?5,
                updated_at = ?6
            WHERE guid = ?1
            "#,
        )
        .bind(guid)
        .bind(name.trim())
        .bind(password)
        .bind(if role.eq_ignore_ascii_case("admin") {
            "admin"
        } else {
            "member"
        })
        .bind(trim_nas_username)
        .bind(updated_at)
        .execute(&self.db.pool)
        .await?;
        self.user_by_guid(guid)
            .await?
            .ok_or_else(|| crate::error::AppError::NotFound("用户不存在".to_string()))
    }

    pub async fn delete_user(&self, guid: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM fn_music_users WHERE guid = ?1")
            .bind(guid)
            .execute(&self.db.pool)
            .await?;
        if result.rows_affected() > 0 {
            self.delete_user_sessions(guid).await?;
            sqlx::query("DELETE FROM fn_music_favorites WHERE user_guid = ?1")
                .bind(guid)
                .execute(&self.db.pool)
                .await?;
            sqlx::query("DELETE FROM fn_music_play_history WHERE user_guid = ?1")
                .bind(guid)
                .execute(&self.db.pool)
                .await?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn delete_user_sessions(&self, guid: &str) -> Result<u64> {
        let result = sqlx::query("DELETE FROM fn_music_sessions WHERE user_guid = ?1")
            .bind(guid)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected())
    }
}

/// 兼容层新增的普通用户。管理员仍由配置文件负责，不进入本表。
#[derive(Debug, Clone)]
pub struct FnUser {
    pub guid: String,
    pub name: String,
    pub password: String,
    pub role: String,
    pub trim_nas_user_id: Option<String>,
    pub trim_nas_username: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl FnUser {
    pub fn new(name: &str, password: &str, role: &str) -> Self {
        let now = now_string();
        Self {
            guid: crate::fn_music_api::session::local_user_guid(name),
            name: name.trim().to_string(),
            password: password.to_string(),
            role: if role.eq_ignore_ascii_case("admin") {
                "admin".to_string()
            } else {
                "member".to_string()
            },
            trim_nas_user_id: None,
            trim_nas_username: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

fn map_user(row: &sqlx::sqlite::SqliteRow) -> Result<FnUser> {
    Ok(FnUser {
        guid: row.try_get::<String, _>("guid").unwrap_or_default(),
        name: row.try_get::<String, _>("name").unwrap_or_default(),
        password: row.try_get::<String, _>("password").unwrap_or_default(),
        role: row
            .try_get::<String, _>("role")
            .unwrap_or_else(|_| "member".to_string()),
        trim_nas_user_id: row
            .try_get::<Option<String>, _>("trim_nas_user_id")
            .ok()
            .flatten(),
        trim_nas_username: row
            .try_get::<Option<String>, _>("trim_nas_username")
            .ok()
            .flatten(),
        created_at: row.try_get::<String, _>("created_at").unwrap_or_default(),
        updated_at: row.try_get::<String, _>("updated_at").unwrap_or_default(),
    })
}

fn map_session(row: &sqlx::sqlite::SqliteRow) -> Result<FnSession> {
    Ok(FnSession {
        token: row.try_get::<String, _>("token").unwrap_or_default(),
        user_guid: row.try_get::<String, _>("user_guid").unwrap_or_default(),
        user_name: row.try_get::<String, _>("user_name").unwrap_or_default(),
        role: row
            .try_get::<String, _>("role")
            .unwrap_or_else(|_| "member".to_string()),
        device_id: row.try_get::<String, _>("device_id").unwrap_or_default(),
        source: row
            .try_get::<String, _>("source")
            .unwrap_or_else(|_| "local".to_string()),
        created_at: row.try_get::<String, _>("created_at").unwrap_or_default(),
        expires_at: row.try_get::<String, _>("expires_at").unwrap_or_default(),
    })
}

/// 生成一个会话记录。`ttl_hours` 为有效小时数，普通登录用 30 天（与官方一致）。
pub fn new_session(
    token: String,
    user_guid: String,
    user_name: String,
    role: String,
    device_id: String,
    source: &str,
    ttl_hours: i64,
) -> FnSession {
    let now = Local::now();
    FnSession {
        token,
        user_guid,
        user_name,
        role,
        device_id,
        source: source.to_string(),
        created_at: now.to_rfc3339(),
        expires_at: (now + Duration::hours(ttl_hours.max(1))).to_rfc3339(),
    }
}

/// 生成 32 位十六进制的会话令牌。
pub fn random_token() -> String {
    use rand::Rng;
    const CHARSET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    (0..32)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect()
}

/// 把本地时间戳转成官方客户端使用的毫秒时间戳。
pub fn epoch_millis(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.timestamp_millis())
        .unwrap_or_else(|_| Local::now().timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn users_round_trip_and_delete() {
        let db = Database::connect_memory().await.unwrap();
        let repo = FnMusicRepo::new(db);
        let mut user = FnUser::new("alice", "alice-pass-123", "member");
        user.trim_nas_username = Some("alice-nas".to_string());
        let saved = repo.upsert_user(&user).await.unwrap();
        assert_eq!(saved.name, "alice");
        assert_eq!(repo.list_users().await.unwrap().len(), 1);
        assert_eq!(
            repo.user_by_name("ALICE").await.unwrap().map(|u| u.guid),
            Some(saved.guid.clone())
        );
        assert!(repo
            .user_by_nas("missing-id", "alice-nas")
            .await
            .unwrap()
            .is_some());
        let renamed = repo
            .update_user(
                &saved.guid,
                "alice2",
                Some("new-pass-123"),
                "admin",
                Some("alice2-nas"),
            )
            .await
            .unwrap();
        assert_eq!(renamed.guid, saved.guid, "改名不能改变会话绑定的 GUID");
        assert_eq!(renamed.name, "alice2");
        assert_eq!(renamed.role, "admin");
        assert_eq!(renamed.password, "new-pass-123");
        assert!(repo
            .update_user(&saved.guid, "alice2", None, "member", None)
            .await
            .unwrap()
            .password
            .eq("new-pass-123"));
        assert!(repo.delete_user(&saved.guid).await.unwrap());
        assert!(repo.list_users().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sessions_round_trip_and_expire() {
        let db = Database::connect_memory().await.unwrap();
        let repo = FnMusicRepo::new(db);
        let session = new_session(
            "token-1".to_string(),
            "guid-1".to_string(),
            "admin".to_string(),
            "admin".to_string(),
            "device-1".to_string(),
            "local",
            24 * 30,
        );
        repo.save_session(&session).await.unwrap();
        let loaded = repo.session("token-1").await.unwrap().unwrap();
        assert_eq!(loaded.user_name, "admin");
        assert!(loaded.is_admin());

        assert!(repo.session("missing").await.unwrap().is_none());
        assert!(repo.delete_session("token-1").await.unwrap());
    }

    #[tokio::test]
    async fn favorites_and_history_are_scoped_by_user() {
        let db = Database::connect_memory().await.unwrap();
        let repo = FnMusicRepo::new(db);
        repo.add_favorite("u1", "t1").await.unwrap();
        repo.add_favorite("u2", "t2").await.unwrap();
        assert_eq!(
            repo.list_favorites("u1").await.unwrap(),
            vec!["t1".to_string()]
        );

        repo.record_play("u1", "t1").await.unwrap();
        repo.record_play("u1", "t1").await.unwrap();
        let history = repo.list_history("u1", 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].play_count, 2);
        assert!(repo.remove_favorite("u1", "t1").await.unwrap());
    }
}
