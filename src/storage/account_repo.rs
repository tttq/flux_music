//! Account persistence.

use std::str::FromStr;

use sqlx::Row;

use crate::{
    core::{MusicAccount, MusicPlatform, VipLevel},
    error::{AppError, Result},
    storage::db::{bool_to_int, int_to_bool, now_string, parse_timestamp, timestamp, Database},
};

#[derive(Debug, Clone)]
pub struct AccountRepo {
    db: Database,
}

impl AccountRepo {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn upsert(&self, account: &MusicAccount) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO accounts
                (id, platform, account_name, vip_level, vip_label, avatar_url,
                 cookie_encrypted, cookie_hint, expires_at, is_active, is_selected,
                 request_count, last_used_at, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            ON CONFLICT(platform, account_name) DO UPDATE SET
                vip_level = excluded.vip_level,
                vip_label = excluded.vip_label,
                avatar_url = excluded.avatar_url,
                cookie_encrypted = excluded.cookie_encrypted,
                cookie_hint = excluded.cookie_hint,
                expires_at = excluded.expires_at,
                is_active = excluded.is_active
            "#,
        )
        .bind(account.id.to_string())
        .bind(account.platform.key())
        .bind(&account.account_name)
        .bind(account.vip_level.key())
        .bind(&account.vip_label)
        .bind(&account.avatar_url)
        .bind(&account.cookie_encrypted)
        .bind(&account.cookie_hint)
        .bind(account.expires_at.map(timestamp))
        .bind(bool_to_int(account.is_active))
        .bind(bool_to_int(account.is_selected))
        .bind(account.request_count as i64)
        .bind(account.last_used_at.map(timestamp))
        .bind(timestamp(account.created_at))
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<MusicAccount>> {
        let rows = sqlx::query(
            "SELECT * FROM accounts ORDER BY platform ASC, is_selected DESC, created_at ASC",
        )
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_account).collect()
    }

    pub async fn list_for_platform(&self, platform: MusicPlatform) -> Result<Vec<MusicAccount>> {
        let rows = sqlx::query(
            "SELECT * FROM accounts WHERE platform = ?1 ORDER BY is_selected DESC, created_at ASC",
        )
        .bind(platform.key())
        .fetch_all(&self.db.pool)
        .await?;
        rows.into_iter().map(map_account).collect()
    }

    pub async fn list_usable(&self, platform: MusicPlatform) -> Result<Vec<MusicAccount>> {
        let mut accounts = self.list_for_platform(platform).await?;
        accounts.retain(MusicAccount::usable);
        // The explicitly selected account is always tried first. Without a
        // selection, prefer the least recently used account to rotate the pool.
        accounts.sort_by_key(|account| {
            (
                !account.is_selected,
                account
                    .last_used_at
                    .map(|value| value.timestamp())
                    .unwrap_or(i64::MIN),
            )
        });
        Ok(accounts)
    }

    pub async fn find_by_name(
        &self,
        platform: MusicPlatform,
        account_name: &str,
    ) -> Result<Option<MusicAccount>> {
        let row = sqlx::query("SELECT * FROM accounts WHERE platform = ?1 AND account_name = ?2")
            .bind(platform.key())
            .bind(account_name)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_account).transpose()
    }

    pub async fn selected(&self, platform: MusicPlatform) -> Result<Option<MusicAccount>> {
        let accounts = self.list_usable(platform).await?;
        Ok(accounts
            .iter()
            .find(|account| account.is_selected)
            .cloned()
            .or_else(|| accounts.into_iter().next()))
    }

    pub async fn get(&self, id: &str) -> Result<Option<MusicAccount>> {
        let row = sqlx::query("SELECT * FROM accounts WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?;
        row.map(map_account).transpose()
    }

    pub async fn delete(&self, id: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM accounts WHERE id = ?1")
            .bind(id)
            .execute(&self.db.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn set_active(&self, id: &str, active: bool) -> Result<()> {
        sqlx::query("UPDATE accounts SET is_active = ?2 WHERE id = ?1")
            .bind(id)
            .bind(bool_to_int(active))
            .execute(&self.db.pool)
            .await?;
        Ok(())
    }

    /// Marks one account as the current login for its platform.
    pub async fn select(&self, id: &str) -> Result<Option<MusicAccount>> {
        let Some(account) = self.get(id).await? else {
            return Ok(None);
        };
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("UPDATE accounts SET is_selected = 0 WHERE platform = ?1")
            .bind(account.platform.key())
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE accounts SET is_selected = 1 WHERE id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(account))
    }

    pub async fn has_selected(&self, platform: MusicPlatform) -> Result<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM accounts WHERE platform = ?1 AND is_selected = 1 AND is_active = 1",
        )
        .bind(platform.key())
        .fetch_one(&self.db.pool)
        .await?;
        Ok(count > 0)
    }

    pub async fn update_cookie(
        &self,
        id: &str,
        cookie_encrypted: &str,
        hint: &str,
        expires_at: Option<chrono::DateTime<chrono::Local>>,
        vip_level: VipLevel,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE accounts SET cookie_encrypted = ?2, cookie_hint = ?3, expires_at = ?4, vip_level = ?5, is_active = 1 WHERE id = ?1",
        )
        .bind(id)
        .bind(cookie_encrypted)
        .bind(hint)
        .bind(expires_at.map(timestamp))
        .bind(vip_level.key())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }

    /// Marks the account as used for scheduling fairness.
    pub async fn record_use(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE accounts SET request_count = request_count + 1, last_used_at = ?2 WHERE id = ?1",
        )
        .bind(id)
        .bind(now_string())
        .execute(&self.db.pool)
        .await?;
        Ok(())
    }
}

