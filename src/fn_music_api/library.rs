//! 曲库视图：把 Flux Music 的音乐索引映射成飞牛音乐的 VO 结构。
//!
//! 官方模型是「共享库 → 音频文件 → 曲目」，Flux Music 的索引是「文件 + 标签」。
//! 这里按文件一一对应：每个索引条目就是一个飞牛曲目，GUID 由文件绝对路径
//! 派生，稳定且不可遍历。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::{
    app::AppState,
    storage::{fn_music_repo::epoch_millis, music_index_repo::MusicIndexEntry},
};

use super::protocol::md5_hex;

/// 曲目的不透明标识符：文件路径的 MD5。
pub fn track_guid(path: &str) -> String {
    md5_hex(&format!("track:{path}"))
}

/// 专辑的标识符。
pub fn album_guid(name: &str) -> String {
    md5_hex(&format!("album:{name}"))
}

/// 艺术家的标识符。
pub fn artist_guid(name: &str) -> String {
    md5_hex(&format!("artist:{name}"))
}

/// 一次请求内的曲库快照。
pub struct Library {
    pub entries: Vec<MusicIndexEntry>,
}

impl Library {
    /// 从内存索引取一份快照。
    pub fn load(state: &AppState) -> Self {
        Self {
            entries: state.music_index.all_entries(),
        }
    }

    pub fn find(&self, guid: &str) -> Option<&MusicIndexEntry> {
        self.entries
            .iter()
            .find(|entry| track_guid(&entry.path) == guid)
    }

    /// 曲目显示用艺术家：标签缺失时回退到“作者/专辑/文件”目录结构。
    pub fn display_artist(entry: &MusicIndexEntry) -> String {
        if !entry.artist.trim().is_empty() && entry.artist != "未知艺术家" {
            return entry.artist.clone();
        }
        Self::path_folder(entry, 2).unwrap_or_else(|| "未知艺术家".to_string())
    }

    /// 曲目显示用专辑：标签缺失时回退到“作者/专辑/文件”目录结构。
    pub fn display_album(entry: &MusicIndexEntry) -> String {
        if !entry.album.trim().is_empty() && entry.album != "未知专辑" {
            return entry.album.clone();
        }
        Self::path_folder(entry, 1).unwrap_or_else(|| "未知专辑".to_string())
    }

    fn path_folder(entry: &MusicIndexEntry, levels_up: usize) -> Option<String> {
        let mut path = std::path::Path::new(&entry.path).parent();
        for _ in 1..levels_up {
            path = path?.parent();
        }
        let name = path?.file_name()?.to_str()?.trim();
        if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        }
    }

    /// 按专辑名分组。
    pub fn albums(&self) -> Vec<AlbumGroup<'_>> {
        let mut groups: HashMap<String, Vec<&MusicIndexEntry>> = HashMap::new();
        for entry in &self.entries {
            let name = Self::display_album(entry);
            groups.entry(name).or_default().push(entry);
        }
        let mut albums: Vec<AlbumGroup> = groups
            .into_iter()
            .map(|(name, entries)| AlbumGroup { name, entries })
            .collect();
        albums.sort_by(|left, right| left.name.cmp(&right.name));
        albums
    }

    /// 按艺术家分组。
    pub fn artists(&self) -> Vec<ArtistGroup<'_>> {
        let mut groups: HashMap<String, Vec<&MusicIndexEntry>> = HashMap::new();
        for entry in &self.entries {
            let name = Self::display_artist(entry);
            groups.entry(name).or_default().push(entry);
        }
        let mut artists: Vec<ArtistGroup> = groups
            .into_iter()
            .map(|(name, entries)| ArtistGroup { name, entries })
            .collect();
        artists.sort_by(|left, right| left.name.cmp(&right.name));
        artists
    }

    /// 艺术家关联的专辑。
    pub fn albums_of_artist(&self, artist: &str) -> Vec<AlbumGroup<'_>> {
        self.albums()
            .into_iter()
            .filter(|album| {
                album
                    .entries
                    .iter()
                    .any(|entry| Self::display_artist(entry) == artist)
            })
            .collect()
    }
}

/// 一个专辑分组。
pub struct AlbumGroup<'a> {
    pub name: String,
    pub entries: Vec<&'a MusicIndexEntry>,
}

