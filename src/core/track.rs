//! Track, lyric and stream domain models.

use serde::{Deserialize, Serialize};

use crate::core::{platform::MusicPlatform, quality::Quality};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Track {
    pub id: String,
    pub platform: MusicPlatform,
    /// LX source id when `platform == Lx`.
    pub source_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_id: Option<String>,
    pub cover_url: Option<String>,
    pub duration_secs: u32,
    pub track_no: u32,
    pub year: Option<i32>,
    /// Qualities the provider claims to support for this track.
    pub qualities: Vec<Quality>,
    /// Whether playing the best quality requires a VIP account.
    pub vip: bool,
    /// Lyrics are fetched lazily unless already known.
    pub lyric: Option<String>,
    /// Original provider payload, required by LX scripts to resolve URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

impl Track {
    pub fn new(
        id: impl Into<String>,
        platform: MusicPlatform,
        title: impl Into<String>,
        artist: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            platform,
            source_id: None,
            title: title.into(),
            artist: artist.into(),
            album: "未知专辑".to_string(),
            album_id: None,
            cover_url: None,
            duration_secs: 0,
            track_no: 1,
            year: None,
            qualities: Quality::all().to_vec(),
            vip: false,
            lyric: None,
            raw: None,
        }
    }

    pub fn with_album(mut self, album: impl Into<String>) -> Self {
        self.album = album.into();
        self
    }

    pub fn with_cover(mut self, cover: impl Into<String>) -> Self {
        self.cover_url = Some(cover.into());
        self
    }

    pub fn with_duration(mut self, seconds: u32) -> Self {
        self.duration_secs = seconds;
        self
    }

    pub fn with_track_no(mut self, track_no: u32) -> Self {
        self.track_no = track_no;
        self
    }

    pub fn with_year(mut self, year: i32) -> Self {
        self.year = Some(year);
        self
    }

    pub fn with_qualities(mut self, qualities: Vec<Quality>) -> Self {
        self.qualities = qualities;
        self
    }

    pub fn with_source(mut self, source_id: impl Into<String>) -> Self {
        self.source_id = Some(source_id.into());
        self
    }

    pub fn best_quality(&self) -> Quality {
        self.qualities
            .iter()
            .copied()
            .max()
            .unwrap_or(Quality::Standard)
    }

    pub fn supports(&self, quality: Quality) -> bool {
        self.qualities.contains(&quality)
    }

    pub fn display_name(&self) -> String {
        format!("{} - {}", self.title, self.artist)
    }

    pub fn duration_display(&self) -> String {
        format_duration(self.duration_secs)
    }

    /// A normalization key used when matching songs across platforms.
    pub fn match_key(&self) -> String {
        normalize_for_match(&format!("{} {}", self.title, self.artist))
    }
}

pub fn format_duration(seconds: u32) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

/// Lower-cases, strips punctuation and whitespace so `周杰伦 - 晴天` matches
/// `晴天 (周杰伦)`.
pub fn normalize_for_match(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric() || is_cjk(*ch))
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamInfo {
    pub url: String,
    pub quality: Quality,
    pub ext: String,
    pub size_bytes: Option<u64>,
    pub bitrate_kbps: Option<u32>,
    /// Human readable provider/source identifier that served this URL.
    pub source: String,
    /// Extra request headers such as `Referer`.
    pub headers: Vec<(String, String)>,
}

