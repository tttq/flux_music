//! Music platforms supported by the downloader.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MusicPlatform {
    Netease,
    #[serde(alias = "qq", alias = "qq_music")]
    QQMusic,
    /// Third party LX source, the concrete id is stored on the track.
    Lx,
}

impl MusicPlatform {
    pub fn key(self) -> &'static str {
        match self {
            MusicPlatform::Netease => "netease",
            MusicPlatform::QQMusic => "qqmusic",
            MusicPlatform::Lx => "lx",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MusicPlatform::Netease => "网易云音乐",
            MusicPlatform::QQMusic => "QQ 音乐",
            MusicPlatform::Lx => "LX 音源",
        }
    }

    pub fn account_platforms() -> [MusicPlatform; 2] {
        [MusicPlatform::Netease, MusicPlatform::QQMusic]
    }
}

impl fmt::Display for MusicPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

impl FromStr for MusicPlatform {
    type Err = AppError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "netease" | "163" | "wangyiyun" | "网易云" | "网易云音乐" => {
                Ok(MusicPlatform::Netease)
            }
            "qq" | "qqmusic" | "qq_music" | "tx" | "qq音乐" => Ok(MusicPlatform::QQMusic),
            "lx" | "custom" | "thirdparty" | "音源" => Ok(MusicPlatform::Lx),
            other => Err(AppError::bad_request(format!("未知平台：{other}"))),
        }
    }
}