/// 一个艺术家分组。
pub struct ArtistGroup<'a> {
    pub name: String,
    pub entries: Vec<&'a MusicIndexEntry>,
}

/// 专辑 VO。
pub fn album_vo(name: &str, entries: &[&MusicIndexEntry]) -> Value {
    let artists: Vec<String> = {
        let mut names: Vec<String> = entries
            .iter()
            .map(|entry| Library::display_artist(entry))
            .filter(|value| !value.trim().is_empty() && value != "未知艺术家")
            .collect();
        names.sort();
        names.dedup();
        names
    };
    let created = entries
        .iter()
        .map(|entry| epoch_millis(&entry.created_at) / 1000)
        .min()
        .unwrap_or_default();
    let updated = entries
        .iter()
        .map(|entry| epoch_millis(&entry.updated_at) / 1000)
        .max()
        .unwrap_or_default();
    let cover_id = entries
        .first()
        .map(|entry| json!(track_guid(&entry.path)))
        .unwrap_or(Value::Null);
    json!({
        "guid": album_guid(name),
        "name": name,
        "coverId": cover_id,
        "releaseDate": Value::Null,
        "barcode": Value::Null,
        "createdAt": created,
        "updatedAt": updated,
        "artists": artists
            .iter()
            .map(|artist| artist_vo(artist))
            .collect::<Vec<Value>>(),
        "trackCount": entries.len(),
    })
}

/// 艺术家 VO。
pub fn artist_vo(name: &str) -> Value {
    json!({
        "guid": artist_guid(name),
        "name": name,
        "coverId": Value::Null,
        "createdAt": 0,
        "updatedAt": 0,
    })
}

/// 音频规格。Flux Music 的索引只记录文件大小、时长与扩展名，码率按
/// `文件字节 * 8 / 时长` 估算。官方 App 会把这个字段直接显示在播放页；
/// 以前固定写 0，客户端会退回自己的默认档位（常见是 192 kbps），看起来
/// 像是服务端只给了 192k。这里回填真实平均码率（单位 kbps）。
pub fn audio_spec(entry: &MusicIndexEntry) -> Value {
    let duration = u64::from(entry.duration_secs);
    let bitrate_kbps = entry
        .file_size
        .saturating_mul(8)
        .checked_div(duration)
        .map(|value| value / 1000)
        .unwrap_or(0);
    json!({
        "path": entry.path,
        "extension": entry.ext,
        "format": entry.ext,
        "size": entry.file_size,
        "sampleRate": 0,
        "bitDepth": 0,
        "bitrate": bitrate_kbps,
        "channel": 0,
        "channels": 0,
        "codec": entry.ext,
    })
}

/// 曲目 VO。
pub fn track_vo(entry: &MusicIndexEntry, favorite: bool) -> Value {
    let album_name = Library::display_album(entry);
    let artist_name = Library::display_artist(entry);
    json!({
        "guid": track_guid(&entry.path),
        "title": entry.title,
        "coverId": track_guid(&entry.path),
        "year": Value::Null,
        "discNo": 0,
        "trackNo": 0,
        "isrc": Value::Null,
        "duration": i64::from(entry.duration_secs) * 1000,
        "isCue": false,
        "createdAt": epoch_millis(&entry.created_at) / 1000,
        "updatedAt": epoch_millis(&entry.updated_at) / 1000,
        "album": album_vo(&album_name, std::slice::from_ref(&entry)),
        "artists": [artist_vo(&artist_name)],
        "genres": [],
        "audioSpec": audio_spec(entry),
        "isFavorite": favorite,
        "accessStatus": 0,
        "hasLyric": true,
    })
}

/// 曲目 VO（带专辑曲目数）。
pub fn track_vo_with_album(
    entry: &MusicIndexEntry,
    favorite: bool,
    album_track_count: usize,
) -> Value {
    let mut value = track_vo(entry, favorite);
    if let Some(album) = value.get_mut("album") {
        if let Some(map) = album.as_object_mut() {
            map.insert("trackCount".to_string(), json!(album_track_count));
        }
    }
    value
}

/// 收藏集合。
pub fn favorite_set(guids: &[String]) -> HashSet<String> {
    guids.iter().cloned().collect()
}

