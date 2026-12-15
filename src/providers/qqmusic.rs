//! QQ Music official web API provider.

use std::sync::Arc;

use async_trait::async_trait;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::{
    core::{
        AccountProfile, ChartMeta, LyricInfo, MusicPlatform, Playlist, PlaylistSummary, Quality,
        StreamInfo, Track, VipLevel,
    },
    error::{AppError, Result},
    providers::http::{default_headers, truncate, with_cookie, Headers, HttpTransport},
};

static ENTITY: Lazy<Regex> = Lazy::new(|| Regex::new(r"&#(x?[0-9a-fA-F]+);").unwrap());

#[derive(Clone)]
pub struct QqMusicProvider {
    transport: Arc<dyn HttpTransport>,
}

impl std::fmt::Debug for QqMusicProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QqMusicProvider").finish()
    }
}

impl QqMusicProvider {
    pub fn new(transport: Arc<dyn HttpTransport>) -> Self {
        Self { transport }
    }

    fn headers(&self, cookie: Option<&str>) -> Headers {
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), "https://y.qq.com/".to_string()));
        headers.push(("Origin".to_string(), "https://y.qq.com".to_string()));
        with_cookie(&mut headers, cookie);
        headers
    }

    fn filename(mid: &str, quality: Quality) -> String {
        match quality {
            Quality::Standard => format!("M500{mid}.mp3"),
            Quality::High => format!("M800{mid}.mp3"),
            Quality::Lossless | Quality::HiRes => format!("F000{mid}.flac"),
        }
    }

    fn map_track(item: &Value) -> Option<Track> {
        let item = item.get("data").unwrap_or(item);
        let id = item
            .get("songmid")
            .or_else(|| item.get("mid"))
            .or_else(|| item.get("songId"))
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToString::to_string)
                    .or_else(|| value.as_i64().map(|number| number.to_string()))
            })?;
        let title = item
            .get("songname")
            .or_else(|| item.get("name"))
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("未知歌曲")
            .to_string();
        let artist = item
            .get("singer")
            .and_then(Value::as_array)
            .map(|singers| {
                singers
                    .iter()
                    .filter_map(|singer| singer.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .filter(|names| !names.is_empty())
            .unwrap_or_else(|| "未知艺术家".to_string());
        let album_value = item.get("album");
        let album = item
            .get("albumname")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| {
                album_value
                    .and_then(|album| album.get("name"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "未知专辑".to_string());
        let album_mid = item
            .get("albummid")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| {
                album_value
                    .and_then(|album| album.get("mid"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        let cover_url = album_mid
            .as_ref()
            .map(|mid| format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{mid}.jpg"));
        let duration = item
            .get("interval")
            .and_then(Value::as_u64)
            .map(|seconds| seconds as u32)
            .unwrap_or(0);

        let mut track = Track::new(id, MusicPlatform::QQMusic, title, artist);
        track.album = album;
        track.album_id = album_mid;
        track.cover_url = cover_url;
        track.duration_secs = duration;
        track.qualities = vec![Quality::Standard, Quality::High, Quality::Lossless];
        track.raw = Some(item.clone());
        Some(track)
    }

    fn uin(cookie: Option<&str>) -> Option<String> {
        let cookie = cookie?;
        for part in cookie.split(';') {
            let mut pieces = part.trim().splitn(2, '=');
            let key = pieces.next()?.trim();
            let value = pieces.next()?.trim();
            if !["uin", "p_uin", "qqmusic_uin", "wxuin"].contains(&key) || value.is_empty() {
                continue;
            }
            if value.chars().all(|ch| ch.is_ascii_digit()) {
                return Some(value.to_string());
            }
            if let Some(rest) = value.strip_prefix('o') {
                if rest.chars().all(|ch| ch.is_ascii_digit()) {
                    return Some(rest.to_string());
                }
            }
        }
        None
    }

    fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
        for key in keys {
            if let Some(field) = value.get(*key) {
                if let Some(flag) = field.as_bool() {
                    return Some(flag);
                }
                if let Some(number) = field.as_i64() {
                    return Some(number != 0);
                }
                if let Some(text) = field.as_str() {
                    return Some(matches!(
                        text.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "vip" | "svip"
                    ));
                }
            }
        }
        None
    }

    fn vip_state(value: &Value) -> (VipLevel, Option<String>) {
        let mut vip = false;
        let mut svip = false;
        for container in [
            value,
            value.get("vipInfo").unwrap_or(&Value::Null),
            value.get("vip_info").unwrap_or(&Value::Null),
            value.get("vipinfo").unwrap_or(&Value::Null),
            value.get("userVipInfo").unwrap_or(&Value::Null),
        ] {
            if container.is_null() {
                continue;
            }
            svip |= Self::bool_field(
                container,
                &["isSvip", "is_svip", "superVip", "super_vip", "svip"],
            )
            .unwrap_or(false);
            vip |= Self::bool_field(
                container,
                &["isVip", "is_vip", "vipFlag", "vip_flag", "vip"],
            )
            .unwrap_or(false);
            let level = container
                .get("vipType")
                .or_else(|| container.get("vip_type"))
                .or_else(|| container.get("vipLevel"))
                .or_else(|| container.get("vip_level"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if level >= 2 {
                svip = true;
            } else if level > 0 {
                vip = true;
            }
        }
        if svip {
            (VipLevel::Svip, Some("绿钻SVIP".to_string()))
        } else if vip {
            (VipLevel::Vip, Some("绿钻VIP".to_string()))
        } else {
            (VipLevel::None, None)
        }
    }

    fn map_profile(value: &Value, fallback_nickname: &str, uin: Option<&str>) -> AccountProfile {
        let data = value
            .get("req")
            .and_then(|req| req.get("data"))
            .or_else(|| value.get("data"))
            .unwrap_or(value);
        let nickname = data
            .get("nick")
            .or_else(|| data.get("nickname"))
            .or_else(|| data.get("name"))
            .or_else(|| data.get("hostname"))
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(fallback_nickname)
            .to_string();
        let mut profile = AccountProfile::new(MusicPlatform::QQMusic, nickname);
        profile.avatar_url = data
            .get("headPic")
            .or_else(|| data.get("headpic"))
            .or_else(|| data.get("avatarUrl"))
            .or_else(|| data.get("avatar"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let (vip_level, vip_label) = Self::vip_state(data);
        profile.vip_level = vip_level;
        profile.vip_label = vip_label;
        profile.user_id = uin.map(ToString::to_string);
        profile
    }

    fn map_summary(item: &Value, subscribed: bool) -> Option<PlaylistSummary> {
        let id = item
            .get("tid")
            .or_else(|| item.get("dissid"))
            .or_else(|| item.get("disstid"))
            .or_else(|| item.get("dirid"))
            .or_else(|| item.get("id"))
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            })?;
        if id == "0" {
            return None;
        }
        let name = item
            .get("diss_name")
            .or_else(|| item.get("dissname"))
            .or_else(|| item.get("title"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())?
            .to_string();
        let mut summary = PlaylistSummary::new(id, MusicPlatform::QQMusic, name);
        summary.cover_url = item
            .get("diss_cover")
            .or_else(|| item.get("logo"))
            .or_else(|| item.get("cover"))
            .or_else(|| item.get("imgurl"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        summary.creator = item
            .get("creator")
            .and_then(|creator| creator.get("name").or_else(|| creator.get("nick")))
            .and_then(Value::as_str)
            .or_else(|| item.get("nickname").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        summary.description = item
            .get("desc")
            .or_else(|| item.get("introduction"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        summary.track_count = item
            .get("song_cnt")
            .or_else(|| item.get("song_count"))
            .or_else(|| item.get("songnum"))
            .or_else(|| item.get("track_count"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        summary.subscribed = subscribed;
        Some(summary)
    }

    /// QQ Music top lists use the `musicToplist` JSON API. Their top IDs
    /// (26 hot, 27 new, 62 rising, 4 popularity, ...) are not ordinary
    /// playlist IDs.
    ///
    /// The legacy `fcg_v8_toplist_cp` endpoint silently caps at 50 songs even
    /// when `song_num=100` is requested, so 热歌榜 (300 songs) was only ever
    /// half-downloaded. The new endpoint reports `totalNum` and pages properly.
    async fn chart_detail(&self, id: &str, cookie: Option<&str>) -> Result<Playlist> {
        let headers = self.headers(cookie);
        let mut tracks: Vec<Track> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut title = String::new();
        let mut period = String::new();
        let mut update_time = String::new();
        let mut tips = String::new();
        let mut cover: Option<String> = None;
        let mut total = 0u32;
        let mut offset = 0u32;
        for _ in 0..20 {
            let body = json!({
                "comm": {"ct": 24, "cv": 0},
                "detail": {
                    "module": "musicToplist.ToplistInfoServer",
                    "method": "GetDetail",
                    "param": {
                        "topId": id.parse::<u32>().unwrap_or(0),
                        "offset": offset,
                        "num": 100,
                        "period": ""
                    }
                }
            });
            let value = self
                .transport
                .post_json("https://u.y.qq.com/cgi-bin/musicu.fcg", &body, &headers)
                .await?;
            let data = value
                .get("detail")
                .and_then(|item| item.get("data"))
                .and_then(|item| item.get("data"))
                .ok_or_else(|| {
                    AppError::provider(format!(
                        "QQ 音乐排行榜未返回数据：{}",
                        truncate(&value.to_string(), 150)
                    ))
                })?;
            if title.is_empty() {
                title = data
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                period = data
                    .get("period")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                update_time = data
                    .get("updateTime")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                tips = data
                    .get("updateTips")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                cover = data
                    .get("headPicUrl")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                total = data.get("totalNum").and_then(Value::as_u64).unwrap_or(0) as u32;
            }
            let songs = data
                .get("song")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if songs.is_empty() {
                break;
            }
            let infos = value
                .get("detail")
                .and_then(|item| item.get("data"))
                .and_then(|item| item.get("songInfoList"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let page_len = songs.len() as u32;
            for (index, song) in songs.iter().enumerate() {
                let track = infos
                    .get(index)
                    .and_then(Self::map_track)
                    .or_else(|| Self::map_toplist_song(song));
                let Some(mut track) = track else {
                    continue;
                };
                if !seen.insert(track.id.clone()) {
                    continue;
                }
                track.track_no = song
                    .get("rank")
                    .and_then(Value::as_u64)
                    .map(|rank| rank as u32)
                    .unwrap_or(tracks.len() as u32 + 1);
                tracks.push(track);
            }
            offset += page_len;
            if total > 0 && tracks.len() as u32 >= total {
                break;
            }
            if page_len < 100 {
                break;
            }
        }
        if tracks.is_empty() {
            return Err(AppError::provider("QQ 音乐排行榜为空"));
        }
        let title = if title.trim().is_empty() {
            "排行榜".to_string()
        } else {
            title
        };
        let mut description = String::from("QQ 音乐官方榜单 · 无需登录 · ");
        if !period.is_empty() {
            description.push_str(&format!("{period} 期 · "));
        }
        if !update_time.is_empty() {
            description.push_str(&format!("{update_time} 更新 · "));
        }
        if !tips.is_empty() {
            description.push_str(&format!("{tips} · "));
        }
        description.push_str(&format!("共 {} 首", tracks.len()));
        let playlist = Playlist {
            id: id.to_string(),
            platform: MusicPlatform::QQMusic,
            name: format!("QQ 音乐{title}"),
            cover_url: cover.or_else(|| tracks.first().and_then(|track| track.cover_url.clone())),
            creator: "QQ 音乐".to_string(),
            description,
            track_count: tracks.len() as u32,
            tracks,
        };
        Ok(playlist)
    }

    /// Minimal track built from the ranked `song` array when `songInfoList`
    /// is missing (it is omitted on some pages).
    fn map_toplist_song(item: &Value) -> Option<Track> {
        let id = item
            .get("songId")
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            })
            .filter(|value| !value.is_empty())?;
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("未知歌曲")
            .to_string();
        let artist = item
            .get("singerName")
            .and_then(Value::as_str)
            .unwrap_or("未知艺术家")
            .to_string();
        let mut track = Track::new(id, MusicPlatform::QQMusic, title, artist);
        track.cover_url = item
            .get("cover")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        track.qualities = vec![Quality::Standard, Quality::High, Quality::Lossless];
        Some(track)
    }

    async fn fetch_chart_catalog(&self, cookie: Option<&str>) -> Result<Vec<ChartMeta>> {
        let body = json!({
            "comm": {"ct": 24, "cv": 0},
            "topList": {
                "module": "musicToplist.ToplistInfoServer",
                "method": "GetAll",
                "param": {}
            }
        });
        let value = self
            .transport
            .post_json(
                "https://u.y.qq.com/cgi-bin/musicu.fcg",
                &body,
                &self.headers(cookie),
            )
            .await?;
        Ok(parse_chart_catalog(&value))
    }

    fn map_playlist(value: &Value) -> Result<Playlist> {
        let cdlist = value
            .get("cdlist")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .ok_or_else(|| AppError::provider("QQ 音乐歌单响应为空"))?;
        let id = cdlist
            .get("disstid")
            .and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            })
            .unwrap_or_default();
        let name = cdlist
            .get("dissname")
            .and_then(Value::as_str)
            .unwrap_or("未命名歌单")
            .to_string();
        let cover_url = cdlist
            .get("logo")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let creator = cdlist
            .get("nickname")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let description = cdlist
            .get("desc")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tracks = cdlist
            .get("songlist")
            .and_then(Value::as_array)
            .map(|songs| songs.iter().filter_map(Self::map_track).collect::<Vec<_>>())
            .unwrap_or_default();

        let mut playlist = Playlist::new(id, MusicPlatform::QQMusic, name).with_tracks(tracks);
        playlist.cover_url = cover_url;
        playlist.creator = creator;
        playlist.description = description;
        Ok(playlist)
    }
}

pub fn decode_entities(text: &str) -> String {
    let mut result = text
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    result = ENTITY
        .replace_all(&result, |caps: &regex::Captures| {
            let raw = &caps[1];
            let code = if let Some(hex) = raw.strip_prefix('x').or_else(|| raw.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                raw.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .unwrap_or_default()
        })
        .to_string();
    result
}

#[async_trait]
impl crate::providers::MusicProvider for QqMusicProvider {
    fn name(&self) -> &str {
        "QQ 音乐（官方）"
    }

    fn platform(&self) -> MusicPlatform {
        MusicPlatform::QQMusic
    }

    async fn chart_catalog(&self, cookie: Option<&str>) -> Result<Vec<ChartMeta>> {
        self.fetch_chart_catalog(cookie).await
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
        let url = format!(
            "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={encoded}&p={}&n={limit}&format=json&cr=1&new_json=1",
            page.max(1)
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        if let Some(code) = value.get("code").and_then(Value::as_i64) {
            if code != 0 {
                return Err(AppError::provider(format!(
                    "QQ 音乐搜索失败，code={code}：{}",
                    truncate(&value.to_string(), 150)
                )));
            }
        }
        let tracks = value
            .get("data")
            .and_then(|data| data.get("song"))
            .and_then(|song| song.get("list"))
            .and_then(Value::as_array)
            .map(|songs| songs.iter().filter_map(Self::map_track).collect())
            .unwrap_or_default();
        Ok(tracks)
    }

    async fn get_music_url(
        &self,
        track: &Track,
        quality: Quality,
        cookie: Option<&str>,
    ) -> Result<StreamInfo> {
        let mid = track.id.trim();
        let filename = Self::filename(mid, quality);
        let body = json!({
            "req_0": {
                "module": "vkey.GetVkeyServer",
                "method": "CgiGetVkey",
                "param": {
                    "guid": "10000",
                    "songmid": [mid],
                    "songtype": [0],
                    "uin": "0",
                    "loginflag": 1,
                    "platform": "20",
                    "filename": [filename]
                }
            },
            "comm": {"uin": 0, "format": "json", "ct": 24, "cv": 0}
        });
        let value = self
            .transport
            .post_json(
                "https://u.y.qq.com/cgi-bin/musicu.fcg",
                &body,
                &self.headers(cookie),
            )
            .await?;
        let data = value
            .get("req_0")
            .and_then(|req| req.get("data"))
            .ok_or_else(|| {
                AppError::provider(format!(
                    "QQ 音乐未返回播放数据：{}",
                    truncate(&value.to_string(), 150)
                ))
            })?;
        let purl = data
            .get("midurlinfo")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(|info| info.get("purl"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if purl.is_empty() {
            return Err(AppError::provider(format!(
                "《{}》无法获取 QQ 音乐播放地址（可能需要 VIP 或已下架）",
                track.title
            )));
        }
        let sip = data
            .get("sip")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(Value::as_str)
            .unwrap_or("https://dl.stream.qqmusic.qq.com/");
        let url = format!(
            "{}/{}",
            sip.trim_end_matches('/'),
            purl.trim_start_matches('/')
        );
        let mut stream = StreamInfo::new(url, quality, "qq");
        if let Some(ext) = filename.rsplit('.').next() {
            stream = stream.with_ext(ext);
        }
        Ok(stream)
    }

    async fn get_lyric(&self, track: &Track, cookie: Option<&str>) -> Result<LyricInfo> {
        let url = format!(
            "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1",
            crate::providers::encode_query(&track.id)
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        let text = value
            .get("lyric")
            .and_then(Value::as_str)
            .map(decode_entities)
            .unwrap_or_default();
        let translated = value
            .get("trans")
            .and_then(Value::as_str)
            .map(decode_entities)
            .filter(|text| !text.trim().is_empty());
        Ok(LyricInfo { text, translated })
    }

    async fn get_pic(&self, track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
        Ok(track.cover_url.clone())
    }

    async fn playlist_detail(&self, id: &str, cookie: Option<&str>) -> Result<Playlist> {
        if crate::core::is_qq_toplist(id) {
            return self.chart_detail(id, cookie).await;
        }
        let url = format!(
            "https://c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg?disstid={}&type=1&json=1&utf8=1",
            crate::providers::encode_query(id)
        );
        let value = self.transport.get_json(&url, &self.headers(cookie)).await?;
        Self::map_playlist(&value)
    }

    async fn account_profile(&self, cookie: Option<&str>) -> Result<AccountProfile> {
        let cookie = cookie
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| AppError::bad_request("读取 QQ 音乐会员信息需要登录 Cookie"))?;
        let uin = Self::uin(Some(cookie));
        let body = json!({
            "comm": {"ct": 24, "cv": 0},
            "req": {
                "module": "music.UserInfo.userInfoServer",
                "method": "GetUserInfo",
                "param": {}
            }
        });
        if let Ok(value) = self
            .transport
            .post_json(
                "https://u.y.qq.com/cgi-bin/musicu.fcg",
                &body,
                &self.headers(Some(cookie)),
            )
            .await
        {
            let has_profile = value
                .get("req")
                .and_then(|req| req.get("data"))
                .or_else(|| value.get("data"))
                .map(|data| {
                    data.get("nick").is_some()
                        || data.get("nickname").is_some()
                        || data.get("hostname").is_some()
                })
                .unwrap_or(false);
            if has_profile {
                return Ok(Self::map_profile(&value, "QQ 音乐账号", uin.as_deref()));
            }
        }

        let uin = uin
            .ok_or_else(|| AppError::bad_request("Cookie 中缺少 uin，无法读取 QQ 音乐账号资料"))?;
        let url = format!(
            "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss?hostuin={}&sin=0&size=1&format=json",
            crate::providers::encode_query(&uin)
        );
        let value = self
            .transport
            .get_json(&url, &self.headers(Some(cookie)))
            .await?;
        let data = value.get("data").unwrap_or(&Value::Null);
        let nickname = data
            .get("hostname")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("QQ 音乐账号");
        Ok(Self::map_profile(data, nickname, Some(&uin)))
    }

    async fn account_playlists(&self, cookie: Option<&str>) -> Result<Vec<PlaylistSummary>> {
        let cookie = cookie
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| AppError::bad_request("读取 QQ 音乐歌单需要登录 Cookie"))?;
        let uin = Self::uin(Some(cookie))
            .ok_or_else(|| AppError::bad_request("Cookie 中缺少 uin，无法读取 QQ 音乐歌单"))?;
        let profile = self.account_profile(Some(cookie)).await.ok();
        let creator = profile
            .as_ref()
            .map(|profile| profile.nickname.clone())
            .unwrap_or_default();

        let created_url = format!(
            "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss?hostuin={}&sin=0&size=100&format=json",
            crate::providers::encode_query(&uin)
        );
        let collected_url = format!(
            "https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg?ct=20&cid=205360956&userid={}&reqtype=3&sin=0&size=100&format=json",
            crate::providers::encode_query(&uin)
        );
        let mut errors = Vec::new();
        let mut lists = Vec::new();

        match self
            .transport
            .get_json(&created_url, &self.headers(Some(cookie)))
            .await
        {
            Ok(value) => {
                let entries = value
                    .get("data")
                    .and_then(|data| data.get("disslist"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for item in entries {
                    if let Some(mut summary) = Self::map_summary(&item, false) {
                        if summary.creator.is_empty() {
                            summary.creator = creator.clone();
                        }
                        lists.push(summary);
                    }
                }
            }
            Err(error) => errors.push(error.user_message()),
        }

        match self
            .transport
            .get_json(&collected_url, &self.headers(Some(cookie)))
            .await
        {
            Ok(value) => {
                let data = value.get("data").unwrap_or(&Value::Null);
                let entries = data
                    .get("cdlist")
                    .or_else(|| data.get("disslist"))
                    .or_else(|| data.get("list"))
                    .or_else(|| data.get("v_playlist"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for item in entries {
                    if let Some(mut summary) = Self::map_summary(&item, true) {
                        if summary.creator.is_empty() {
                            summary.creator = creator.clone();
                        }
                        lists.push(summary);
                    }
                }
            }
            Err(error) => errors.push(format!("收藏歌单：{}", error.user_message())),
        }

        if lists.is_empty() && !errors.is_empty() {
            return Err(AppError::provider(format!(
                "QQ 音乐歌单读取失败：{}",
                errors.join("；")
            )));
        }
        let mut seen = std::collections::HashSet::new();
        lists.retain(|item| seen.insert(item.id.clone()));
        Ok(lists)
    }
}

/// Parses `musicToplist.ToplistInfoServer/GetAll` into a flat chart catalog.
pub fn parse_chart_catalog(value: &Value) -> Vec<ChartMeta> {
    let mut out = Vec::new();
    let groups = value
        .get("topList")
        .and_then(|item| item.get("data"))
        .and_then(|item| item.get("group"))
        .and_then(Value::as_array);
    let Some(groups) = groups else {
        return out;
    };
    for group in groups {
        let group_name = group
            .get("groupName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(items) = group.get("toplist").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            // MV 榜 (recType 10010) 返回的是 MV 而不是歌曲，无法按单曲下载。
            if item.get("recType").and_then(Value::as_u64) == Some(10010) {
                continue;
            }
            let Some(id) = item.get("topId").and_then(|value| {
                value
                    .as_i64()
                    .map(|number| number.to_string())
                    .or_else(|| value.as_str().map(ToString::to_string))
            }) else {
                continue;
            };
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if title.trim().is_empty() {
                continue;
            }
            out.push(ChartMeta {
                id,
                title,
                group: group_name.clone(),
                update_type: item.get("updateType").and_then(Value::as_u64).unwrap_or(0) as u8,
                period: item
                    .get("period")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                update_time: item
                    .get("updateTime")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                update_tips: item
                    .get("updateTips")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                subtitle: item
                    .get("musichallSubtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                total: item.get("totalNum").and_then(Value::as_u64).unwrap_or(0) as u32,
                cover_url: item
                    .get("headPicUrl")
                    .or_else(|| item.get("frontPicUrl"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            });
        }
    }
    out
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
            for (needle, value) in self.calls.lock().unwrap().iter() {
                if url.contains(needle) {
                    return Ok(value.clone());
                }
            }
            Err(AppError::provider(format!("unexpected url: {url}")))
        }

        async fn post_form_json(
            &self,
            _url: &str,
            _form: &[(String, String)],
            _headers: &Headers,
        ) -> Result<Value> {
            Err(AppError::provider("not used"))
        }

        async fn post_json(&self, url: &str, _body: &Value, _headers: &Headers) -> Result<Value> {
            for (needle, value) in self.calls.lock().unwrap().iter() {
                if url.contains(needle) {
                    return Ok(value.clone());
                }
            }
            Err(AppError::provider(format!("unexpected url: {url}")))
        }

        async fn get_bytes(&self, _url: &str, _headers: &Headers) -> Result<Vec<u8>> {
            Err(AppError::provider("not used"))
        }
    }

    fn provider(responses: Vec<(&str, Value)>) -> QqMusicProvider {
        let mock = Arc::new(Mock {
            calls: Mutex::new(
                responses
                    .into_iter()
                    .map(|(needle, value)| (needle.to_string(), value))
                    .collect(),
            ),
        });
        QqMusicProvider::new(mock)
    }

    fn song() -> Value {
        json!({
            "songmid": "003OUlho2HcRHC",
            "songname": "晴天",
            "singer": [{"name": "周杰伦"}],
            "albumname": "叶惠美",
            "albummid": "000MkMni19ClKG",
            "interval": 269
        })
    }

    #[tokio::test]
    async fn parses_search() {
        let provider = provider(vec![(
            "client_search_cp",
            json!({"code": 0, "data": {"song": {"list": [song()]}}}),
        )]);
        let tracks = provider.search("晴天", 1, 20, None).await.unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "003OUlho2HcRHC");
        assert_eq!(tracks[0].artist, "周杰伦");
        assert!(tracks[0].cover_url.is_some());
    }

    #[tokio::test]
    async fn resolves_stream_url() {
        let provider = provider(vec![(
            "musicu.fcg",
            json!({"req_0": {"data": {"sip": ["https://dl.stream.qqmusic.qq.com/"], "midurlinfo": [{"purl": "M800003.mp3"}]}}}),
        )]);
        let track = Track::new("003OUlho2HcRHC", MusicPlatform::QQMusic, "晴天", "周杰伦");
        let stream = provider
            .get_music_url(&track, Quality::High, None)
            .await
            .unwrap();
        assert_eq!(stream.url, "https://dl.stream.qqmusic.qq.com/M800003.mp3");
        assert_eq!(stream.ext, "mp3");
    }

    #[tokio::test]
    async fn parses_playlist_and_lyric() {
        let provider = provider(vec![
            (
                "fcg_ucc_getcdinfo_byids_cp",
                json!({"cdlist": [{"disstid": 1, "dissname": "歌单", "logo": "https://x/l.jpg", "nickname": "小明", "songlist": [song()]}]}),
            ),
            (
                "fcg_query_lyric_new",
                json!({"lyric": "[00:00]hi &amp; bye", "trans": "[00:00]你好"}),
            ),
        ]);
        let playlist = provider.playlist_detail("1", None).await.unwrap();
        assert_eq!(playlist.name, "歌单");
        assert_eq!(playlist.track_count, 1);

        let track = Track::new("003OUlho2HcRHC", MusicPlatform::QQMusic, "晴天", "周杰伦");
        let lyric = provider.get_lyric(&track, None).await.unwrap();
        assert_eq!(lyric.text, "[00:00]hi & bye");
        assert_eq!(lyric.translated.as_deref(), Some("[00:00]你好"));
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(decode_entities("a&#58;b&#x2F;c"), "a:b/c");
    }

    #[tokio::test]
    async fn reads_account_profile_and_membership() {
        let provider = provider(vec![(
            "musicu.fcg",
            json!({
                "req": {
                    "data": {
                        "nick": "绿钻用户",
                        "headPic": "https://x/avatar.jpg",
                        "vipInfo": {"isVip": 1, "vipType": 2}
                    }
                }
            }),
        )]);
        let profile = provider
            .account_profile(Some("uin=123456; qm_keyst=abc"))
            .await
            .unwrap();
        assert_eq!(profile.nickname, "绿钻用户");
        assert_eq!(profile.user_id.as_deref(), Some("123456"));
        assert_eq!(profile.vip_level, crate::core::VipLevel::Svip);
        assert_eq!(profile.vip_label.as_deref(), Some("绿钻SVIP"));
    }

    #[tokio::test]
    async fn reads_created_and_collected_qq_playlists() {
        let provider = provider(vec![
            (
                "fcg_user_created_diss",
                json!({
                    "code": 0,
                    "data": {
                        "hostname": "小明",
                        "disslist": [
                            {"tid": 101, "diss_name": "我喜欢的音乐", "diss_cover": "https://x/a.jpg", "song_cnt": 3}
                        ]
                    }
                }),
            ),
            (
                "fcg_get_profile_order_asset",
                json!({
                    "code": 0,
                    "data": {
                        "cdlist": [
                            {"dissid": 202, "diss_name": "收藏的歌单", "logo": "https://x/b.jpg", "song_cnt": 5, "nickname": "别人"}
                        ]
                    }
                }),
            ),
        ]);
        let lists = provider
            .account_playlists(Some("p_uin=123456; qm_keyst=abc"))
            .await
            .unwrap();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].id, "101");
        assert!(!lists[0].subscribed);
        assert_eq!(lists[0].creator, "小明");
        assert_eq!(lists[1].id, "202");
        assert!(lists[1].subscribed);
        assert_eq!(lists[1].creator, "别人");
    }

    #[test]
    fn parses_chart_catalog_with_issue_and_size() {
        let value = json!({
            "code": 0,
            "topList": {"data": {"group": [{
                "groupName": "巅峰榜",
                "toplist": [
                    {"topId": 26, "title": "热歌榜", "updateType": 1, "period": "2026-12-15",
                     "updateTime": "2026-12-15", "updateTips": "每日更新", "totalNum": 300,
                     "headPicUrl": "https://x/a.jpg", "musichallSubtitle": "_20首歌新上榜"},
                    {"topId": 62, "title": "飙升榜", "updateType": 1, "period": "2026-12-14",
                     "updateTime": "2026-12-14", "totalNum": 100}
                ]
            }]}}
        });
        let catalog = parse_chart_catalog(&value);
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0].id, "26");
        assert_eq!(catalog[0].title, "热歌榜");
        assert_eq!(catalog[0].issue_key(), "2026-12-15");
        assert_eq!(catalog[0].total, 300);
        assert!(catalog[0].is_daily());
        assert_eq!(catalog[0].frequency_label(), "每日更新");
        assert_eq!(catalog[0].subtitle, "_20首歌新上榜");
        assert_eq!(catalog[1].issue_key(), "2026-12-14");
    }

    #[tokio::test]
    async fn chart_detail_reads_full_issue_from_musicu() {
        let provider = provider(vec![(
            "musicu.fcg",
            json!({
                "code": 0,
                "detail": {
                    "code": 0,
                    "data": {
                        "data": {
                            "topId": 26,
                            "title": "热歌榜",
                            "period": "2026-12-15",
                            "updateTime": "2026-12-15",
                            "updateTips": "每日更新",
                            "totalNum": 2,
                            "headPicUrl": "https://x/a.jpg",
                            "song": [
                                {"rank": 1, "songId": 101, "title": "A", "singerName": "S", "cover": "https://x/c.jpg"},
                                {"rank": 2, "songId": 102, "title": "B", "singerName": "T"}
                            ]
                        },
                        "songInfoList": [
                            {"mid": "m1", "name": "A", "singer": [{"name": "S"}], "album": {"name": "Al", "mid": "am"}, "interval": 200},
                            {"mid": "m2", "name": "B", "singer": [{"name": "T"}], "interval": 180}
                        ]
                    }
                }
            }),
        )]);
        let playlist = provider.playlist_detail("26", None).await.unwrap();
        assert_eq!(playlist.name, "QQ 音乐热歌榜");
        assert_eq!(playlist.track_count, 2);
        assert_eq!(playlist.tracks[0].id, "m1");
        assert_eq!(playlist.tracks[0].track_no, 1);
        assert_eq!(playlist.tracks[1].track_no, 2);
        assert!(playlist.description.contains("2026-12-15 期"));
        assert_eq!(playlist.cover_url.as_deref(), Some("https://x/a.jpg"));
    }

    #[tokio::test]
    async fn chart_detail_falls_back_to_ranked_song_rows() {
        let provider = provider(vec![(
            "musicu.fcg",
            json!({
                "code": 0,
                "detail": {"data": {"data": {
                    "title": "飙升榜",
                    "period": "2026-12-14",
                    "totalNum": 1,
                    "song": [{"rank": 1, "songId": 9001, "title": "只上榜", "singerName": "某人", "cover": "https://x/z.jpg"}]
                }, "songInfoList": []}}
            }),
        )]);
        let playlist = provider.playlist_detail("62", None).await.unwrap();
        assert_eq!(playlist.name, "QQ 音乐飙升榜");
        assert_eq!(playlist.tracks.len(), 1);
        assert_eq!(playlist.tracks[0].id, "9001");
        assert_eq!(
            playlist.tracks[0].cover_url.as_deref(),
            Some("https://x/z.jpg")
        );
    }

    #[test]
    fn extracts_numeric_uin_and_ignores_openid() {
        assert_eq!(
            QqMusicProvider::uin(Some("uin=oAbCdEf; p_uin=987654321")),
            Some("987654321".to_string())
        );
        assert_eq!(
            QqMusicProvider::uin(Some("uin=123456")),
            Some("123456".to_string())
        );
    }
}
