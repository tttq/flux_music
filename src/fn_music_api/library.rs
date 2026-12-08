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

    /// 按专辑名分组。
    pub fn albums(&self) -> Vec<AlbumGroup<'_>> {
        let mut groups: HashMap<String, Vec<&MusicIndexEntry>> = HashMap::new();
        for entry in &self.entries {
            let name = if entry.album.trim().is_empty() {
                "未知专辑".to_string()
            } else {
                entry.album.clone()
            };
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
            let name = if entry.artist.trim().is_empty() {
                "未知艺术家".to_string()
            } else {
                entry.artist.clone()
            };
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
            .filter(|album| album.entries.iter().any(|entry| entry.artist == artist))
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
            .map(|entry| entry.artist.clone())
            .filter(|value| !value.trim().is_empty())
            .collect();
        names.sort();
        names.dedup();
        names
    };
    let created = entries
        .iter()
        .map(|entry| epoch_millis(&entry.created_at))
        .min()
        .unwrap_or_default();
    let updated = entries
        .iter()
        .map(|entry| epoch_millis(&entry.updated_at))
        .max()
        .unwrap_or_default();
    json!({
        "guid": album_guid(name),
        "name": name,
        "coverId": Value::Null,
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

/// 音频规格。Flux Music 的索引只记录文件大小与扩展名，其余字段留空。
pub fn audio_spec(entry: &MusicIndexEntry) -> Value {
    json!({
        "path": entry.path,
        "extension": entry.ext,
        "format": entry.ext,
        "size": entry.file_size,
        "sampleRate": 0,
        "bitDepth": 0,
        "bitrate": 0,
        "channel": 0,
        "channels": 0,
        "codec": entry.ext,
    })
}

/// 曲目 VO。
pub fn track_vo(entry: &MusicIndexEntry, favorite: bool) -> Value {
    let album_name = if entry.album.trim().is_empty() {
        "未知专辑"
    } else {
        entry.album.as_str()
    };
    let artist_name = if entry.artist.trim().is_empty() {
        "未知艺术家"
    } else {
        entry.artist.as_str()
    };
    json!({
        "guid": track_guid(&entry.path),
        "title": entry.title,
        "coverId": Value::Null,
        "year": Value::Null,
        "discNo": 0,
        "trackNo": 0,
        "isrc": Value::Null,
        "duration": i64::from(entry.duration_secs) * 1000,
        "isCue": false,
        "createdAt": epoch_millis(&entry.created_at),
        "updatedAt": epoch_millis(&entry.updated_at),
        "album": album_vo(album_name, std::slice::from_ref(&entry)),
        "artists": [artist_vo(artist_name)],
        "genres": [],
        "audioSpec": audio_spec(entry),
        "isFavorite": favorite,
        "accessStatus": 0,
        "hasLyric": false,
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

/// 关键字匹配：标题、艺术家、专辑任一命中即可。
pub fn matches_keyword(entry: &MusicIndexEntry, keyword: &str) -> bool {
    if keyword.trim().is_empty() {
        return true;
    }
    let keyword = keyword.trim().to_lowercase();
    entry.title.to_lowercase().contains(&keyword)
        || entry.artist.to_lowercase().contains(&keyword)
        || entry.album.to_lowercase().contains(&keyword)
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
    }

    #[test]
    fn keyword_matching_is_case_insensitive() {
        let item = entry("/music/a.flac", "Sunny", "Jay", "Album");
        assert!(matches_keyword(&item, "sunny"));
        assert!(matches_keyword(&item, "jay"));
        assert!(!matches_keyword(&item, "rainy"));
    }
}
