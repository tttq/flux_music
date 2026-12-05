//! Playlist models and playlist link parsing.

use std::collections::HashSet;

use chrono::{DateTime, Local};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    core::{platform::MusicPlatform, track::Track},
    error::{AppError, Result},
};

static NETEASE_QUERY_ID: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)music\.163\.com/(?:#/)?playlist\?(?:[^#]*&)?id=(\d+)").unwrap());
static NETEASE_PATH_ID: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)music\.163\.com/playlist/(\d+)").unwrap());
static QQ_PLAYLIST_ID: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)y\.qq\.com/(?:n/ryqq|n/yqq)?/?playlist/(\d+)").unwrap());
static QQ_TAOGE_ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)y\.qq\.com/taoge/(\d+)").unwrap());
static QQ_SHARE_ID: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:taoge\.html|playlist)[^0-9]{0,20}(?:id=)?(\d+)").unwrap());

/// QQ Music public charts seeded into the local library without login.
/// Order is the display order in the local playlist tab.
pub const QQ_DEFAULT_CHARTS: &[(&str, &str, &str)] = &[
    ("26", "QQ 音乐热歌榜", "热歌"),
    ("27", "QQ 音乐新歌榜", "新歌"),
    ("62", "QQ 音乐飙升榜", "飙升"),
    ("4", "QQ 音乐流行指数榜", "流行指数"),
];

pub fn qq_chart_order(platform: MusicPlatform, remote_id: &str) -> Option<usize> {
    if platform != MusicPlatform::QQMusic {
        return None;
    }
    QQ_DEFAULT_CHARTS
        .iter()
        .position(|(id, _, _)| *id == remote_id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistRef {
    pub platform: MusicPlatform,
    pub id: String,
    pub original: String,
}

impl PlaylistRef {
    pub fn new(platform: MusicPlatform, id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            original: format!("{}:{id}", platform.key()),
            platform,
            id,
        }
    }
}

/// Parses one playlist URL, `platform:id`, or a bare numeric id.
pub fn parse_playlist_ref(input: &str) -> Result<PlaylistRef> {
    let input = input.trim();
    if input.is_empty() {
        return Err(AppError::bad_request("歌单地址不能为空"));
    }

    let lower = input.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("netease:")
        .or_else(|| lower.strip_prefix("163:"))
    {
        return Ok(PlaylistRef::new(
            MusicPlatform::Netease,
            input[input.len() - rest.len()..].trim(),
        ));
    }
    if let Some(rest) = lower
        .strip_prefix("qq:")
        .or_else(|| lower.strip_prefix("qqmusic:"))
    {
        return Ok(PlaylistRef::new(
            MusicPlatform::QQMusic,
            input[input.len() - rest.len()..].trim(),
        ));
    }

    if let Some(caps) = NETEASE_QUERY_ID.captures(input) {
        return Ok(PlaylistRef {
            platform: MusicPlatform::Netease,
            id: caps[1].to_string(),
            original: input.to_string(),
        });
    }
    if let Some(caps) = NETEASE_PATH_ID.captures(input) {
        return Ok(PlaylistRef {
            platform: MusicPlatform::Netease,
            id: caps[1].to_string(),
            original: input.to_string(),
        });
    }
    if let Some(caps) = QQ_PLAYLIST_ID.captures(input) {
        return Ok(PlaylistRef {
            platform: MusicPlatform::QQMusic,
            id: caps[1].to_string(),
            original: input.to_string(),
        });
    }
    if let Some(caps) = QQ_TAOGE_ID.captures(input) {
        return Ok(PlaylistRef {
            platform: MusicPlatform::QQMusic,
            id: caps[1].to_string(),
            original: input.to_string(),
        });
    }
    if lower.contains("y.qq.com") || lower.contains("qq.com") {
        if let Some(caps) = QQ_SHARE_ID.captures(input) {
            return Ok(PlaylistRef {
                platform: MusicPlatform::QQMusic,
                id: caps[1].to_string(),
                original: input.to_string(),
            });
        }
    }

    if input.chars().all(|ch| ch.is_ascii_digit()) {
        return Ok(PlaylistRef {
            platform: MusicPlatform::Netease,
            id: input.to_string(),
            original: input.to_string(),
        });
    }

    Err(AppError::bad_request(format!(
        "无法识别的歌单地址：{input}（支持网易云/QQ 音乐歌单链接、平台:ID 或纯数字 ID）"
    )))
}

/// Parses a multiline input into unique playlist references.
pub fn parse_playlist_refs(text: &str) -> Vec<Result<PlaylistRef>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        match parse_playlist_ref(line) {
            Ok(reference) => {
                let key = format!("{}:{}", reference.platform.key(), reference.id);
                if seen.insert(key) {
                    out.push(Ok(reference));
                }
            }
            Err(error) => out.push(Err(error)),
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Playlist {
    pub id: String,
    pub platform: MusicPlatform,
    pub name: String,
    pub cover_url: Option<String>,
    pub creator: String,
    pub description: String,
    pub track_count: u32,
    pub tracks: Vec<Track>,
}

/// A playlist row fetched from an account without loading every track.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaylistSummary {
    pub id: String,
    pub platform: MusicPlatform,
    pub name: String,
    pub cover_url: Option<String>,
    pub creator: String,
    pub description: String,
    pub track_count: u32,
    /// True when the account collected somebody else's playlist instead of
    /// creating it.
    pub subscribed: bool,
}

impl PlaylistSummary {
    pub fn new(id: impl Into<String>, platform: MusicPlatform, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            platform,
            name: name.into(),
            cover_url: None,
            creator: String::new(),
            description: String::new(),
            track_count: 0,
            subscribed: false,
        }
    }
}

