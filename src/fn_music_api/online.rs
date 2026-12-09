//! 官方 App 在线曲目桥接。
//!
//! 兼容层原来的搜索、播放、歌词、封面全部只认本地音乐索引。用户在官方
//! App 里搜索一首尚未下载的歌时，服务端只能返回空结果；即使强行塞入在线
//! 歌曲，`/track/stream` 也会因为 GUID 找不到本地文件而 404。
//!
//! 这里为在线曲目生成一个稳定的 32 位 GUID，并把完整的 `Track` 暂存在
//! 进程内注册表里。搜索接口返回在线结果时注册，播放/歌词/封面接口再按
//! GUID 反查。GUID 与本地索引的 MD5 格式一致，官方客户端不需要理解
//! “在线/本地”的差异。

use std::{
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use serde_json::{json, Value};

use crate::{
    app::AppState,
    core::{MusicPlatform, Track},
    fn_music_api::{
        library::{album_guid, artist_vo},
        protocol::md5_hex,
    },
};

/// 注册表上限。搜索结果通常会同时注册几十首，给足余量即可。
const MAX_TRACKS: usize = 20_000;
/// 播放票据缓存上限。
const MAX_TICKETS: usize = 5_000;
/// 播放票据复用时间，与 `PlaybackService` 的会话 TTL 保持一致。
const TICKET_TTL: Duration = Duration::from_secs(30 * 60);
/// 在线搜索超时，避免网络抖动把官方 App 的搜索页卡死。
const SEARCH_TIMEOUT: Duration = Duration::from_secs(10);

fn tracks() -> &'static RwLock<HashMap<String, (Track, Instant)>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, (Track, Instant)>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

fn tickets() -> &'static RwLock<HashMap<String, (String, Instant)>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, (String, Instant)>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 在线曲目的稳定 GUID。同一平台同一首歌多次搜索得到同一个 GUID。
pub fn guid_for(track: &Track) -> String {
    md5_hex(&format!("fn-online:{}:{}", track.platform.key(), track.id))
}

/// 注册一首在线曲目并返回 GUID。
pub fn remember(track: &Track) -> String {
    let guid = guid_for(track);
    let mut registry = tracks().write();
    if registry.len() >= MAX_TRACKS && !registry.contains_key(&guid) {
        // HashMap 没有顺序，直接清理一半最旧的条目，避免每次插入都做
        // 全表扫描。搜索注册表丢失只会让旧搜索结果失效，不影响新搜索。
        let mut items: Vec<(String, Instant)> = registry
            .iter()
            .map(|(key, (_, created))| (key.clone(), *created))
            .collect();
        items.sort_by_key(|(_, created)| *created);
        for (key, _) in items.into_iter().take(MAX_TRACKS / 2) {
            registry.remove(&key);
        }
    }
    registry.insert(guid.clone(), (track.clone(), Instant::now()));
    guid
}

/// 按 GUID 反查在线曲目。
pub fn lookup(guid: &str) -> Option<Track> {
    tracks().read().get(guid).map(|(track, _)| track.clone())
}

/// 判断 GUID 是否属于在线注册表。
pub fn is_online(guid: &str) -> bool {
    tracks().read().contains_key(guid)
}

/// 记录 GUID 对应的播放票据，后续 Range 请求直接复用，避免每一段都重新
/// 向音乐平台解析一次音频地址。
pub fn remember_ticket(guid: &str, ticket_id: &str) {
    let mut registry = tickets().write();
    if registry.len() >= MAX_TICKETS && !registry.contains_key(guid) {
        if let Some(oldest) = registry
            .iter()
            .min_by_key(|(_, (_, created))| *created)
            .map(|(key, _)| key.clone())
        {
            registry.remove(&oldest);
        }
    }
    registry.insert(guid.to_string(), (ticket_id.to_string(), Instant::now()));
}

/// 取仍然有效的播放票据。
pub fn ticket(guid: &str) -> Option<String> {
    let registry = tickets().read();
    let (ticket, created) = registry.get(guid)?;
    if created.elapsed() < TICKET_TTL {
        Some(ticket.clone())
    } else {
        None
    }
}

/// 搜索框联想。只查 QQ 的搜索联想接口，不发普通搜索请求；输入过程中每次
/// 按键都会调用它，不能为了补全结果再等普通搜索的超时。
pub async fn search_suggest(state: &AppState, keyword: &str, limit: u32) -> Vec<Track> {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Vec::new();
    }
    let limit = limit.clamp(1, 10);
    match tokio::time::timeout(
        std::time::Duration::from_secs(4),
        state
            .providers
            .search_top(MusicPlatform::QQMusic, keyword, limit),
    )
    .await
    {
        Ok(Ok(tracks)) => tracks,
        _ => Vec::new(),
    }
}

