//! Normalization of LX source payloads into domain models.

use serde_json::Value;

use crate::core::{LyricInfo, Quality, StreamInfo, Track};

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(item) = value.get(*key) {
            if let Some(text) = item.as_str() {
                let text = text.trim();
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
            if let Some(number) = item.as_i64() {
                return Some(number.to_string());
            }
        }
    }
    None
}

fn first_u32(value: &Value, keys: &[&str]) -> Option<u32> {
    for key in keys {
        if let Some(item) = value.get(*key) {
            if let Some(number) = item.as_u64() {
                return Some(number as u32);
            }
            if let Some(number) = item.as_f64() {
                return Some(number as u32);
            }
            if let Some(text) = item.as_str() {
                if let Ok(number) = text.parse::<u32>() {
                    return Some(number);
                }
            }
        }
    }
    None
}

fn parse_duration(value: &Value, keys: &[&str]) -> u32 {
    for key in keys {
        let Some(item) = value.get(*key) else {
            continue;
        };
        if let Some(seconds) = item.as_u64() {
            return if seconds > 10_000 {
                (seconds / 1000) as u32
            } else {
                seconds as u32
            };
        }
        if let Some(text) = item.as_str() {
            if let Some((minutes, seconds)) = text.split_once(':') {
                if let (Ok(minutes), Ok(seconds)) = (minutes.parse::<u32>(), seconds.parse::<u32>())
                {
                    return minutes * 60 + seconds;
                }
            }
            if let Ok(seconds) = text.parse::<u32>() {
                return if seconds > 10_000 {
                    seconds / 1000
                } else {
                    seconds
                };
            }
        }
    }
    0
}

fn artist_of(value: &Value) -> String {
    for key in ["singer", "artists", "artist", "author"] {
        let Some(item) = value.get(key) else { continue };
        if let Some(text) = item.as_str() {
            let text = text.trim();
            if !text.is_empty() {
                return text.to_string();
            }
        }
        if let Some(array) = item.as_array() {
            let names: Vec<String> = array
                .iter()
                .filter_map(|entry| {
                    entry.as_str().map(ToString::to_string).or_else(|| {
                        entry
                            .get("name")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    })
                })
                .filter(|name| !name.trim().is_empty())
                .collect();
            if !names.is_empty() {
                return names.join(" / ");
            }
        }
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            return name.to_string();
        }
    }
    "未知艺术家".to_string()
}

fn album_of(value: &Value) -> String {
    if let Some(text) = first_string(value, &["albumName", "album_name", "alname", "albumname"]) {
        return text;
    }
    if let Some(album) = value.get("album") {
        if let Some(text) = album.as_str() {
            if !text.trim().is_empty() {
                return text.to_string();
            }
        }
        if let Some(name) = album.get("name").and_then(Value::as_str) {
            return name.to_string();
        }
    }
    "未知专辑".to_string()
}

fn cover_of(value: &Value) -> Option<String> {
    first_string(
        value,
        &[
            "img",
            "pic",
            "picUrl",
            "cover",
            "coverUrl",
            "albumPic",
            "albumPicUrl",
            "image",
        ],
    )
    .or_else(|| {
        value
            .get("album")
            .and_then(|album| first_string(album, &["picUrl", "img", "pic", "cover"]))
    })
}

fn year_of(value: &Value) -> Option<i32> {
    if let Some(year) = value.get("year").and_then(Value::as_i64) {
        return Some(year as i32);
    }
    for key in ["pubtime", "publishTime", "releaseDate"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            if let Some(year) = text.get(0..4).and_then(|year| year.parse::<i32>().ok()) {
                return Some(year);
            }
        }
    }
    None
}

fn extract_list(value: &Value) -> Vec<Value> {
    if let Some(array) = value.as_array() {
        return array.clone();
    }
    for key in ["list", "songs", "data", "result"] {
        if let Some(item) = value.get(key) {
            if let Some(array) = item.as_array() {
                return array.clone();
            }
            if item.is_object() {
                let nested = extract_list(item);
                if !nested.is_empty() {
                    return nested;
                }
            }
        }
    }
    Vec::new()
}

/// Converts a LX `search` result into unified tracks.
pub fn normalize_search(value: &Value, source_key: &str, qualities: &[Quality]) -> Vec<Track> {
    let items = extract_list(value);
    let mut tracks = Vec::new();
    for item in items {
        let Some(title) = first_string(&item, &["name", "title", "songname", "songName"]) else {
            continue;
        };
        let id = first_string(
            &item,
            &[
                "songmid",
                "songId",
                "songid",
                "id",
                "musicId",
                "rid",
                "hash",
                "copyrightId",
                "mid",
            ],
        )
        .unwrap_or_else(|| {
            use md5::Digest;
            let digest = md5::Md5::digest(item.to_string().as_bytes());
            digest.iter().map(|byte| format!("{byte:02x}")).collect()
        });
        let mut track = Track::new(id, crate::core::MusicPlatform::Lx, title, artist_of(&item));
        track.source_id = Some(source_key.to_string());
        track.album = album_of(&item);
        track.album_id = first_string(&item, &["albumId", "albumid", "albumMid"]);
        track.cover_url = cover_of(&item);
        track.duration_secs = parse_duration(&item, &["interval", "duration", "dt"]);
        track.track_no =
            first_u32(&item, &["trackNumber", "track_no", "trackNo", "index"]).unwrap_or(1);
        track.year = year_of(&item);
        track.qualities = qualities.to_vec();
        track.raw = Some(item);
        tracks.push(track);
    }
    tracks
}

