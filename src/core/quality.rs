//! Unified quality levels shared by official and LX sources.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// Unified quality ladder. Ordering matters: higher variants are better.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    #[serde(alias = "128k", alias = "standard", alias = "low")]
    Standard,
    #[serde(alias = "320k", alias = "high")]
    High,
    #[default]
    #[serde(alias = "flac", alias = "lossless")]
    Lossless,
    #[serde(
        alias = "flac24bit",
        alias = "hires",
        alias = "hi_res",
        alias = "24bit"
    )]
    HiRes,
}

impl Quality {
    pub fn all() -> [Quality; 4] {
        [
            Quality::Standard,
            Quality::High,
            Quality::Lossless,
            Quality::HiRes,
        ]
    }

    pub fn key(self) -> &'static str {
        match self {
            Quality::Standard => "standard",
            Quality::High => "high",
            Quality::Lossless => "lossless",
            Quality::HiRes => "hires",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Quality::Standard => "标准 128k",
            Quality::High => "高品 320k",
            Quality::Lossless => "无损 FLAC",
            Quality::HiRes => "Hi-Res 24bit",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Quality::Standard => "128k",
            Quality::High => "320k",
            Quality::Lossless => "FLAC",
            Quality::HiRes => "Hi-Res",
        }
    }

    /// LX Music quality identifier.
    pub fn lx_id(self) -> &'static str {
        match self {
            Quality::Standard => "128k",
            Quality::High => "320k",
            Quality::Lossless => "flac",
            Quality::HiRes => "flac24bit",
        }
    }

    /// Default file extension.
    pub fn extension(self) -> &'static str {
        match self {
            Quality::Standard | Quality::High => "mp3",
            Quality::Lossless | Quality::HiRes => "flac",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Quality::Standard => 1,
            Quality::High => 2,
            Quality::Lossless => 3,
            Quality::HiRes => 4,
        }
    }

    /// Quality levels at or below `self`, best first. Used for downgrade.
    pub fn downgrade_chain(self) -> Vec<Quality> {
        Quality::all()
            .into_iter()
            .filter(|quality| quality.rank() <= self.rank())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// The single next quality below `self`, if one exists. Downloads only
    /// fall back one step when no source has the configured target quality.
    pub fn one_step_down(self) -> Option<Quality> {
        match self {
            Quality::HiRes => Some(Quality::Lossless),
            Quality::Lossless => Some(Quality::High),
            Quality::High => Some(Quality::Standard),
            Quality::Standard => None,
        }
    }

    pub fn from_lx_id(value: &str) -> Option<Quality> {
        match value.to_ascii_lowercase().as_str() {
            "128k" | "128" | "standard" => Some(Quality::Standard),
            "320k" | "320" | "high" => Some(Quality::High),
            "flac" | "lossless" | "1000k" => Some(Quality::Lossless),
            "flac24bit" | "hires" | "hi-res" | "24bit" => Some(Quality::HiRes),
            _ => None,
        }
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

impl FromStr for Quality {
    type Err = AppError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "standard" | "128k" | "128" | "low" => Ok(Quality::Standard),
            "high" | "320k" | "320" => Ok(Quality::High),
            "lossless" | "flac" | "sq" => Ok(Quality::Lossless),
            "hires" | "hi_res" | "flac24bit" | "24bit" | "hr" => Ok(Quality::HiRes),
            other => Err(AppError::bad_request(format!("未知音质：{other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aliases() {
        assert_eq!(Quality::from_str("flac").unwrap(), Quality::Lossless);
        assert_eq!(Quality::from_str("320k").unwrap(), Quality::High);
        assert_eq!(Quality::from_str("flac24bit").unwrap(), Quality::HiRes);
        assert!(Quality::from_str("unknown").is_err());
    }

    #[test]
    fn downgrade_chain_is_best_first() {
        assert_eq!(
            Quality::Lossless.downgrade_chain(),
            vec![Quality::Lossless, Quality::High, Quality::Standard]
        );
        assert_eq!(Quality::Standard.downgrade_chain(), vec![Quality::Standard]);
    }

    #[test]
    fn lx_mapping_roundtrips() {
        for quality in Quality::all() {
            assert_eq!(Quality::from_lx_id(quality.lx_id()), Some(quality));
        }
    }

    #[test]
    fn serde_accepts_config_names() {
        let quality: Quality = serde_json::from_str("\"lossless\"").unwrap();
        assert_eq!(quality, Quality::Lossless);
        let quality: Quality = serde_json::from_str("\"flac24bit\"").unwrap();
        assert_eq!(quality, Quality::HiRes);
    }
}
