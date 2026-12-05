//! LX event protocol types shared between Rust and the sandbox.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::quality::Quality;

pub mod event_names {
    pub const REQUEST: &str = "request";
    pub const INITED: &str = "inited";
    pub const ERROR: &str = "error";
    pub const UPDATE_ALERT: &str = "updateAlert";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LxAction {
    Search,
    /// Older/simple scripts use `search` instead of the official `musicSearch`.
    SearchLegacy,
    MusicUrl,
    Lyric,
    Pic,
}

impl LxAction {
    pub fn as_str(self) -> &'static str {
        match self {
            LxAction::Search => "musicSearch",
            LxAction::SearchLegacy => "search",
            LxAction::MusicUrl => "musicUrl",
            LxAction::Lyric => "lyric",
            LxAction::Pic => "pic",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LxAction::Search | LxAction::SearchLegacy => "搜索",
            LxAction::MusicUrl => "获取播放地址",
            LxAction::Lyric => "获取歌词",
            LxAction::Pic => "获取封面",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LxRequestPayload {
    pub source: String,
    pub action: String,
    pub info: Value,
}

impl LxRequestPayload {
    pub fn new(source: impl Into<String>, action: LxAction, info: Value) -> Self {
        Self {
            source: source.into(),
            action: action.as_str().to_string(),
            info,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LxInitInfo {
    pub status: bool,
    pub message: String,
    pub sources: Vec<String>,
    pub qualities: Vec<Quality>,
    pub raw: Value,
}

/// Parses both LX shapes seen in the wild:
/// `qualitys: { "320k": ..., flac: ... }` and `qualitys: ["128k", "320k"]`.
pub(crate) fn qualities_from_value(value: &Value) -> Vec<Quality> {
    let mut qualities = Vec::new();
    match value {
        Value::Object(map) => {
            for key in map.keys() {
                if let Some(quality) = Quality::from_lx_id(key) {
                    qualities.push(quality);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(key) = item.as_str() {
                    if let Some(quality) = Quality::from_lx_id(key) {
                        qualities.push(quality);
                    }
                }
            }
        }
        Value::String(key) => {
            if let Some(quality) = Quality::from_lx_id(key) {
                qualities.push(quality);
            }
        }
        _ => {}
    }
    qualities
}

impl LxInitInfo {
    pub fn from_value(value: &Value) -> Self {
        let status = value
            .get("status")
            .and_then(Value::as_bool)
            // Most LX scripts omit `status` on success and only send sources.
            .unwrap_or_else(|| value.get("sources").is_some());
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let mut sources = Vec::new();
        if let Some(map) = value.get("sources").and_then(Value::as_object) {
            sources.extend(map.keys().cloned());
        } else if let Some(array) = value.get("sources").and_then(Value::as_array) {
            sources.extend(
                array
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string),
            );
        }
        sources.sort();

        let mut qualities = Vec::new();
        if let Some(value) = value.get("qualitys") {
            qualities = qualities_from_value(value);
        }
        qualities.sort();
        qualities.dedup();
        if qualities.is_empty() {
            qualities = Quality::all().to_vec();
        }

        Self {
            status,
            message,
            sources,
            qualities,
            raw: value.clone(),
        }
    }

    pub fn primary_source(&self) -> Option<&str> {
        self.sources.first().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_init_payload() {
        let value = serde_json::json!({
            "status": true,
            "sources": { "kw": {}, "tx": {} },
            "qualitys": { "320k": "320k", "flac": "flac" }
        });
        let info = LxInitInfo::from_value(&value);
        assert!(info.status);
        assert_eq!(info.sources, vec!["kw", "tx"]);
        assert_eq!(info.qualities, vec![Quality::High, Quality::Lossless]);
        assert_eq!(info.primary_source(), Some("kw"));
    }

    #[test]
    fn treats_missing_status_as_success_when_sources_are_present() {
        let info = LxInitInfo::from_value(&serde_json::json!({
            "sources": { "kw": {}, "tx": {} }
        }));
        assert!(info.status);
        assert_eq!(info.primary_source(), Some("kw"));
    }

    #[test]
    fn defaults_to_all_qualities() {
        let info = LxInitInfo::from_value(&serde_json::json!({"status": false}));
        assert!(!info.status);
        assert_eq!(info.qualities.len(), 4);
        assert_eq!(info.primary_source(), None);
    }

    #[test]
    fn accepts_quality_array_shape() {
        let info = LxInitInfo::from_value(&serde_json::json!({
            "sources": { "wy": {} },
            "qualitys": ["128k", "320k", "flac", "flac24bit"]
        }));
        assert_eq!(
            info.qualities,
            vec![
                Quality::Standard,
                Quality::High,
                Quality::Lossless,
                Quality::HiRes
            ]
        );
    }
}
