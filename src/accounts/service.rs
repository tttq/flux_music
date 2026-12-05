//! Account management: encrypted cookie storage and rotation.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Local;
use uuid::Uuid;

use crate::{
    accounts::crypto::{cookie_hint, Encryptor},
    core::{AccountProfile, MusicAccount, MusicPlatform},
    error::{AppError, Result},
    providers::manager::{AccountCookie, CookieStore},
    storage::account_repo::AccountRepo,
};

#[derive(Clone)]
pub struct AccountService {
    repo: AccountRepo,
    encryptor: Arc<Encryptor>,
}

impl AccountService {
    pub fn new(repo: AccountRepo, encryptor: Encryptor) -> Self {
        Self {
            repo,
            encryptor: Arc::new(encryptor),
        }
    }

    pub fn encryptor(&self) -> &Encryptor {
        &self.encryptor
    }

    pub async fn add(
        &self,
        platform: MusicPlatform,
        account_name: &str,
        cookie: &str,
        profile: &AccountProfile,
    ) -> Result<MusicAccount> {
        let account_name = if account_name.trim().is_empty() {
            profile.nickname.trim()
        } else {
            account_name.trim()
        };
        if account_name.is_empty() {
            return Err(AppError::bad_request("无法识别账号昵称，请填写账号备注"));
        }
        if cookie.trim().is_empty() {
            return Err(AppError::bad_request("Cookie 不能为空"));
        }
        if platform == MusicPlatform::Lx {
            return Err(AppError::bad_request("LX 音源不需要账号"));
        }
        let has_selected = self.repo.has_selected(platform).await.unwrap_or(false);
        let account = MusicAccount {
            id: Uuid::new_v4(),
            platform,
            account_name: account_name.to_string(),
            vip_level: profile.vip_level,
            vip_label: profile.vip_label.clone(),
            avatar_url: profile.avatar_url.clone(),
            cookie_encrypted: self.encryptor.encrypt(cookie.trim())?,
            cookie_hint: cookie_hint(cookie),
            expires_at: None,
            is_active: true,
            is_selected: !has_selected,
            request_count: 0,
            last_used_at: None,
            created_at: Local::now(),
        };
        self.repo.upsert(&account).await?;
        let saved = self
            .repo
            .find_by_name(platform, account_name)
            .await?
            .ok_or_else(|| AppError::internal("保存账号后无法读取"))?;
        if !has_selected {
            let _ = self.repo.select(&saved.id.to_string()).await;
        }
        self.repo
            .get(&saved.id.to_string())
            .await?
            .ok_or_else(|| AppError::internal("保存账号后无法读取"))
    }

    pub async fn list(&self) -> Result<Vec<MusicAccount>> {
        self.repo.list().await
    }

    pub async fn delete(&self, id: &str) -> Result<bool> {
        self.repo.delete(id).await
    }

    pub async fn set_active(&self, id: &str, active: bool) -> Result<()> {
        self.repo.set_active(id, active).await
    }

    pub async fn select(&self, id: &str) -> Result<bool> {
        Ok(self.repo.select(id).await?.is_some())
    }

    pub async fn selected(&self, platform: MusicPlatform) -> Result<Option<MusicAccount>> {
        self.repo.selected(platform).await
    }

    pub async fn cookie_for(&self, account: &MusicAccount) -> Result<String> {
        self.encryptor.decrypt(&account.cookie_encrypted)
    }
}

#[async_trait]
impl CookieStore for AccountService {
    async fn acquire(&self, platform: MusicPlatform) -> Option<AccountCookie> {
        let account = self.repo.selected(platform).await.ok().flatten()?;
        if let Ok(cookie) = self.encryptor.decrypt(&account.cookie_encrypted) {
            return Some(AccountCookie {
                id: account.id.to_string(),
                cookie,
                label: account.account_name,
            });
        }
        None
    }

    async fn report_success(&self, account_id: &str) {
        let _ = self.repo.record_use(account_id).await;
    }

    async fn is_vip(&self, platform: MusicPlatform) -> bool {
        let Ok(Some(account)) = self.repo.selected(platform).await else {
            return false;
        };
        account.is_active
            && matches!(
                account.vip_level,
                crate::core::VipLevel::Vip | crate::core::VipLevel::Svip
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::VipLevel;
    use crate::storage::db::Database;

    async fn service() -> AccountService {
        let db = Database::connect_memory().await.unwrap();
        AccountService::new(
            AccountRepo::new(db),
            Encryptor::new("unit-test-key").unwrap(),
        )
    }

    #[tokio::test]
    async fn adds_and_rotates_accounts() {
        let service = service().await;
        let profile = AccountProfile {
            vip_level: VipLevel::Vip,
            vip_label: Some("黑胶VIP".to_string()),
            ..AccountProfile::new(MusicPlatform::Netease, "主账号")
        };
        service
            .add(MusicPlatform::Netease, "主账号", "MUSIC_U=abc", &profile)
            .await
            .unwrap();
        let lease = service.acquire(MusicPlatform::Netease).await.unwrap();
        assert_eq!(lease.cookie, "MUSIC_U=abc");
        service.report_success(&lease.id).await;
        let accounts = service.list().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].request_count, 1);
        assert!(accounts[0].is_selected);
        assert_eq!(accounts[0].vip_label.as_deref(), Some("黑胶VIP"));
    }

    #[tokio::test]
    async fn rejects_empty_cookie() {
        let service = service().await;
        assert!(service
            .add(
                MusicPlatform::Netease,
                "x",
                "  ",
                &AccountProfile::new(MusicPlatform::Netease, "x")
            )
            .await
            .is_err());
    }
}
