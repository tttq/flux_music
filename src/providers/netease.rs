//! NetEase Cloud Music official web API provider.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{
    core::{
        AccountProfile, LyricInfo, MusicPlatform, Playlist, PlaylistSummary, Quality, StreamInfo,
        Track, VipLevel,
    },
    error::{AppError, Result},
    providers::http::{default_headers, truncate, with_cookie, Headers, HttpTransport},
};

pub const NETEASE_REFERER: &str = "https://music.163.com/";

#[derive(Clone)]
pub struct NeteaseProvider {
    transport: Arc<dyn HttpTransport>,
}

impl std::fmt::Debug for NeteaseProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeteaseProvider").finish()
    }
}

impl NeteaseProvider {
    pub fn new(transport: Arc<dyn HttpTransport>) -> Self {
        Self { transport }
    }

    fn headers(&self, cookie: Option<&str>) -> Headers {
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), NETEASE_REFERER.to_string()));
        headers.push(("Origin".to_string(), "https://music.163.com".to_string()));
        with_cookie(&mut headers, cookie);
        headers
    }

    fn quality_level(quality: Quality) -> &'static str {
        match quality {
            Quality::Standard => "standard",
            Quality::High => "exhigh",
            Quality::Lossless => "lossless",
            Quality::HiRes => "hires",
        }
    }

    fn quality_br(quality: Quality) -> u64 {
        match quality {
            Quality::Standard => 128_000,
            Quality::High => 320_000,
            Quality::Lossless => 999_000,
            Quality::HiRes => 1_900_000,
        }
    }

    fn map_track(item: &Value) -> Option<Track> {
        let id = item.get("id").and_then(|value| {
            value
                .as_i64()
                .map(|number| number.to_string())
                .or_else(|| value.as_str().map(ToString::to_string))
        })?;
        let title = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未知歌曲")
            .to_string();
        let artist = item
            .get("artists")
            .and_then(Value::as_array)
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(|artist| artist.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .filter(|names| !names.is_empty())
            .or_else(|| {
                item.get("ar").and_then(Value::as_array).map(|artists| {
                    artists
                        .iter()
                        .filter_map(|artist| artist.get("name").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
            })
            .unwrap_or_else(|| "未知艺术家".to_string());
        let album_value = item.get("album").or_else(|| item.get("al"));
        let album = album_value
            .and_then(|album| album.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("未知专辑")
            .to_string();
        let album_id = album_value
            .and_then(|album| album.get("id"))
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            });
        let cover_url = album_value
            .and_then(|album| album.get("picUrl"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let duration = item
            .get("duration")
            .or_else(|| item.get("dt"))
            .and_then(Value::as_u64)
            .map(|millis| (millis / 1000) as u32)
            .unwrap_or(0);
        let track_no = item
            .get("no")
            .and_then(Value::as_u64)
            .map(|no| no as u32)
            .unwrap_or(1);

        let mut track = Track::new(id, MusicPlatform::Netease, title, artist);
        track.album = album;
        track.album_id = album_id;
        track.cover_url = cover_url;
        track.duration_secs = duration;
        track.track_no = track_no;
        track.qualities = Quality::all().to_vec();
        track.vip = item
            .get("privilege")
            .and_then(|privilege| privilege.get("fee"))
            .and_then(Value::as_i64)
            .map(|fee| fee != 0)
            .unwrap_or(false);
        track.raw = Some(item.clone());
        Some(track)
    }

    fn map_playlist_summary(item: &Value) -> Option<PlaylistSummary> {
        let id = item.get("id").and_then(|value| {
            value
                .as_i64()
                .map(|number| number.to_string())
                .or_else(|| value.as_str().map(ToString::to_string))
        })?;
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未命名歌单")
            .to_string();
        let mut summary = PlaylistSummary::new(id, MusicPlatform::Netease, name);
        summary.cover_url = item
            .get("coverImgUrl")
            .or_else(|| item.get("picUrl"))
            .and_then(Value::as_str)
            .map(|url| url.replacen("http://", "https://", 1));
        summary.creator = item
            .get("creator")
            .and_then(|creator| creator.get("nickname"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        summary.description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        summary.track_count = item
            .get("trackCount")
            .or_else(|| item.get("track_count"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        summary.subscribed = item
            .get("subscribed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Some(summary)
    }

    fn map_profile(value: &Value) -> Result<AccountProfile> {
        let profile = value.get("profile").filter(|item| !item.is_null());
        let account = value.get("account").filter(|item| !item.is_null());
        if profile.is_none() && account.is_none() {
            return Err(AppError::provider("网易云 Cookie 已失效，请重新登录"));
        }
        let null = Value::Null;
        let profile = profile.unwrap_or(&null);
        let account = account.unwrap_or(&null);
        let nickname = profile
            .get("nickname")
            .or_else(|| account.get("userName"))
            .and_then(Value::as_str)
            .unwrap_or("网易云账号")
            .to_string();
        let user_id = profile
            .get("userId")
            .or_else(|| account.get("id"))
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            });
        let vip_type = profile
            .get("vipType")
            .or_else(|| account.get("vipType"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let (vip_level, vip_label) = match vip_type {
            0 => (VipLevel::None, None),
            value if value >= 12 => (VipLevel::Svip, Some("黑胶SVIP".to_string())),
            _ => (VipLevel::Vip, Some("黑胶VIP".to_string())),
        };
        let mut result = AccountProfile::new(MusicPlatform::Netease, nickname);
        result.avatar_url = profile
            .get("avatarUrl")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        result.vip_level = vip_level;
        result.vip_label = vip_label;
        result.user_id = user_id;
        Ok(result)
    }

    fn map_playlist(value: &Value) -> Result<Playlist> {
        let playlist = value.get("playlist").unwrap_or(value);
        let id = playlist
            .get("id")
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            })
            .ok_or_else(|| AppError::provider("歌单响应缺少 id"))?;
        let name = playlist
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未命名歌单")
            .to_string();
        let cover_url = playlist
            .get("coverImgUrl")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let creator = playlist
            .get("creator")
            .and_then(|creator| creator.get("nickname"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let description = playlist
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tracks = playlist
            .get("tracks")
            .and_then(Value::as_array)
            .map(|tracks| {
                tracks
                    .iter()
                    .filter_map(Self::map_track)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let mut result = Playlist::new(id, MusicPlatform::Netease, name).with_tracks(tracks);
        result.cover_url = cover_url;
        result.creator = creator;
        result.description = description;
        Ok(result)
    }
}

#[async_trait]
impl crate::providers::MusicProvider for NeteaseProvider {
    fn name(&self) -> &str {
        "网易云音乐（官方）"
    }

    fn platform(&self) -> MusicPlatform {
        MusicPlatform::Netease
    }

    async fn search(
        &self,
        keyword: &str,
        page: u32,
        limit: u32,
        cookie: Option<&str>,
    ) -> Result<Vec<Track>> {
        let encoded = crate::providers::encode_query(keyword);
        let limit = limit.clamp(1, 100);
        let offset = page.saturating_sub(1) * limit;
        let url = format!(
            "https://music.163.com/api/search/get?s={encoded}&type=1&limit={limit}&offset={offset}"
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        if let Some(code) = value.get("code").and_then(Value::as_i64) {
            if code != 200 {
                return Err(AppError::provider(format!(
                    "网易云搜索失败，code={code}：{}",
                    truncate(&value.to_string(), 150)
                )));
            }
        }
        let tracks = value
            .get("result")
            .and_then(|result| result.get("songs"))
            .and_then(Value::as_array)
            .map(|songs| songs.iter().filter_map(Self::map_track).collect())
            .unwrap_or_default();
        Ok(tracks)
    }

    async fn search_playlists(
        &self,
        keyword: &str,
        page: u32,
        limit: u32,
        cookie: Option<&str>,
    ) -> Result<Vec<PlaylistSummary>> {
        let encoded = crate::providers::encode_query(keyword);
        let limit = limit.clamp(1, 100);
        let offset = page.saturating_sub(1) * limit;
        // type=1000 is NetEase's public playlist search directory. It works
        // anonymously and returns the same summary fields as account lists.
        let url = format!(
            "https://music.163.com/api/search/get?s={encoded}&type=1000&limit={limit}&offset={offset}"
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        if let Some(code) = value.get("code").and_then(Value::as_i64) {
            if code != 200 {
                return Err(AppError::provider(format!(
                    "网易云歌单搜索失败，code={code}：{}",
                    truncate(&value.to_string(), 150)
                )));
            }
        }
        Ok(value
            .get("result")
            .and_then(|result| result.get("playlists"))
            .and_then(Value::as_array)
            .map(|playlists| {
                playlists
                    .iter()
                    .filter_map(Self::map_playlist_summary)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn get_music_url(
        &self,
        track: &Track,
        quality: Quality,
        _cookie: Option<&str>,
    ) -> Result<StreamInfo> {
        let url = "https://music.163.com/api/song/enhance/player/url";
        let form = vec![
            ("ids".to_string(), format!("[{}]", track.id)),
            ("br".to_string(), Self::quality_br(quality).to_string()),
            (
                "level".to_string(),
                Self::quality_level(quality).to_string(),
            ),
        ];
        let value = self
            .transport
            .post_form_json(url, &form, &self.headers(None))
            .await?;
        let item = value
            .get("data")
            .and_then(Value::as_array)
            .and_then(|data| data.first())
            .ok_or_else(|| AppError::provider("网易云未返回播放数据"))?;
        let play_url = item
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                AppError::provider(format!(
                    "《{}》无法获取播放地址（可能需要 VIP 或已下架）",
                    track.title
                ))
            })?;
        let mut stream = StreamInfo::new(play_url.to_string(), quality, "netease");
        if let Some(kind) = item.get("type").and_then(Value::as_str) {
            stream = stream.with_ext(kind);
        }
        if let Some(size) = item.get("size").and_then(Value::as_u64) {
            stream = stream.with_size(size);
        }
        if let Some(bitrate) = item.get("br").and_then(Value::as_u64) {
            stream.bitrate_kbps = Some((bitrate / 1000) as u32);
        }
        Ok(stream)
    }

    async fn get_lyric(&self, track: &Track, _cookie: Option<&str>) -> Result<LyricInfo> {
        let url = format!(
            "https://music.163.com/api/song/lyric?id={}&lv=1&tv=1&kv=0",
            crate::providers::encode_query(&track.id)
        );
        let value = self.transport.get_json(&url, &self.headers(None)).await?;
        Ok(LyricInfo {
            text: value
                .get("lrc")
                .and_then(|lrc| lrc.get("lyric"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            translated: value
                .get("tlyric")
                .and_then(|lrc| lrc.get("lyric"))
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(ToString::to_string),
        })
    }

    async fn get_pic(&self, track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
        if let Some(cover) = &track.cover_url {
            return Ok(Some(cover.clone()));
        }
        let url = format!(
            "https://music.163.com/api/song/detail?ids=[{}]",
            crate::providers::encode_query(&track.id)
        );
        let value = self.transport.get_json(&url, &self.headers(None)).await?;
        Ok(value
            .get("songs")
            .and_then(Value::as_array)
            .and_then(|songs| songs.first())
            .and_then(|song| song.get("al"))
            .and_then(|album| album.get("picUrl"))
            .and_then(Value::as_str)
            .map(ToString::to_string))
    }

    async fn playlist_detail(&self, id: &str, cookie: Option<&str>) -> Result<Playlist> {
        let url = format!(
            "https://music.163.com/api/v6/playlist/detail?id={}",
            crate::providers::encode_query(id)
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        Self::map_playlist(&value)
    }

    async fn account_profile(&self, cookie: Option<&str>) -> Result<AccountProfile> {
        let cookie = cookie
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| AppError::bad_request("读取网易云会员信息需要登录 Cookie"))?;
        let value = self
            .transport
            .get_json(
                "https://music.163.com/api/nuser/account/get",
                &self.headers(Some(cookie)),
            )
            .await?;
        Self::map_profile(&value)
    }

    async fn account_playlists(&self, cookie: Option<&str>) -> Result<Vec<PlaylistSummary>> {
        let cookie = cookie
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| AppError::bad_request("读取网易云歌单需要登录 Cookie"))?;
        let profile = self.account_profile(Some(cookie)).await?;
        let uid = profile
            .user_id
            .ok_or_else(|| AppError::provider("网易云账号资料缺少用户 ID"))?;
        let url = format!(
            "https://music.163.com/api/user/playlist?uid={}&limit=1000&offset=0",
            crate::providers::encode_query(&uid)
        );
        let value = self
            .transport
            .get_json(&url, &self.headers(Some(cookie)))
            .await?;
        if let Some(code) = value.get("code").and_then(Value::as_i64) {
            if code != 200 {
                return Err(AppError::provider(format!(
                    "网易云歌单读取失败，code={code}：{}",
                    truncate(&value.to_string(), 150)
                )));
            }
        }
        let lists = value
            .get("playlist")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Self::map_playlist_summary)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(lists)
    }

    async fn tracks_by_ids(&self, ids: &[String], cookie: Option<&str>) -> Result<Vec<Track>> {
        let ids = ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let joined = ids
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(",");
        let url = format!(
            "https://music.163.com/api/song/detail?ids=[{}]",
            crate::providers::encode_query(&joined)
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        let tracks = value
            .get("songs")
            .and_then(Value::as_array)
            .map(|songs| songs.iter().filter_map(Self::map_track).collect())
            .unwrap_or_default();
        Ok(tracks)
    }

    async fn daily_recommend(&self, cookie: Option<&str>) -> Result<Vec<Track>> {
        let value = self
            .transport
            .get_json(
                "https://music.163.com/api/v3/discovery/recommend/songs?limit=100",
                &self.headers(cookie),
            )
            .await?;
        let songs = value
            .get("data")
            .and_then(|data| data.get("dailySongs"))
            .and_then(Value::as_array)
            .or_else(|| value.get("recommend").and_then(Value::as_array))
            .ok_or_else(|| AppError::provider("网易云每日推荐需要登录 Cookie"))?;
        Ok(songs.iter().filter_map(Self::map_track).collect())
    }
}

/// Builds the JSON body used by tests and debugging tools.
pub fn sample_song() -> Value {
    json!({
        "id": 186016,
        "name": "晴天",
        "artists": [{"name": "周杰伦"}],
        "album": {"id": 18905, "name": "叶惠美", "picUrl": "https://p1.music.126.net/cover.jpg"},
        "duration": 269000,
        "no": 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{http::HttpTransport, MusicProvider};
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Mock {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl HttpTransport for Mock {
        async fn get_json(&self, url: &str, _headers: &Headers) -> Result<Value> {
            let calls = self.calls.lock().unwrap();
            for (needle, value) in calls.iter() {
                if url.contains(needle) {
                    return Ok(value.clone());
                }
            }
            Err(AppError::provider(format!("unexpected url: {url}")))
        }

        async fn post_form_json(
            &self,
            url: &str,
            _form: &[(String, String)],
            _headers: &Headers,
        ) -> Result<Value> {
            let calls = self.calls.lock().unwrap();
            for (needle, value) in calls.iter() {
                if url.contains(needle) {
                    return Ok(value.clone());
                }
            }
            Err(AppError::provider(format!("unexpected url: {url}")))
        }

        async fn post_json(&self, _url: &str, _body: &Value, _headers: &Headers) -> Result<Value> {
            Err(AppError::provider("not used"))
        }

        async fn get_bytes(&self, _url: &str, _headers: &Headers) -> Result<Vec<u8>> {
            Err(AppError::provider("not used"))
        }
    }

    fn provider(responses: Vec<(&str, Value)>) -> (NeteaseProvider, Arc<Mock>) {
        let mock = Arc::new(Mock {
            calls: Mutex::new(
                responses
                    .into_iter()
                    .map(|(needle, value)| (needle.to_string(), value))
                    .collect(),
            ),
        });
        (NeteaseProvider::new(mock.clone()), mock)
    }

    #[tokio::test]
    async fn parses_search_results() {
        let (provider, _) = provider(vec![(
            "/api/search/get",
            json!({"code": 200, "result": {"songs": [sample_song()]}}),
        )]);
        let tracks = provider.search("晴天", 1, 10, None).await.unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "186016");
        assert_eq!(tracks[0].artist, "周杰伦");
        assert_eq!(tracks[0].duration_secs, 269);
        assert_eq!(tracks[0].platform, MusicPlatform::Netease);
    }

    #[tokio::test]
    async fn parses_playlist_search_results() {
        let (provider, _) = provider(vec![(
            "/api/search/get",
            json!({
                "code": 200,
                "result": {
                    "playlists": [{
                        "id": 6792103822u64,
                        "name": "周杰伦-Jay 『网易云精选』",
                        "coverImgUrl": "http://p1.music.126.net/a.jpg",
                        "creator": {"nickname": "Buradarrr"},
                        "trackCount": 144,
                        "description": "精选"
                    }]
                }
            }),
        )]);
        let playlists = provider
            .search_playlists("周杰伦", 1, 10, None)
            .await
            .unwrap();
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].id, "6792103822");
        assert_eq!(playlists[0].name, "周杰伦-Jay 『网易云精选』");
        assert_eq!(playlists[0].creator, "Buradarrr");
        assert_eq!(playlists[0].track_count, 144);
        assert!(playlists[0]
            .cover_url
            .as_deref()
            .unwrap()
            .starts_with("https://"));
    }

    #[tokio::test]
    async fn parses_playlist() {
        let (provider, _) = provider(vec![(
            "/api/v6/playlist/detail",
            json!({
                "playlist": {
                    "id": 42,
                    "name": "测试歌单",
                    "coverImgUrl": "https://x/c.jpg",
                    "creator": {"nickname": "小明"},
                    "description": "描述",
                    "tracks": [sample_song()]
                }
            }),
        )]);
        let playlist = provider.playlist_detail("42", None).await.unwrap();
        assert_eq!(playlist.name, "测试歌单");
        assert_eq!(playlist.track_count, 1);
        assert_eq!(playlist.creator, "小明");
    }

    #[tokio::test]
    async fn parses_stream_and_lyric() {
        let (provider, _) = provider(vec![
            (
                "/api/song/enhance/player/url",
                json!({"data": [{"url": "https://m/a.flac", "type": "flac", "size": 999, "br": 999000}]}),
            ),
            (
                "/api/song/lyric",
                json!({"lrc": {"lyric": "[00:00]hi"}, "tlyric": {"lyric": "[00:00]你好"}}),
            ),
        ]);
        let track = Track::new("186016", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = provider
            .get_music_url(&track, Quality::Lossless, None)
            .await
            .unwrap();
        assert_eq!(stream.ext, "flac");
        assert_eq!(stream.bitrate_kbps, Some(999));
        let lyric = provider.get_lyric(&track, None).await.unwrap();
        assert_eq!(lyric.text, "[00:00]hi");
        assert_eq!(lyric.translated.as_deref(), Some("[00:00]你好"));
    }

    #[tokio::test]
    async fn missing_url_is_reported() {
        let (provider, _) = provider(vec![(
            "/api/song/enhance/player/url",
            json!({"data": [{"url": null}]}),
        )]);
        let track = Track::new("1", MusicPlatform::Netease, "x", "y");
        let error = provider
            .get_music_url(&track, Quality::High, None)
            .await
            .unwrap_err();
        assert!(error.user_message().contains("VIP"));
    }

    #[tokio::test]
    async fn reads_account_profile_and_membership() {
        let (provider, _) = provider(vec![(
            "/api/nuser/account/get",
            json!({
                "profile": {
                    "userId": 123456,
                    "nickname": "黑胶用户",
                    "avatarUrl": "https://x/avatar.jpg",
                    "vipType": 12
                },
                "account": {"id": 123456, "vipType": 12}
            }),
        )]);
        let profile = provider.account_profile(Some("MUSIC_U=abc")).await.unwrap();
        assert_eq!(profile.nickname, "黑胶用户");
        assert_eq!(profile.user_id.as_deref(), Some("123456"));
        assert_eq!(profile.vip_level, VipLevel::Svip);
        assert_eq!(profile.vip_label.as_deref(), Some("黑胶SVIP"));
    }

    #[tokio::test]
    async fn reads_created_and_collected_account_playlists() {
        let (provider, _) = provider(vec![
            (
                "/api/nuser/account/get",
                json!({"profile": {"userId": 7, "nickname": "我", "vipType": 11}}),
            ),
            (
                "/api/user/playlist",
                json!({
                    "code": 200,
                    "playlist": [
                        {"id": 1, "name": "我喜欢的音乐", "trackCount": 20, "subscribed": false},
                        {"id": 2, "name": "收藏的歌单", "coverImgUrl": "https://x/c.jpg", "creator": {"nickname": "别人"}, "trackCount": 9, "subscribed": true}
                    ]
                }),
            ),
        ]);
        let lists = provider
            .account_playlists(Some("MUSIC_U=abc"))
            .await
            .unwrap();
        assert_eq!(lists.len(), 2);
        assert!(!lists[0].subscribed);
        assert!(lists[1].subscribed);
        assert_eq!(lists[1].creator, "别人");
    }

    #[tokio::test]
    async fn loads_tracks_by_ids() {
        let (provider, _) = provider(vec![(
            "/api/song/detail",
            json!({"songs": [sample_song()]}),
        )]);
        let tracks = provider
            .tracks_by_ids(&["186016".to_string(), "186016".to_string()], None)
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "晴天");
    }
}
