//! 歌单视图：把 Flux Music 的本地歌单映射成飞牛音乐的歌单结构。
//!
//! 飞牛音乐的歌单由 GUID 标识，歌曲用曲目 GUID 关联。Flux Music 的本地歌单
//! 用自己的 `id` 标识，这里直接复用同一个 id 作为 GUID，两边一一对应。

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

use super::library::track_guid;

/// 列出全部本地歌单。
pub async fn list_local(state: &AppState) -> Result<Vec<SavedPlaylist>> {
    let repo = PlaylistRepo::new(state.db.clone());
    repo.list(PlaylistOrigin::Imported, None, 500).await
}

/// 按 GUID 查找歌单。
pub async fn find(state: &AppState, guid: &str) -> Result<Option<SavedPlaylist>> {
    let repo = PlaylistRepo::new(state.db.clone());
    repo.get(guid).await
}

/// 歌单 VO。
pub fn playlist_vo(playlist: &SavedPlaylist) -> Value {
    json!({
        "guid": playlist.id,
        "name": playlist.name,
        "coverId": Value::Null,
        "createdAt": epoch_millis(&playlist.created_at.to_rfc3339()),
        "updatedAt": epoch_millis(&playlist.updated_at.to_rfc3339()),
        "trackCount": playlist.tracks.len(),
    })
}

/// 带曲目数的歌单 VO。
pub fn playlist_vo_with_count(playlist: &SavedPlaylist) -> Value {
    let mut value = playlist_vo(playlist);
    if let Some(map) = value.as_object_mut() {
        map.insert("trackCount".to_string(), json!(playlist.tracks.len()));
    }
    value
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
    track_guid(&entry.path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
