//! 飞牛音乐 App 的封面补齐。
//!
//! 很多早期下载的曲目只有音频文件，没有 `cover.jpg`，也没有内嵌封面；
//! 官方 App 会显示统一的占位图。这里在本地没有封面时，按「歌名 + 歌手」
//! 到 QQ 音乐公开搜索接口补一张专辑封面，下载后写入 `<data_dir>/cover-cache`，
//! 之后由 `static_cover` 直接读缓存。封面只是展示用途，匹配失败时仍然返回
//! 原来的 Flux Music 占位图，不影响播放。

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::Value;

use crate::{
    fn_music_api::library::{track_guid, Library},
    storage::music_index_repo::MusicIndexEntry,
};

const SEARCH_URL: &str = "https://c.y.qq.com/soso/fcgi-bin/client_search_cp";
const COVER_TEMPLATE: &str = "https://y.gtimg.cn/music/photo_new/T002R800x800M000";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const FAILURE_COOLDOWN: Duration = Duration::from_secs(600);
const MAX_COVER_BYTES: usize = 20 * 1024 * 1024;

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static FAILURES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

#[derive(Debug, Clone)]
struct Candidate {
    cover_mid: String,
    title: String,
    artist: String,
    album: String,
    duration_secs: u32,
}

/// 在线补封面。返回 `None` 表示没有匹配结果、网络失败或图片格式不可用。
pub async fn online_cover(
    entry: &MusicIndexEntry,
    data_dir: &Path,
) -> Option<(Vec<u8>, &'static str)> {
    let key = track_guid(&entry.path);
    if let Some(image) = read_disk_cache(data_dir, &key) {
        return Some(image);
    }
    if recently_failed(&key) {
        return None;
    }

    let query = search_query(entry);
    let result = tokio::time::timeout(REQUEST_TIMEOUT, fetch_cover(&query, entry))
        .await
        .ok()
        .flatten();
    match result {
        Some((bytes, content_type)) => {
            write_disk_cache(data_dir, &key, &bytes);
            clear_failure(&key);
            Some((bytes, content_type))
        }
        None => {
            mark_failed(&key);
            None
        }
    }
}

fn search_query(entry: &MusicIndexEntry) -> String {
    let title = search_title(&entry.title);
    let artist = Library::display_artist(entry);
    if artist.trim().is_empty() || artist == "未知艺术家" {
        title
    } else {
        format!("{title} {artist}")
    }
}

/// 去掉“(翻自 …)”“（Cover …）”“(Live)”这类版本说明，留下能用于搜索的主标题。
fn search_title(title: &str) -> String {
    let mut output = String::new();
    let mut depth = 0usize;
    for character in title.chars() {
        match character {
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => output.push(character),
            _ => {}
        }
    }
    let cleaned = output.trim().trim_matches('-').trim();
    if cleaned.is_empty() {
        title.trim().to_string()
    } else {
        cleaned.to_string()
    }
}

/// 在线搜索结果自带的封面 URL。官方 App 通过 `/static/cover` 拉取时，
/// 这里直接代理平台图片，避免为每首临时歌曲落盘。
pub async fn fetch_remote_cover(url: &str) -> Option<(Vec<u8>, &'static str)> {
    let url = url.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let referer = if url.contains("qq.com") || url.contains("gtimg.cn") || url.contains("y.qq.com")
    {
        "https://y.qq.com/"
    } else if url.contains("163.com") || url.contains("126.net") {
        "https://music.163.com/"
    } else {
        "https://y.qq.com/"
    };
    let response = client()
        .get(url)
        .header("Referer", referer)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.len() < 1024 || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    image_content_type(&bytes).map(|content_type| (bytes.to_vec(), content_type))
}