fn map_account(row: sqlx::sqlite::SqliteRow) -> Result<MusicAccount> {
    let platform_raw: String = row.try_get("platform")?;
    let platform = MusicPlatform::from_str(&platform_raw)
        .map_err(|_| AppError::Internal(format!("数据库中存在未知平台：{platform_raw}")))?;
    let vip_raw: String = row.try_get("vip_level")?;
    let vip_level = match vip_raw.as_str() {
        "vip" => VipLevel::Vip,
        "svip" => VipLevel::Svip,
        _ => VipLevel::None,
    };
    let expires_at: Option<String> = row.try_get("expires_at")?;
    let last_used_at: Option<String> = row.try_get("last_used_at")?;
    let created_at: String = row.try_get("created_at")?;
    Ok(MusicAccount {
        id: uuid::Uuid::parse_str(&row.try_get::<String, _>("id")?)
            .map_err(|error| AppError::Internal(error.to_string()))?,
        platform,
        account_name: row.try_get("account_name")?,
        vip_level,
        vip_label: row.try_get("vip_label")?,
        avatar_url: row.try_get("avatar_url")?,
        cookie_encrypted: row.try_get("cookie_encrypted")?,
        cookie_hint: row.try_get("cookie_hint")?,
        expires_at: parse_timestamp(expires_at.as_deref()),
        is_active: int_to_bool(row.try_get::<i64, _>("is_active")?),
        is_selected: int_to_bool(row.try_get::<i64, _>("is_selected")?),
        request_count: row.try_get::<i64, _>("request_count")? as u64,
        last_used_at: parse_timestamp(last_used_at.as_deref()),
        created_at: parse_timestamp(Some(&created_at))
            .ok_or_else(|| AppError::Internal("无效的 created_at".to_string()))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::account::MusicAccount;

    fn sample_account() -> MusicAccount {
        MusicAccount {
            id: uuid::Uuid::new_v4(),
            platform: MusicPlatform::Netease,
            account_name: "tester".to_string(),
            vip_level: VipLevel::Vip,
            vip_label: Some("黑胶VIP".to_string()),
            avatar_url: None,
            cookie_encrypted: "encrypted".to_string(),
            cookie_hint: "MUSIC_U=***".to_string(),
            expires_at: None,
            is_active: true,
            is_selected: false,
            request_count: 0,
            last_used_at: None,
            created_at: chrono::Local::now(),
        }
    }

    #[tokio::test]
    async fn insert_list_and_update_account() {
        let db = Database::connect_memory().await.unwrap();
        let repo = AccountRepo::new(db);
        let account = sample_account();
        repo.upsert(&account).await.unwrap();

        let accounts = repo.list().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].account_name, "tester");
        assert_eq!(accounts[0].vip_level, VipLevel::Vip);

        repo.set_active(&account.id.to_string(), false)
            .await
            .unwrap();
        assert!(
            !repo
                .get(&account.id.to_string())
                .await
                .unwrap()
                .unwrap()
                .is_active
        );

        repo.record_use(&account.id.to_string()).await.unwrap();
        let updated = repo.get(&account.id.to_string()).await.unwrap().unwrap();
        assert_eq!(updated.request_count, 1);
        assert!(updated.last_used_at.is_some());

        assert!(repo.delete(&account.id.to_string()).await.unwrap());
        assert!(repo.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn upsert_updates_cookie_for_same_account() {
        let db = Database::connect_memory().await.unwrap();
        let repo = AccountRepo::new(db);
        let mut account = sample_account();
        repo.upsert(&account).await.unwrap();
        account.cookie_encrypted = "new-encrypted".to_string();
        repo.upsert(&account).await.unwrap();
        let stored = repo.get(&account.id.to_string()).await.unwrap().unwrap();
        assert_eq!(stored.cookie_encrypted, "new-encrypted");
    }

    #[tokio::test]
    async fn selecting_an_account_is_scoped_to_its_platform() {
        let db = Database::connect_memory().await.unwrap();
        let repo = AccountRepo::new(db);
        let mut first = sample_account();
        first.account_name = "first".to_string();
        repo.upsert(&first).await.unwrap();
        let mut second = sample_account();
        second.account_name = "second".to_string();
        repo.upsert(&second).await.unwrap();
        let mut qq = sample_account();
        qq.platform = MusicPlatform::QQMusic;
        qq.account_name = "qq".to_string();
        repo.upsert(&qq).await.unwrap();

        repo.select(&first.id.to_string()).await.unwrap().unwrap();
        repo.select(&second.id.to_string()).await.unwrap().unwrap();

        let selected_netease = repo
            .selected(MusicPlatform::Netease)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(selected_netease.account_name, "second");
        assert!(
            !repo
                .get(&first.id.to_string())
                .await
                .unwrap()
                .unwrap()
                .is_selected
        );
        assert!(
            !repo
                .selected(MusicPlatform::QQMusic)
                .await
                .unwrap()
                .unwrap()
                .is_selected
        );
        assert_eq!(
            repo.find_by_name(MusicPlatform::Netease, "second")
                .await
                .unwrap()
                .unwrap()
                .id,
            second.id
        );
    }
}