/// 关键字匹配：标题、艺术家、专辑任一命中即可；多个空格分隔的关键字
/// 需要全部命中（例如“晴天 周杰伦”可以同时匹配标题和作者）。
pub fn matches_keyword(entry: &MusicIndexEntry, keyword: &str) -> bool {
    let keyword = keyword.trim().to_lowercase();
    if keyword.is_empty() {
        return true;
    }
    let haystack = format!(
        "{} {} {} {}",
        entry.title.to_lowercase(),
        entry.artist.to_lowercase(),
        entry.album.to_lowercase(),
        entry.path.to_lowercase()
    );
    keyword
        .split_whitespace()
        .all(|part| haystack.contains(part))
}

/// 排序。官方用 `字段,方向` 的形式，例如 `createdAt,desc`。
pub fn sort_entries(entries: &mut [MusicIndexEntry], sort: &str) {
    let sort = sort.trim();
    if sort.is_empty() {
        return;
    }
    let (field, desc) = match sort.split_once(',') {
        Some((field, direction)) => (field.trim(), direction.trim().eq_ignore_ascii_case("desc")),
        None => (sort, false),
    };
    match field {
        "title" => entries.sort_by(|left, right| left.title.cmp(&right.title)),
        "artist" => entries.sort_by(|left, right| left.artist.cmp(&right.artist)),
        "album" => entries.sort_by(|left, right| left.album.cmp(&right.album)),
        "updatedAt" => entries.sort_by(|left, right| left.updated_at.cmp(&right.updated_at)),
        _ => entries.sort_by(|left, right| left.created_at.cmp(&right.created_at)),
    }
    if desc {
        entries.reverse();
    }
}

/// 艺术家分组里的曲目数。
pub fn artist_track_count(group: &ArtistGroup) -> usize {
    group.entries.len()
}

/// 艺术家分组里的专辑数。
pub fn artist_album_count(group: &ArtistGroup) -> usize {
    let albums: HashSet<&str> = group
        .entries
        .iter()
        .map(|entry| entry.album.as_str())
        .collect();
    albums.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Quality;

    fn entry(path: &str, title: &str, artist: &str, album: &str) -> MusicIndexEntry {
        MusicIndexEntry::new(
            format!("{title}{artist}"),
            Quality::Lossless,
            "local",
            "",
            title,
            artist,
            album,
            path,
            1024,
            "flac",
            200,
            "scan",
        )
    }

    #[test]
    fn guids_are_stable_and_distinct() {
        let left = track_guid("/music/a.flac");
        let right = track_guid("/music/a.flac");
        assert_eq!(left, right);
        assert_ne!(left, track_guid("/music/b.flac"));
        assert_ne!(album_guid("A"), artist_guid("A"));
    }

    #[test]
    fn track_vo_exposes_the_official_fields() {
        let item = entry("/music/a.flac", "晴天", "周杰伦", "叶惠美");
        let value = track_vo(&item, true);
        assert_eq!(value["title"], "晴天");
        assert_eq!(value["duration"], 200_000);
        assert_eq!(value["isFavorite"], true);
        assert_eq!(value["artists"][0]["name"], "周杰伦");
        assert_eq!(value["album"]["name"], "叶惠美");
        assert_eq!(value["audioSpec"]["extension"], "flac");
        assert_eq!(value["audioSpec"]["bitrate"], 0);
    }

    #[test]
    fn audio_spec_reports_average_bitrate_in_kbps() {
        let item = MusicIndexEntry::new(
            "song-key",
            Quality::Standard,
            "local",
            "",
            "夜空中最亮的星",
            "小朱",
            "夜空中最亮的星",
            "/music/night-star.mp3",
            3_758_679,
            "mp3",
            266,
            "scan",
        );
        assert_eq!(audio_spec(&item)["bitrate"], 113);
    }

    #[test]
    fn keyword_matching_is_case_insensitive() {
        let item = entry("/music/a.flac", "Sunny", "Jay", "Album");
        assert!(matches_keyword(&item, "sunny"));
        assert!(matches_keyword(&item, "jay"));
        assert!(matches_keyword(&item, "sunny jay"));
        assert!(!matches_keyword(&item, "rainy"));
    }
}