async fn fetch_cover(query: &str, entry: &MusicIndexEntry) -> Option<(Vec<u8>, &'static str)> {
    let candidates = search_candidates(query).await?;
    let best = pick_candidate(entry, &candidates)?;
    let url = format!("{COVER_TEMPLATE}{}.jpg", best.cover_mid);
    let response = client()
        .get(url)
        .header("Referer", "https://y.qq.com/")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.len() < 1024 || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    image_content_type(&bytes).map(|content_type| (bytes.to_vec(), content_type))
}

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(Duration::from_secs(2))
            .user_agent(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Chrome/120.0 Safari/537.36",
            )
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

async fn search_candidates(query: &str) -> Option<Vec<Candidate>> {
    if query.trim().is_empty() {
        return None;
    }
    let response = client()
        .get(SEARCH_URL)
        .query(&[
            ("p", "1"),
            ("n", "10"),
            ("w", query),
            ("format", "json"),
            ("cr", "1"),
            ("new_json", "1"),
        ])
        .header("Referer", "https://y.qq.com/")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    Some(parse_candidates(&value))
}

fn parse_candidates(value: &Value) -> Vec<Candidate> {
    let Some(songs) = value.pointer("/data/song/list").and_then(Value::as_array) else {
        return Vec::new();
    };
    songs
        .iter()
        .filter_map(|song| {
            let title = song
                .get("name")
                .or_else(|| song.get("title"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if title.is_empty() {
                return None;
            }
            let artist = song
                .get("singer")
                .and_then(Value::as_array)
                .map(|artists| {
                    artists
                        .iter()
                        .filter_map(|item| item.get("name").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            let album = song
                .pointer("/album/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            let cover_mid = song
                .pointer("/album/mid")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    song.pointer("/album/pmid")
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                })
                .unwrap_or_default()
                .trim()
                .to_string();
            if cover_mid.is_empty() || !cover_mid.chars().all(is_cover_mid_char) {
                return None;
            }
            Some(Candidate {
                cover_mid,
                title,
                artist,
                album,
                duration_secs: song.get("interval").and_then(Value::as_u64).unwrap_or(0) as u32,
            })
        })
        .collect()
}

fn is_cover_mid_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '-'
}

fn candidate_score(entry: &MusicIndexEntry, candidate: &Candidate) -> i32 {
    let wanted_title = normalize(&search_title(&entry.title));
    let wanted_artist = normalize(&Library::display_artist(entry));
    let wanted_album = normalize(&Library::display_album(entry));
    let title = normalize(&search_title(&candidate.title));
    let title_score = if title == wanted_title {
        100
    } else if !title.is_empty()
        && !wanted_title.is_empty()
        && (title.contains(&wanted_title) || wanted_title.contains(&title))
    {
        50
    } else {
        return 0;
    };

    let artist_score = if !wanted_artist.is_empty()
        && !candidate.artist.is_empty()
        && (normalize(&candidate.artist).contains(&wanted_artist)
            || wanted_artist.contains(&normalize(&candidate.artist)))
    {
        30
    } else {
        0
    };
    let album_score = if !wanted_album.is_empty()
        && !candidate.album.is_empty()
        && (normalize(&candidate.album).contains(&wanted_album)
            || wanted_album.contains(&normalize(&candidate.album)))
    {
        10
    } else {
        0
    };
    title_score
        + artist_score
        + album_score
        + duration_score(entry.duration_secs, candidate.duration_secs)
}

fn pick_candidate(entry: &MusicIndexEntry, candidates: &[Candidate]) -> Option<Candidate> {
    candidates
        .iter()
        .filter_map(|candidate| {
            let score = candidate_score(entry, candidate);
            (score >= 70).then_some((score, candidate.clone()))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, candidate)| candidate)
}

fn duration_score(wanted: u32, actual: u32) -> i32 {
    if wanted == 0 || actual == 0 {
        return 0;
    }
    match wanted.abs_diff(actual) {
        0..=2 => 30,
        3..=5 => 20,
        6..=15 => 10,
        16..=30 => 5,
        _ => 0,
    }
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn cover_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cover-cache")
}

fn cache_file(data_dir: &Path, key: &str) -> Option<PathBuf> {
    if key.is_empty() || !key.chars().all(|character| character.is_ascii_hexdigit()) {
        return None;
    }
    Some(cover_cache_dir(data_dir).join(format!("{key}.img")))
}

fn read_disk_cache(data_dir: &Path, key: &str) -> Option<(Vec<u8>, &'static str)> {
    let path = cache_file(data_dir, key)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 1024 || bytes.len() > MAX_COVER_BYTES {
        return None;
    }
    image_content_type(&bytes).map(|content_type| (bytes, content_type))
}

fn write_disk_cache(data_dir: &Path, key: &str, bytes: &[u8]) {
    let Some(path) = cache_file(data_dir, key) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let temporary = parent.join(format!("{key}.tmp"));
    if std::fs::write(&temporary, bytes).is_ok() {
        let _ = std::fs::rename(temporary, path);
    }
}

fn recently_failed(key: &str) -> bool {
    failures()
        .lock()
        .get(key)
        .map(|at| at.elapsed() < FAILURE_COOLDOWN)
        .unwrap_or(false)
}

fn mark_failed(key: &str) {
    failures().lock().insert(key.to_string(), Instant::now());
}

fn clear_failure(key: &str) {
    failures().lock().remove(key);
}

fn failures() -> &'static Mutex<HashMap<String, Instant>> {
    FAILURES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn image_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> MusicIndexEntry {
        MusicIndexEntry::new(
            "key",
            crate::core::Quality::Standard,
            "qqmusic",
            "track",
            "夜空中最亮的星 (翻自 逃跑计划)",
            "",
            "夜空中最亮的星",
            "/vol1/1000/music/小朱/夜空中最亮的星/夜空中最亮的星 (翻自 逃跑计划).mp3",
            3_758_679,
            "mp3",
            266,
            "download",
        )
    }

    fn candidate(title: &str, artist: &str, album: &str, duration: u32) -> Candidate {
        Candidate {
            cover_mid: "0030lak94GN5Ad_0".to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration_secs: duration,
        }
    }

    #[test]
    fn picks_the_matching_artist_and_duration() {
        let chosen = pick_candidate(
            &entry(),
            &[
                candidate("夜空中最亮的星", "逃跑计划", "世界", 266),
                candidate("夜空中最亮的星", "小朱吃了几公斤", "", 266),
            ],
        )
        .unwrap();
        assert_eq!(chosen.artist, "小朱吃了几公斤");
    }

    #[test]
    fn strips_version_notes_for_search() {
        assert_eq!(
            search_title("夜空中最亮的星 (翻自 逃跑计划)"),
            "夜空中最亮的星"
        );
        assert_eq!(search_title("再见（Cover G.E.M）"), "再见");
        assert_eq!(search_title("七里香 (Live)"), "七里香");
        assert_eq!(search_title("普通歌"), "普通歌");
    }

    #[test]
    fn rejects_unrelated_titles() {
        assert!(pick_candidate(&entry(), &[candidate("完全不同的歌", "小朱", "", 266)]).is_none());
    }

    #[test]
    fn parses_qq_album_mid_and_pmid() {
        let value = serde_json::json!({
            "data": {"song": {"list": [{
                "name": "夜空中最亮的星",
                "singer": [{"name": "小朱吃了几公斤"}],
                "album": {"name": "", "mid": "", "pmid": "0030lak94GN5Ad_0"},
                "interval": 266
            }]}}
        });
        let candidates = parse_candidates(&value);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].cover_mid, "0030lak94GN5Ad_0");
    }

    #[test]
    fn image_sniffing_rejects_html() {
        assert!(image_content_type(b"<html>not found</html>").is_none());
        assert_eq!(
            image_content_type(&[0xFF, 0xD8, 0xFF, 0x00]),
            Some("image/jpeg")
        );
    }
}
