//! 歌单视图：把 Flux Music 的本地歌单映射成飞牛音乐的歌单结构。
//!
//! 飞牛音乐的歌单由 GUID 标识，歌曲用曲目 GUID 关联。Flux Music 的本地歌单
//! 用自己的 `id` 标识，这里直接复用同一个 id 作为 GUID，两边一一对应。
//!
//! 手机端只展示「本地歌单」，账号歌单必须先由用户在 Web 端导入为本地歌单。
//! 本地歌单里只映射已经下载进音乐库的曲目；还没下载的快照不会出现在手机端。

use std::{collections::HashSet, path::Path};

use chrono::Local;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    app::AppState,
    core::{MusicPlatform, PlaylistOrigin, SavedPlaylist, Track},
    error::{AppError, Result},
    storage::{
        fn_music_repo::epoch_millis, music_index_repo::MusicIndexEntry, playlist_repo::PlaylistRepo,
    },
};

use super::library::{self, Library};

/// 列出手机端可见的本地歌单（只含 Imported）。
pub async fn list_local(state: &AppState) -> Result<Vec<SavedPlaylist>> {
    let repo = PlaylistRepo::new(state.db.clone());
    repo.list(PlaylistOrigin::Imported, None, 500).await
}

/// 按 GUID 查找手机端可见的本地歌单；账号歌单对兼容接口不可见。
pub async fn find(state: &AppState, guid: &str) -> Result<Option<SavedPlaylist>> {
    let repo = PlaylistRepo::new(state.db.clone());
    Ok(repo
        .get(guid)
        .await?
        .filter(|playlist| playlist.origin == PlaylistOrigin::Imported))
}

/// 歌单 VO。
pub fn playlist_vo(playlist: &SavedPlaylist) -> Value {
    json!({
        "guid": playlist.id,
        "name": playlist.name,
        "coverId": playlist.tracks.first().map(|track| json!(track.id)).unwrap_or(Value::Null),
        "createdAt": epoch_millis(&playlist.created_at.to_rfc3339()) / 1000,
        "updatedAt": epoch_millis(&playlist.updated_at.to_rfc3339()) / 1000,
        "trackCount": playlist.tracks.len(),
    })
}

/// 歌单 VO，曲目数和封面都使用手机端实际能看到的已下载曲目。
pub fn playlist_vo_with_cover(
    playlist: &SavedPlaylist,
    cover: Option<&str>,
    track_count: usize,
) -> Value {
    let mut value = playlist_vo(playlist);
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "coverId".to_string(),
            Value::String(cover.unwrap_or_default().to_string()),
        );
        map.insert("trackCount".to_string(), json!(track_count));
    }
    value
}

/// 在音乐库里定位歌单曲目。
fn find_entry<'a>(library: &'a Library, track: &Track) -> Option<&'a MusicIndexEntry> {
    if let Some(entry) = library.entries.iter().find(|entry| {
        library::track_guid(&entry.path) == track.id || entry.song_key == track.match_key()
    }) {
        return Some(entry);
    }
    // 官方服务同步过来的歌单保存的是远端 ID，标题/歌手可能有细微差异。
    // 标题唯一匹配时兜底，避免整张歌单因为 ID 对不上而显示为空。
    let title_key = crate::core::track::normalize_for_match(&track.title);
    let matches = library
        .entries
        .iter()
        .filter(|entry| crate::core::track::normalize_for_match(&entry.title) == title_key)
        .collect::<Vec<_>>();
    if matches.len() == 1 {
        return matches.first().copied();
    }
    let artist_key = crate::core::track::normalize_for_match(&track.artist);
    matches
        .into_iter()
        .find(|entry| crate::core::track::normalize_for_match(&entry.artist) == artist_key)
}

/// 歌单里已经下载到音乐库的曲目；同一首歌保留一个音质版本。
pub fn local_entries(library: &Library, playlist: &SavedPlaylist) -> Vec<MusicIndexEntry> {
    let mut entries: Vec<MusicIndexEntry> = playlist
        .tracks
        .iter()
        .filter_map(|track| find_entry(library, track).cloned())
        .filter(|entry| Path::new(&entry.path).is_file())
        .collect();
    let mut seen = HashSet::new();
    entries.retain(|entry| seen.insert(entry.song_key.clone()));
    entries
}