fn stream_url(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() || text == "null" || text.contains("undefined") {
                None
            } else {
                Some(text.to_string())
            }
        }
        Value::Array(items) => items.iter().find_map(stream_url),
        Value::Object(_) => {
            if let Some(text) = first_string(value, &["url", "src", "playUrl", "link"]) {
                return Some(text);
            }
            for key in ["data", "result"] {
                if let Some(nested) = value.get(key) {
                    if let Some(text) = stream_url(nested) {
                        return Some(text);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Converts a LX `musicUrl` result into a stream description.
pub fn normalize_stream(value: &Value, quality: Quality, source_key: &str) -> Option<StreamInfo> {
    let value = match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                serde_json::from_str::<Value>(trimmed).unwrap_or(Value::String(trimmed.to_string()))
            } else {
                Value::String(trimmed.to_string())
            }
        }
        other => other.clone(),
    };

    let url = stream_url(&value)?;

    let mut stream = StreamInfo::new(url.clone(), quality, source_key);
    if let Some(ext) = first_string(&value, &["type", "ext", "format"]) {
        stream = stream.with_ext(ext);
    } else if let Some(ext) = url_extension(&url) {
        stream = stream.with_ext(ext);
    }
    if let Some(size) = value.get("size").and_then(Value::as_u64) {
        stream = stream.with_size(size);
    }
    if let Some(bitrate) = value.get("bitrate").and_then(Value::as_u64) {
        stream.bitrate_kbps = Some(bitrate as u32);
    }
    if let Some(headers) = value.get("headers").and_then(Value::as_object) {
        for (name, header) in headers {
            if let Some(value) = header.as_str() {
                stream = stream.with_header(name.clone(), value.to_string());
            }
        }
    }
    Some(stream)
}

fn url_extension(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "mp3" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wav" | "ape"
    ) {
        Some(ext)
    } else {
        None
    }
}

pub fn normalize_lyric(value: &Value) -> LyricInfo {
    if let Some(text) = value.as_str() {
        return LyricInfo {
            text: text.to_string(),
            translated: None,
        };
    }
    let text = first_string(value, &["lyric", "lrc", "text"]).unwrap_or_default();
    let translated = first_string(value, &["tlyric", "translated", "trans", "translate"]);
    LyricInfo { text, translated }
}

pub fn normalize_pic(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        let text = text.trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    first_string(value, &["url", "pic", "img", "picUrl", "cover"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_search_shapes() {
        let value = serde_json::json!({
            "list": [
                {
                    "songmid": "abc",
                    "name": "晴天",
                    "singer": [{"name": "周杰伦"}],
                    "albumName": "叶惠美",
                    "interval": "04:29",
                    "img": "https://example.com/cover.jpg"
                }
            ]
        });
        let tracks = normalize_search(&value, "tx", &[Quality::High]);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "晴天");
        assert_eq!(tracks[0].artist, "周杰伦");
        assert_eq!(tracks[0].album, "叶惠美");
        assert_eq!(tracks[0].duration_secs, 269);
        assert_eq!(tracks[0].source_id.as_deref(), Some("tx"));
        assert!(tracks[0].raw.is_some());
    }

    #[test]
    fn normalizes_nested_search_results() {
        let value =
            serde_json::json!({"data": {"songs": [{"id": 1, "title": "A", "artist": "B"}]}});
        let tracks = normalize_search(&value, "kw", &Quality::all());
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "1");
    }

    #[test]
    fn normalizes_stream_variants() {
        let stream = normalize_stream(
            &serde_json::json!({"url": "https://x/a.flac?token=1", "size": 100}),
            Quality::Lossless,
            "kw",
        )
        .unwrap();
        assert_eq!(stream.ext, "flac");
        assert_eq!(stream.size_bytes, Some(100));

        let stream = normalize_stream(
            &Value::String("https://x/a.mp3".to_string()),
            Quality::High,
            "kw",
        )
        .unwrap();
        assert_eq!(stream.ext, "mp3");

        for value in [
            serde_json::json!({"data": "https://x/b.flac"}),
            serde_json::json!({"result": {"playUrl": "https://x/b.flac"}}),
            serde_json::json!([{"url": "https://x/b.flac"}]),
        ] {
            let stream = normalize_stream(&value, Quality::Lossless, "kw").unwrap();
            assert_eq!(stream.url, "https://x/b.flac");
            assert_eq!(stream.ext, "flac");
        }

        assert!(
            normalize_stream(&Value::String("null".to_string()), Quality::High, "kw").is_none()
        );
    }

    #[test]
    fn normalizes_lyric_and_pic() {
        let lyric =
            normalize_lyric(&serde_json::json!({"lyric": "[00:00]a", "tlyric": "[00:00]b"}));
        assert_eq!(lyric.text, "[00:00]a");
        assert_eq!(lyric.translated.as_deref(), Some("[00:00]b"));
        assert_eq!(
            normalize_pic(&serde_json::json!({"url": "https://x/p.jpg"})).as_deref(),
            Some("https://x/p.jpg")
        );
    }
}