/// Where a stored playlist came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistOrigin {
    /// A playlist discovered through a signed-in platform account.
    Account,
    /// A shared link imported into the local library.
    Imported,
}

impl PlaylistOrigin {
    pub fn key(self) -> &'static str {
        match self {
            PlaylistOrigin::Account => "account",
            PlaylistOrigin::Imported => "imported",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PlaylistOrigin::Account => "账号歌单",
            PlaylistOrigin::Imported => "本地歌单",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "account" => Some(PlaylistOrigin::Account),
            "imported" | "local" | "shared" => Some(PlaylistOrigin::Imported),
            _ => None,
        }
    }
}

/// A persisted playlist snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedPlaylist {
    pub id: String,
    pub platform: MusicPlatform,
    pub remote_id: String,
    pub name: String,
    pub cover_url: Option<String>,
    pub creator: String,
    pub description: String,
    pub track_count: u32,
    pub origin: PlaylistOrigin,
    pub account_id: String,
    pub subscribed: bool,
    pub tracks: Vec<Track>,
    pub last_synced_at: Option<DateTime<Local>>,
    pub created_at: DateTime<Local>,
    pub updated_at: DateTime<Local>,
}

impl SavedPlaylist {
    pub fn from_summary(summary: &PlaylistSummary, account_id: impl Into<String>) -> Self {
        let now = Local::now();
        Self {
            id: Uuid::new_v4().to_string(),
            platform: summary.platform,
            remote_id: summary.id.clone(),
            name: summary.name.clone(),
            cover_url: summary.cover_url.clone(),
            creator: summary.creator.clone(),
            description: summary.description.clone(),
            track_count: summary.track_count,
            origin: PlaylistOrigin::Account,
            account_id: account_id.into(),
            subscribed: summary.subscribed,
            tracks: Vec::new(),
            last_synced_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn from_detail(playlist: &Playlist) -> Self {
        let now = Local::now();
        Self {
            id: Uuid::new_v4().to_string(),
            platform: playlist.platform,
            remote_id: playlist.id.clone(),
            name: playlist.name.clone(),
            cover_url: playlist.cover_url.clone(),
            creator: playlist.creator.clone(),
            description: playlist.description.clone(),
            track_count: playlist.tracks.len() as u32,
            origin: PlaylistOrigin::Imported,
            account_id: String::new(),
            subscribed: false,
            tracks: playlist.tracks.clone(),
            last_synced_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }
}

impl Playlist {
    pub fn new(id: impl Into<String>, platform: MusicPlatform, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            platform,
            name: name.into(),
            cover_url: None,
            creator: String::new(),
            description: String::new(),
            track_count: 0,
            tracks: Vec::new(),
        }
    }

    pub fn with_tracks(mut self, tracks: Vec<Track>) -> Self {
        self.track_count = tracks.len() as u32;
        self.tracks = tracks;
        self
    }

    /// Count of tracks that expose at least the requested quality.
    pub fn count_quality(&self, quality: crate::core::quality::Quality) -> usize {
        self.tracks
            .iter()
            .filter(|track| track.supports(quality))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_netease_links() {
        let cases = [
            "https://music.163.com/#/playlist?id=3778678",
            "https://music.163.com/playlist?id=3778678&userid=1",
            "https://music.163.com/playlist/3778678",
            "3778678",
            "netease:3778678",
        ];
        for case in cases {
            let reference = parse_playlist_ref(case).unwrap();
            assert_eq!(reference.platform, MusicPlatform::Netease, "{case}");
            assert_eq!(reference.id, "3778678", "{case}");
        }
    }

    #[test]
    fn parses_qq_links() {
        let cases = [
            "https://y.qq.com/n/ryqq/playlist/8672581739",
            "https://y.qq.com/taoge/8672581739.html",
            "qq:8672581739",
        ];
        for case in cases {
            let reference = parse_playlist_ref(case).unwrap();
            assert_eq!(reference.platform, MusicPlatform::QQMusic, "{case}");
            assert_eq!(reference.id, "8672581739", "{case}");
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_playlist_ref("not a playlist").is_err());
    }

    #[test]
    fn parses_multiline_and_deduplicates() {
        let text = "https://music.163.com/#/playlist?id=1\n\n1\nqq:2\nbad\n";
        let refs = parse_playlist_refs(text);
        assert_eq!(refs.len(), 3);
        assert_eq!(refs.iter().filter(|item| item.is_ok()).count(), 2);
    }
}