/// 手机端新建成、还没有歌曲的空本地歌单仍然保留；已有歌曲快照但一首都没
/// 下载时则不暴露，避免手机端出现“有数量、打开为空”的歌单。
pub fn allows_empty(playlist: &SavedPlaylist) -> bool {
    playlist.tracks.is_empty() && playlist.remote_id.starts_with("flux-")
}

/// 手机端歌单 VO；已有歌曲但没有任何已下载曲目时不暴露这个歌单。
pub fn local_vo(library: &Library, playlist: &SavedPlaylist) -> Option<Value> {
    let entries = local_entries(library, playlist);
    if entries.is_empty() && !allows_empty(playlist) {
        return None;
    }
    let cover = entries
        .first()
        .map(|first| library::track_guid(&first.path));
    Some(playlist_vo_with_cover(
        playlist,
        cover.as_deref(),
        entries.len(),
    ))
}

/// 创建一个空歌单。
pub async fn create(state: &AppState, name: &str) -> Result<SavedPlaylist> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request("歌单名称不能为空"));
    }
    let now = Local::now();
    let playlist = SavedPlaylist {
        id: Uuid::new_v4().to_string(),
        platform: MusicPlatform::Lx,
        remote_id: format!("flux-{}", Uuid::new_v4()),
        name: name.to_string(),
        cover_url: None,
        creator: String::new(),
        description: String::new(),
        track_count: 0,
        origin: PlaylistOrigin::Imported,
        account_id: String::new(),
        subscribed: false,
        tracks: Vec::new(),
        last_synced_at: None,
        created_at: now,
        updated_at: now,
    };
    let repo = PlaylistRepo::new(state.db.clone());
    repo.upsert(&playlist).await
}

/// 改名。
pub async fn rename(state: &AppState, guid: &str, name: &str) -> Result<SavedPlaylist> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request("歌单名称不能为空"));
    }
    let mut playlist = find(state, guid)
        .await?
        .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
    playlist.name = name.to_string();
    playlist.updated_at = Local::now();
    let repo = PlaylistRepo::new(state.db.clone());
    repo.upsert(&playlist).await
}

/// 删除歌单。
pub async fn delete(state: &AppState, guid: &str) -> Result<bool> {
    let repo = PlaylistRepo::new(state.db.clone());
    repo.delete(guid).await
}

/// 往歌单里加曲目。`tracks` 是 (GUID, 索引条目) 的组合。
pub async fn add_tracks(
    state: &AppState,
    guid: &str,
    tracks: &[(String, MusicIndexEntry)],
) -> Result<SavedPlaylist> {
    let mut playlist = find(state, guid)
        .await?
        .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
    for (guid, entry) in tracks {
        let track = Track::new(
            guid.clone(),
            MusicPlatform::Lx,
            entry.title.clone(),
            entry.artist.clone(),
        )
        .with_album(entry.album.clone())
        .with_duration(entry.duration_secs);
        if !playlist.tracks.iter().any(|item| item.id == track.id) {
            playlist.tracks.push(track);
        }
    }
    playlist.track_count = playlist.tracks.len() as u32;
    playlist.updated_at = Local::now();
    let repo = PlaylistRepo::new(state.db.clone());
    repo.upsert(&playlist).await
}

/// 从歌单里移除曲目。
pub async fn remove_tracks(
    state: &AppState,
    guid: &str,
    track_guids: &[String],
) -> Result<SavedPlaylist> {
    let mut playlist = find(state, guid)
        .await?
        .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
    playlist
        .tracks
        .retain(|track| !track_guids.iter().any(|value| value == &track.id));
    playlist.track_count = playlist.tracks.len() as u32;
    playlist.updated_at = Local::now();
    let repo = PlaylistRepo::new(state.db.clone());
    repo.upsert(&playlist).await
}

/// 清空歌单。
pub async fn purge_tracks(state: &AppState, guid: &str) -> Result<SavedPlaylist> {
    let mut playlist = find(state, guid)
        .await?
        .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
    playlist.tracks.clear();
    playlist.track_count = 0;
    playlist.updated_at = Local::now();
    let repo = PlaylistRepo::new(state.db.clone());
    repo.upsert(&playlist).await
}

/// 把歌单里的曲目映射成飞牛音乐的曲目 GUID。
pub fn playlist_track_guids(playlist: &SavedPlaylist) -> Vec<String> {
    playlist
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .collect()
}