/// 在线搜索。先取 QQ 搜索联想里的高置信度原曲，再合并普通搜索结果；这样
/// “稻香”这类纯歌名不会一打开就是翻唱和 UGC。普通搜索失败时仍返回联想
/// 命中的原曲。
pub async fn search(state: &AppState, keyword: &str, page: u32, limit: u32) -> Vec<Track> {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Vec::new();
    }
    let limit = limit.clamp(1, 50);
    let future = async {
        let top = state
            .providers
            .search_top(MusicPlatform::QQMusic, keyword, 4);
        let normal = tokio::time::timeout(
            std::time::Duration::from_millis(2200),
            state
                .providers
                .search(MusicPlatform::QQMusic, keyword, page.max(1), limit),
        );
        let (top, normal) = tokio::join!(top, normal);
        let top = top.unwrap_or_default();
        let normal = normal
            .ok()
            .and_then(|result| result.ok())
            .unwrap_or_default();
        (top, normal)
    };
    match tokio::time::timeout(SEARCH_TIMEOUT, future).await {
        Ok((top, normal)) => {
            let mut tracks = top;
            for track in normal {
                if !tracks
                    .iter()
                    .any(|existing| existing.platform == track.platform && existing.id == track.id)
                {
                    tracks.push(track);
                }
            }
            // QQ 没有结果时才查网易云。网易云搜索在部分网络下明显更慢，
            // 放到兜底路径可以避免每次搜索都多等几秒。
            if tracks.is_empty() {
                if let Ok(Ok(netease)) = tokio::time::timeout(
                    std::time::Duration::from_secs(6),
                    state
                        .providers
                        .search(MusicPlatform::Netease, keyword, page.max(1), limit),
                )
                .await
                {
                    tracks = netease;
                }
            }
            tracks.truncate(limit as usize);
            tracks
        }
        Err(_) => {
            tracing::warn!(keyword, "官方 App 在线搜索超时，返回空结果");
            Vec::new()
        }
    }
}

/// 在线曲目的官方 Track VO。
pub fn track_vo(track: &Track, guid: &str) -> Value {
    let album = if track.album.trim().is_empty() {
        "未知专辑".to_string()
    } else {
        track.album.clone()
    };
    let artist = if track.artist.trim().is_empty() {
        "未知艺术家".to_string()
    } else {
        track.artist.clone()
    };
    json!({
        "guid": guid,
        "title": track.title,
        "coverId": guid,
        "year": track.year,
        "discNo": 0,
        "trackNo": track.track_no,
        "isrc": Value::Null,
        "duration": i64::from(track.duration_secs) * 1000,
        "isCue": false,
        "createdAt": 0,
        "updatedAt": 0,
        "album": {
            "guid": album_guid(&album),
            "name": album,
            "coverId": guid,
            "releaseDate": Value::Null,
            "barcode": Value::Null,
            "createdAt": 0,
            "updatedAt": 0,
            "artists": [artist_vo(&artist)],
            "trackCount": 1,
        },
        "artists": [artist_vo(&artist)],
        "genres": [],
        "audioSpec": online_audio_spec(),
        "isFavorite": false,
        "accessStatus": 0,
        "hasLyric": true,
    })
}

fn online_audio_spec() -> Value {
    json!({
        "path": "",
        "extension": "mp3",
        "format": "mp3",
        "size": 0,
        "sampleRate": 0,
        "bitDepth": 0,
        "bitrate": 320,
        "channel": 2,
        "channels": 2,
        "codec": "mp3",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Quality;

    fn track() -> Track {
        Track::new("003abc", MusicPlatform::QQMusic, "稻香", "周杰伦")
            .with_album("魔杰座")
            .with_duration(223)
            .with_qualities(vec![Quality::High])
    }

    #[test]
    fn guid_is_stable_and_resolves_track() {
        let first = remember(&track());
        let second = guid_for(&track());
        assert_eq!(first, second);
        assert_eq!(lookup(&first).unwrap().title, "稻香");
        assert!(lookup("ffffffffffffffffffffffffffffffff").is_none());
    }

    #[test]
    fn track_vo_uses_official_fields() {
        let value = track_vo(&track(), "abc");
        assert_eq!(value["title"], "稻香");
        assert_eq!(value["duration"], 223_000);
        assert_eq!(value["album"]["name"], "魔杰座");
        assert_eq!(value["artists"][0]["name"], "周杰伦");
        assert_eq!(value["coverId"], "abc");
    }
}
