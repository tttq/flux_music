//! Account and VIP session models.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::platform::MusicPlatform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VipLevel {
    #[default]
    None,
    #[serde(alias = "vip")]
    Vip,
    #[serde(alias = "svip")]
    Svip,
}

impl VipLevel {
    pub fn rank(self) -> u8 {
        match self {
            VipLevel::None => 0,
            VipLevel::Vip => 1,
            VipLevel::Svip => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VipLevel::None => "普通用户",
            VipLevel::Vip => "VIP",
            VipLevel::Svip => "SVIP",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            VipLevel::None => "none",
            VipLevel::Vip => "vip",
            VipLevel::Svip => "svip",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MusicAccount {
    pub id: Uuid,
    pub platform: MusicPlatform,
    pub account_name: String,
    pub vip_level: VipLevel,
    /// Platform specific membership name, e.g. 黑胶VIP / 豪华绿钻.
    pub vip_label: Option<String>,
    pub avatar_url: Option<String>,
    /// AES-GCM encrypted cookie, base64 encoded.
    pub cookie_encrypted: String,
    /// Masked information safe to show in the UI.
    pub cookie_hint: String,
    pub expires_at: Option<DateTime<Local>>,
    pub is_active: bool,
    /// Explicitly chosen account used for requests on its platform.
    pub is_selected: bool,
    pub request_count: u64,
    pub last_used_at: Option<DateTime<Local>>,
    pub created_at: DateTime<Local>,
}

/// Profile returned by a music platform for a logged-in cookie.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountProfile {
    pub platform: MusicPlatform,
    pub nickname: String,
    pub avatar_url: Option<String>,
    pub vip_level: VipLevel,
    pub vip_label: Option<String>,
    /// Platform user id when the profile endpoint exposes it.
    pub user_id: Option<String>,
}

impl AccountProfile {
    pub fn new(platform: MusicPlatform, nickname: impl Into<String>) -> Self {
        Self {
            platform,
            nickname: nickname.into(),
            avatar_url: None,
            vip_level: VipLevel::None,
            vip_label: None,
            user_id: None,
        }
    }

    pub fn display_vip(&self) -> String {
        match &self.vip_label {
            Some(label) if !label.trim().is_empty() => label.clone(),
            _ => self.vip_level.label().to_string(),
        }
    }
}

impl MusicAccount {
    pub fn is_expired(&self) -> bool {
        self.expires_at
            .map(|expires| expires <= Local::now())
            .unwrap_or(false)
    }

    pub fn usable(&self) -> bool {
        self.is_active && !self.is_expired()
    }

    /// The explicitly selected account wins; otherwise the least recently used
    /// account is preferred so requests spread across the pool.
    pub fn sort_key(&self) -> (bool, i64) {
        (
            self.is_selected,
            self.last_used_at
                .map(|value| value.timestamp())
                .unwrap_or(i64::MIN),
        )
    }

    pub fn display_vip(&self) -> String {
        match &self.vip_label {
            Some(label) if !label.trim().is_empty() => label.clone(),
            _ => self.vip_level.label().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QrLoginSession {
    pub platform: MusicPlatform,
    pub key: String,
    /// Content encoded in the QR image, usually a URL.
    pub url: String,
    /// Ready-to-render data URL for platforms that return PNG bytes directly.
    pub image_data_url: Option<String>,
    pub created_at: DateTime<Local>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QrLoginState {
    Waiting,
    Scanned,
    Confirmed { cookie: String, nickname: String },
    Expired,
}