/// 按索引条目反查曲目 GUID。
pub fn guid_for_entry(entry: &MusicIndexEntry) -> String {
    library::track_guid(&entry.path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Playlist, Quality};

    fn entry(song_key: &str, title: &str, artist: &str, path: &str) -> MusicIndexEntry {
        MusicIndexEntry::new(
            song_key,
            Quality::Lossless,
            "qq",
            "",
            title,
            artist,
            "专辑",
            path,
            10,
            "flac",
            200,
            "scan",
        )
    }

    fn track(title: &str, artist: &str) -> Track {
        Track::new(
            format!("remote-{title}"),
            MusicPlatform::QQMusic,
            title,
            artist,
        )
    }

    #[test]
    fn guid_for_entry_is_stable() {
        let entry = MusicIndexEntry::new(
            "key",
            crate::core::Quality::Lossless,
            "local",
            "",
            "晴天",
            "周杰伦",
            "叶惠美",
            "/music/晴天.flac",
            10,
            "flac",
            200,
            "scan",
        );
        assert_eq!(guid_for_entry(&entry), guid_for_entry(&entry));
        assert_eq!(guid_for_entry(&entry).len(), 32);
    }

    #[test]
    fn local_vo_only_counts_downloaded_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let qingtian = dir.path().join("晴天.flac");
        let qilixiang = dir.path().join("七里香.flac");
        std::fs::write(&qingtian, b"audio").unwrap();
        std::fs::write(&qilixiang, b"audio").unwrap();
        let library = Library {
            entries: vec![
                entry(
                    "jay-qingtian",
                    "晴天",
                    "周杰伦",
                    &qingtian.to_string_lossy(),
                ),
                entry(
                    "jay-qilixiang",
                    "七里香",
                    "周杰伦",
                    &qilixiang.to_string_lossy(),
                ),
            ],
        };
        let playlist = SavedPlaylist::from_detail(
            &Playlist::new("chart", MusicPlatform::QQMusic, "测试歌单").with_tracks(vec![
                track("晴天", "周杰伦"),
                track("七里香", "周杰伦"),
                track("还没下载", "周杰伦"),
            ]),
        );

        let entries = local_entries(&library, &playlist);
        assert_eq!(entries.len(), 2);

        let vo = local_vo(&library, &playlist).expect("有已下载曲目时应返回歌单");
        assert_eq!(vo.get("trackCount").and_then(Value::as_u64), Some(2));
        assert_eq!(
            vo.get("coverId").and_then(Value::as_str),
            Some(library::track_guid(&qingtian.to_string_lossy()).as_str())
        );
    }

    #[test]
    fn local_vo_hides_playlist_without_downloaded_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let qingtian = dir.path().join("晴天.flac");
        std::fs::write(&qingtian, b"audio").unwrap();
        let library = Library {
            entries: vec![entry(
                "jay-qingtian",
                "晴天",
                "周杰伦",
                &qingtian.to_string_lossy(),
            )],
        };
        let playlist = SavedPlaylist::from_detail(
            &Playlist::new("chart", MusicPlatform::QQMusic, "空歌单")
                .with_tracks(vec![track("还没下载", "周杰伦")]),
        );

        assert!(local_entries(&library, &playlist).is_empty());
        assert!(local_vo(&library, &playlist).is_none());
    }

    #[test]
    fn local_vo_keeps_new_empty_local_playlist() {
        let library = Library {
            entries: Vec::new(),
        };
        let playlist = SavedPlaylist::from_detail(&Playlist::new(
            "flux-new-playlist",
            MusicPlatform::Lx,
            "新建歌单",
        ));

        assert!(allows_empty(&playlist));
        let vo = local_vo(&library, &playlist).expect("手机端新建的空歌单应保留");
        assert_eq!(vo.get("trackCount").and_then(Value::as_u64), Some(0));
        assert_eq!(vo.get("coverId").and_then(Value::as_str), Some(""));
    }

    #[test]
    fn local_vo_ignores_stale_index_rows_without_files() {
        let library = Library {
            entries: vec![entry(
                "jay-qingtian",
                "晴天",
                "周杰伦",
                "/music/已删除/晴天.flac",
            )],
        };
        let playlist = SavedPlaylist::from_detail(
            &Playlist::new("chart", MusicPlatform::QQMusic, "已删除文件")
                .with_tracks(vec![track("晴天", "周杰伦")]),
        );

        assert!(local_entries(&library, &playlist).is_empty());
        assert!(local_vo(&library, &playlist).is_none());
    }
}