impl StreamInfo {
    pub fn new(url: impl Into<String>, quality: Quality, source: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            quality,
            ext: quality.extension().to_string(),
            size_bytes: None,
            bitrate_kbps: None,
            source: source.into(),
            headers: Vec::new(),
        }
    }

    /// Infers the real quality from the URL extension and bitrate metadata.
    /// LX scripts often return a lower-quality URL instead of reporting an
    /// error, so the requested quality alone must not be trusted.
    pub fn detected_quality(&self, requested: Quality) -> Option<Quality> {
        let ext = audio_extension(&self.url).or_else(|| audio_extension(&self.ext));
        let bitrate = self.bitrate_kbps.unwrap_or(0);
        match ext.as_deref() {
            Some("flac") | Some("ape") | Some("wav") => {
                if bitrate >= 1500 || (bitrate == 0 && requested == Quality::HiRes) {
                    Some(Quality::HiRes)
                } else {
                    Some(Quality::Lossless)
                }
            }
            Some("mp3") | Some("m4a") | Some("aac") | Some("ogg") | Some("opus") => {
                if bitrate >= 320 {
                    Some(Quality::High)
                } else if bitrate > 0 {
                    Some(Quality::Standard)
                } else if requested <= Quality::High {
                    Some(requested)
                } else {
                    Some(Quality::Standard)
                }
            }
            _ => {
                if bitrate >= 1500 {
                    Some(Quality::HiRes)
                } else if bitrate >= 900 {
                    Some(Quality::Lossless)
                } else if bitrate >= 320 {
                    Some(Quality::High)
                } else if bitrate > 0 {
                    Some(Quality::Standard)
                } else {
                    None
                }
            }
        }
    }

    pub fn with_ext(mut self, ext: impl Into<String>) -> Self {
        let ext = ext.into();
        if !ext.trim().is_empty() {
            self.ext = ext.trim_start_matches('.').to_ascii_lowercase();
        }
        self
    }

    pub fn with_size(mut self, size: u64) -> Self {
        self.size_bytes = Some(size);
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

fn audio_extension(value: &str) -> Option<String> {
    let path = value.split(['?', '#']).next().unwrap_or(value);
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "flac" | "ape" | "wav" | "mp3" | "m4a" | "aac" | "ogg" | "opus"
    )
    .then_some(ext)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LyricInfo {
    pub text: String,
    pub translated: Option<String>,
}

impl LyricInfo {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Merges translated lines into the original LRC when timestamps match.
    pub fn merged_lrc(&self) -> String {
        match &self.translated {
            None => self.text.clone(),
            Some(translated) if translated.trim().is_empty() => self.text.clone(),
            Some(translated) => merge_translation(&self.text, translated),
        }
    }
}

fn merge_translation(original: &str, translated: &str) -> String {
    use std::collections::HashMap;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for line in translated.lines() {
        if let Some((stamp, text)) = split_lrc_line(line) {
            map.entry(stamp.to_string())
                .or_default()
                .push(text.to_string());
        }
    }
    let mut out = String::new();
    for line in original.lines() {
        out.push_str(line);
        out.push('\n');
        if let Some((stamp, _)) = split_lrc_line(line) {
            if let Some(extra) = map.get(stamp) {
                out.push_str(stamp);
                out.push(' ');
                out.push_str(&extra.join(" / "));
                out.push('\n');
            }
        }
    }
    out
}

fn split_lrc_line(line: &str) -> Option<(&str, &str)> {
    let start = line.find('[')?;
    let end = line[start..].find(']')? + start;
    Some((&line[start..=end], line[end + 1..].trim()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub tracks: Vec<Track>,
    pub total: u64,
}

impl SearchResult {
    pub fn empty() -> Self {
        Self {
            tracks: Vec::new(),
            total: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_normalizes_tracks() {
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦")
            .with_album("叶惠美")
            .with_track_no(3)
            .with_year(2003)
            .with_duration(269);
        assert_eq!(track.display_name(), "晴天 - 周杰伦");
        assert_eq!(track.duration_display(), "04:29");
        assert_eq!(track.best_quality(), Quality::HiRes);
        assert_eq!(track.match_key(), normalize_for_match("晴天周杰伦"));
    }

    #[test]
    fn merges_translated_lyrics() {
        let info = LyricInfo {
            text: "[00:01.00]hello\n[00:02.00]world\n".to_string(),
            translated: Some("[00:01.00]你好\n[00:02.00]世界\n".to_string()),
        };
        let merged = info.merged_lrc();
        assert!(merged.contains("[00:01.00]hello\n[00:01.00] 你好"));
        assert!(merged.contains("[00:02.00]world\n[00:02.00] 世界"));
    }
}
