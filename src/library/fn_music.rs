//! Optional fnOS Music playlist mirror.
//!
//! fnOS Music does not import arbitrary `.m3u` files placed in the music
//! library.  Its own web app talks to `/music/api/v1`; this module uses the
//! same, documented-by-behaviour endpoints to create/update real fnOS
//! playlists.  The integration is opt-in because it needs a fnOS account.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::{app_config::FnMusicConfig, loader::ConfigManager},
    core::{PlaylistOrigin, SavedPlaylist, Track},
    error::{AppError, Result},
    library::index::MusicIndex,
    storage::playlist_repo::PlaylistRepo,
};

const PAGE_SIZE: u32 = 500;
const MAX_PAGES: u32 = 50;

#[derive(Debug, Clone, Default)]
pub struct FnSyncReport {
    pub playlists: usize,
    pub created: usize,
    pub updated: usize,
    pub added_tracks: usize,
    pub removed_tracks: usize,
    pub unmatched_tracks: usize,
    pub skipped_playlists: usize,
    pub errors: Vec<String>,
}

impl FnSyncReport {
    pub fn summary(&self) -> String {
        let mut text = format!(
            "飞牛音乐歌单同步完成：{} 个歌单，新建 {} 个，更新 {} 个，新增 {} 首，移除 {} 首",
            self.playlists, self.created, self.updated, self.added_tracks, self.removed_tracks
        );
        if self.unmatched_tracks > 0 {
            text.push_str(&format!("，未匹配 {} 首", self.unmatched_tracks));
        }
        if self.skipped_playlists > 0 {
            text.push_str(&format!("，无本地曲目 {} 个", self.skipped_playlists));
        }
        if !self.errors.is_empty() {
            text.push_str(&format!("；{} 个歌单失败", self.errors.len()));
        }
        text
    }
}

#[derive(Debug, Clone, Default)]
pub struct FnConnectionReport {
    pub playlists: usize,
    pub tracks: usize,
}

#[derive(Clone)]
pub struct FnMusicService {
    config: Arc<ConfigManager>,
    repo: PlaylistRepo,
    index: Arc<MusicIndex>,
    last_auto: Arc<Mutex<Option<Instant>>>,
}

impl std::fmt::Debug for FnMusicService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FnMusicService").finish()
    }
}

impl FnMusicService {
    pub fn new(config: Arc<ConfigManager>, repo: PlaylistRepo, index: Arc<MusicIndex>) -> Self {
        Self {
            config,
            repo,
            index,
            last_auto: Arc::new(Mutex::new(None)),
        }
    }

    fn settings(&self) -> FnMusicConfig {
        self.config.snapshot().fn_music
    }

    /// Verify the URL/account and return how many playlists and tracks are
    /// visible.  Used by the settings page's "test connection" button.
    pub async fn test_connection(&self) -> Result<FnConnectionReport> {
        Self::test_settings(&self.settings()).await
    }

    pub async fn test_settings(settings: &FnMusicConfig) -> Result<FnConnectionReport> {
        let client = FnClient::new(settings)?;
        let token = client.login().await?;
        let playlists = client.list_playlists(&token).await?;
        let tracks = client.list_tracks(&token).await?;
        Ok(FnConnectionReport {
            playlists: playlists.len(),
            tracks: tracks.len(),
        })
    }

    /// Mirror every local playlist.  Account-only playlists are skipped until
    /// the user copies them to the local library.
    pub async fn sync_all(&self) -> Result<FnSyncReport> {
        let settings = self.settings();
        if !settings.is_configured() {
            return Err(AppError::config(
                "尚未启用飞牛音乐同步，请先在系统设置中填写地址和账号",
            ));
        }
        let playlists = self.repo.list(PlaylistOrigin::Imported, None, 500).await?;
        let mut report = FnSyncReport {
            playlists: playlists.len(),
            ..Default::default()
        };
        if playlists.is_empty() {
            return Ok(report);
        }

        let client = FnClient::new(&settings)?;
        let token = client.login().await?;
        let remote_tracks = client.list_tracks(&token).await?;
        let index = RemoteTrackIndex::new(&remote_tracks);
        let mut remote_playlists = client.list_playlists(&token).await?;
        let mut state = self.load_state().await;

        for playlist in &playlists {
            let mut local = Vec::new();
            let mut unmatched = 0usize;
            for track in &playlist.tracks {
                let Some(path) = self.index.local_path(track) else {
                    continue;
                };
                match index.match_track(track, &path) {
                    Some(remote) => local.push((track.match_key(), remote.guid.clone())),
                    None => unmatched += 1,
                }
            }
            if local.is_empty() {
                report.skipped_playlists += 1;
                report.unmatched_tracks += unmatched;
                continue;
            }

            match self
                .sync_one(
                    &client,
                    &token,
                    playlist,
                    local,
                    &mut remote_playlists,
                    &mut state,
                )
                .await
            {
                Ok(stats) => {
                    report.created += stats.created;
                    report.updated += stats.updated;
                    report.added_tracks += stats.added;
                    report.removed_tracks += stats.removed;
                    report.unmatched_tracks += unmatched;
                }
                Err(error) => {
                    report
                        .errors
                        .push(format!("{}：{}", playlist.name, error.user_message()));
                }
            }
        }
        self.save_state(&state).await?;
        Ok(report)
    }

    pub async fn sync_playlist(&self, playlist: &SavedPlaylist) -> Result<FnSyncReport> {
        let settings = self.settings();
        if !settings.is_configured() {
            return Err(AppError::config(
                "尚未启用飞牛音乐同步，请先在系统设置中填写地址和账号",
            ));
        }
        let client = FnClient::new(&settings)?;
        let token = client.login().await?;
        let remote_tracks = client.list_tracks(&token).await?;
        let index = RemoteTrackIndex::new(&remote_tracks);
        let mut remote_playlists = client.list_playlists(&token).await?;
        let mut state = self.load_state().await;

        let mut local = Vec::new();
        let mut unmatched = 0usize;
        for track in &playlist.tracks {
            let Some(path) = self.index.local_path(track) else {
                continue;
            };
            match index.match_track(track, &path) {
                Some(remote) => local.push((track.match_key(), remote.guid.clone())),
                None => unmatched += 1,
            }
        }
        if local.is_empty() {
            return Err(AppError::bad_request(
                "该歌单没有可在飞牛音乐曲库中匹配到的本地歌曲",
            ));
        }
        let stats = self
            .sync_one(
                &client,
                &token,
                playlist,
                local,
                &mut remote_playlists,
                &mut state,
            )
            .await?;
        self.save_state(&state).await?;
        Ok(FnSyncReport {
            playlists: 1,
            created: stats.created,
            updated: stats.updated,
            added_tracks: stats.added,
            removed_tracks: stats.removed,
            unmatched_tracks: unmatched,
            skipped_playlists: 0,
            errors: Vec::new(),
        })
    }

    async fn sync_one(
        &self,
        client: &FnClient,
        token: &str,
        playlist: &SavedPlaylist,
        local: Vec<(String, String)>,
        remote_playlists: &mut Vec<RemotePlaylist>,
        state: &mut SyncState,
    ) -> Result<OnePlaylistStats> {
        let current = local.iter().cloned().collect::<HashMap<_, _>>();
        let previous = state
            .playlists
            .get(&playlist.id)
            .cloned()
            .unwrap_or_default();
        let mut existing = previous
            .guid
            .as_deref()
            .and_then(|guid| remote_playlists.iter().find(|item| item.guid == guid))
            .cloned();

        let mut created = 0usize;
        if existing.is_none() {
            let name = unique_remote_name(&playlist.name, remote_playlists);
            let created_playlist = client.create_playlist(token, &name).await?;
            remote_playlists.push(created_playlist.clone());
            existing = Some(created_playlist);
            created = 1;
        }
        let remote = existing.expect("playlist was created above");

        let previous_guids = previous.tracks.values().cloned().collect::<HashSet<_>>();
        let current_guids = current.values().cloned().collect::<HashSet<_>>();
        let additions = current_guids
            .iter()
            .filter(|guid| !previous_guids.contains(*guid))
            .cloned()
            .collect::<Vec<_>>();
        let removals = previous_guids
            .iter()
            .filter(|guid| !current_guids.contains(*guid))
            .cloned()
            .collect::<Vec<_>>();

        if !additions.is_empty() {
            client.add_tracks(token, &remote.guid, &additions).await?;
        }
        if !removals.is_empty() {
            // A stale mapping can point at a playlist deleted in fnOS Music.
            // Adding already recreated it, so ignore a failed cleanup rather
            // than losing the new playlist.
            if let Err(error) = client.remove_tracks(token, &remote.guid, &removals).await {
                tracing::warn!(%error, "清理飞牛音乐歌单旧曲目失败");
            }
        }

        state.playlists.insert(
            playlist.id.clone(),
            PlaylistState {
                guid: Some(remote.guid),
                name: remote.name,
                tracks: current,
            },
        );
        Ok(OnePlaylistStats {
            created,
            updated: usize::from(created == 0 && (!additions.is_empty() || !removals.is_empty())),
            added: additions.len(),
            removed: removals.len(),
        })
    }

    async fn state_path(&self) -> Result<PathBuf> {
        Ok(self
            .config
            .resolved_paths()?
            .data_dir
            .join("fn_music_sync.json"))
    }

    async fn load_state(&self) -> SyncState {
        let Ok(path) = self.state_path().await else {
            return SyncState::default();
        };
        match tokio::fs::read(&path).await {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => SyncState::default(),
        }
    }

    async fn save_state(&self, state: &SyncState) -> Result<()> {
        let path = self.state_path().await?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let body = serde_json::to_vec_pretty(state)?;
        let temp = path.with_extension("json.tmp");
        tokio::fs::write(&temp, body).await?;
        tokio::fs::rename(&temp, &path).await?;
        Ok(())
    }

    /// Periodically mirror playlists when `auto_sync` is enabled.  The ticker
    /// is deliberately light: it checks once a minute and obeys the configured
    /// interval, so changing settings does not require a restart.
    pub fn spawn_worker(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let settings = this.settings();
                if !settings.enabled || !settings.auto_sync || !settings.is_configured() {
                    continue;
                }
                let interval =
                    Duration::from_secs(settings.sync_interval_minutes.clamp(1, 1440) * 60);
                let due = this
                    .last_auto
                    .lock()
                    .map(|time| time.elapsed() >= interval)
                    .unwrap_or(true);
                if !due {
                    continue;
                }
                match this.sync_all().await {
                    Ok(report) => {
                        tracing::info!(summary = %report.summary(), "飞牛音乐自动同步完成");
                        *this.last_auto.lock() = Some(Instant::now());
                    }
                    Err(error) => {
                        tracing::warn!(%error, "飞牛音乐自动同步失败");
                    }
                }
            }
        });
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SyncState {
    #[serde(default)]
    playlists: HashMap<String, PlaylistState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PlaylistState {
    #[serde(default)]
    guid: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    tracks: HashMap<String, String>,
}

struct OnePlaylistStats {
    created: usize,
    updated: usize,
    added: usize,
    removed: usize,
}

#[derive(Debug, Clone)]
struct FnClient {
    http: Client,
    base: String,
    username: String,
    password: String,
}

impl FnClient {
    fn new(settings: &FnMusicConfig) -> Result<Self> {
        let base = normalize_base_url(&settings.effective_host_url())?;
        let http = Client::builder()
            .timeout(Duration::from_secs(25))
            .danger_accept_invalid_certs(settings.accept_invalid_certs)
            .build()?;
        Ok(Self {
            http,
            base,
            username: settings.username.trim().to_string(),
            password: settings.password.clone(),
        })
    }

    async fn login(&self) -> Result<String> {
        let password = hex_sha256(&self.password);
        let body = serde_json::json!({
            "deviceId": "flux-music",
            "username": self.username,
            "password": password,
        });
        let envelope: Envelope<LoginData> =
            self.post_json("/user/password-login", "", &body).await?;
        let data = envelope.into_data("登录飞牛音乐")?;
        if data.user_token.trim().is_empty() {
            return Err(AppError::integration("飞牛音乐登录成功但没有返回 token"));
        }
        Ok(data.user_token)
    }

    async fn list_playlists(&self, token: &str) -> Result<Vec<RemotePlaylist>> {
        let mut result = Vec::new();
        for page in 1..=MAX_PAGES {
            let path = format!("/playlist/list?page={page}&size={PAGE_SIZE}");
            let envelope: Envelope<FnList<RemotePlaylist>> = self.get_json(&path, token).await?;
            let Some(list) = envelope.data else {
                break;
            };
            result.extend(list.list);
            if result.len() as u64 >= list.total || list.total == 0 {
                break;
            }
        }
        Ok(result)
    }

    async fn list_tracks(&self, token: &str) -> Result<Vec<RemoteTrack>> {
        let mut result = Vec::new();
        for page in 1..=MAX_PAGES {
            let path = format!("/track/list?page={page}&size={PAGE_SIZE}");
            let envelope: Envelope<FnList<RemoteTrack>> = self.get_json(&path, token).await?;
            let Some(list) = envelope.data else {
                break;
            };
            result.extend(list.list);
            if result.len() as u64 >= list.total || list.total == 0 {
                break;
            }
        }
        Ok(result)
    }

    async fn create_playlist(&self, token: &str, name: &str) -> Result<RemotePlaylist> {
        let body = serde_json::json!({ "name": name });
        let envelope: Envelope<RemotePlaylist> =
            self.post_json("/playlist/create", token, &body).await?;
        let mut playlist = envelope.into_data("创建飞牛音乐歌单")?;
        if playlist.guid.trim().is_empty() {
            return Err(AppError::integration("飞牛音乐没有返回新歌单的 guid"));
        }
        if playlist.name.trim().is_empty() {
            playlist.name = name.to_string();
        }
        Ok(playlist)
    }

    async fn add_tracks(&self, token: &str, guid: &str, tracks: &[String]) -> Result<()> {
        let body = serde_json::json!({ "guid": guid, "trackGUIDs": tracks });
        let envelope: Envelope<serde_json::Value> =
            self.post_json("/playlist/add-track", token, &body).await?;
        envelope.into_data("向飞牛音乐歌单添加歌曲")?;
        Ok(())
    }

    async fn remove_tracks(&self, token: &str, guid: &str, tracks: &[String]) -> Result<()> {
        let body = serde_json::json!({ "guid": guid, "trackGUIDs": tracks });
        let envelope: Envelope<serde_json::Value> = self
            .post_json("/playlist/remove-track", token, &body)
            .await?;
        envelope.into_data("从飞牛音乐歌单移除歌曲")?;
        Ok(())
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        token: &str,
    ) -> Result<Envelope<T>> {
        let mut request = self.http.get(self.url(path));
        if !token.is_empty() {
            request = request
                .header(reqwest::header::COOKIE, format!("music-token={token}"))
                .bearer_auth(token);
        }
        decode_response(request.send().await?, path).await
    }

    async fn post_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        token: &str,
        body: &serde_json::Value,
    ) -> Result<Envelope<T>> {
        let mut request = self.http.post(self.url(path)).json(body);
        if !token.is_empty() {
            request = request
                .header(reqwest::header::COOKIE, format!("music-token={token}"))
                .bearer_auth(token);
        }
        decode_response(request.send().await?, path).await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
}

async fn decode_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    path: &str,
) -> Result<Envelope<T>> {
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        return Err(AppError::integration(format!(
            "飞牛音乐 {} 返回 HTTP {}：{}",
            path,
            status.as_u16(),
            truncate(&text, 180)
        )));
    }
    let envelope: Envelope<T> = serde_json::from_str(&text).map_err(|error| {
        AppError::integration(format!(
            "飞牛音乐 {} 返回格式无法解析：{}（{}）",
            path,
            error,
            truncate(&text, 120)
        ))
    })?;
    Ok(envelope)
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: Option<String>,
    data: Option<T>,
}

impl<T> Envelope<T> {
    fn into_data(self, action: &str) -> Result<T> {
        if self.code != 0 {
            let detail = match self.code {
                120001 => {
                    "账号或密码错误（120001）。请确认密码中的大小写和末尾标点也完整填写".to_string()
                }
                120002 => "飞牛音乐账号已被禁用（120002）".to_string(),
                120006 => "飞牛音乐密码不能为空（120006）".to_string(),
                99999 => "飞牛音乐登录已失效，请重新测试连接（99999）".to_string(),
                _ => self
                    .message
                    .unwrap_or_else(|| format!("错误码 {}", self.code)),
            };
            return Err(AppError::integration(format!("{action}失败：{detail}")));
        }
        self.data
            .ok_or_else(|| AppError::integration(format!("{action}失败：响应缺少 data")))
    }
}

#[derive(Debug, Deserialize)]
struct LoginData {
    #[serde(rename = "userToken", default)]
    user_token: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct FnList<T> {
    #[serde(default)]
    list: Vec<T>,
    #[serde(default)]
    total: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RemotePlaylist {
    #[serde(default)]
    guid: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RemoteTrack {
    #[serde(default)]
    guid: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: Option<RemoteName>,
    #[serde(default)]
    path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RemoteName {
    #[serde(default)]
    name: String,
}

impl RemoteTrack {
    fn artist_name(&self) -> &str {
        self.artist
            .as_ref()
            .map(|name| name.name.as_str())
            .unwrap_or("")
    }
}

struct RemoteTrackIndex {
    by_path: HashMap<String, String>,
    by_title_artist: HashMap<String, String>,
}

impl RemoteTrackIndex {
    fn new(tracks: &[RemoteTrack]) -> Self {
        let mut by_path = HashMap::new();
        let mut by_title_artist = HashMap::new();
        for track in tracks {
            if track.guid.is_empty() {
                continue;
            }
            let path_key = path_tail(&track.path);
            if !path_key.is_empty() {
                by_path
                    .entry(path_key)
                    .or_insert_with(|| track.guid.clone());
            }
            let title_key = title_artist_key(&track.title, track.artist_name());
            if !title_key.is_empty() {
                by_title_artist
                    .entry(title_key)
                    .or_insert_with(|| track.guid.clone());
            }
        }
        Self {
            by_path,
            by_title_artist,
        }
    }

    fn match_track(&self, track: &Track, local_path: &std::path::Path) -> Option<RemoteMatch> {
        let local_key = path_tail(&local_path.to_string_lossy());
        if !local_key.is_empty() {
            if let Some(guid) = self.by_path.get(&local_key) {
                return Some(RemoteMatch { guid: guid.clone() });
            }
        }
        let title_key = title_artist_key(&track.title, &track.artist);
        if !title_key.is_empty() {
            if let Some(guid) = self.by_title_artist.get(&title_key) {
                return Some(RemoteMatch { guid: guid.clone() });
            }
        }
        let _ = track.duration_secs;
        None
    }
}

struct RemoteMatch {
    guid: String,
}

fn normalize_base_url(raw: &str) -> Result<String> {
    let mut value = raw.trim().trim_end_matches('/').to_string();
    if value.is_empty() {
        return Err(AppError::config("飞牛音乐服务地址不能为空"));
    }
    if !value.starts_with("http://") && !value.starts_with("https://") {
        return Err(AppError::config(
            "飞牛音乐服务地址必须以 http:// 或 https:// 开头",
        ));
    }
    // Accept the common variants users paste from the fnOS address bar:
    // http://host:5666, http://host:5666/music, .../music/api/v1.
    while value.ends_with("/music/api/v1") {
        value.truncate(value.len() - "/music/api/v1".len());
    }
    while value.ends_with("/music") {
        value.truncate(value.len() - "/music".len());
    }
    Ok(format!("{value}/music/api/v1"))
}

fn unique_remote_name(name: &str, playlists: &[RemotePlaylist]) -> String {
    if !playlists.iter().any(|item| item.name == name) {
        return name.to_string();
    }
    let candidate = format!("{name} · Flux Music");
    if !playlists.iter().any(|item| item.name == candidate) {
        return candidate;
    }
    format!("{candidate} {}", chrono::Local::now().format("%m%d%H%M"))
}

fn hex_sha256(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn path_tail(path: &str) -> String {
    let parts = path
        .split(['/', '\\'])
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>();
    let start = parts.len().saturating_sub(3);
    parts[start..].join("/").to_lowercase()
}

fn title_artist_key(title: &str, artist: &str) -> String {
    let normalize = |value: &str| {
        value
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(|ch: char| ch.to_lowercase())
            .collect::<String>()
    };
    let title = normalize(title);
    let artist = normalize(artist);
    if title.is_empty() {
        String::new()
    } else {
        format!("{title}|{artist}")
    }
}

fn truncate(value: &str, max: usize) -> String {
    let mut text = value.trim().replace(['\r', '\n'], " ");
    if text.chars().count() > max {
        text = text.chars().take(max).collect::<String>() + "…";
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_fn_music_base_urls() {
        assert_eq!(
            normalize_base_url("http://nas.local:5666/").unwrap(),
            "http://nas.local:5666/music/api/v1"
        );
        assert_eq!(
            normalize_base_url("https://nas.local/music/api/v1").unwrap(),
            "https://nas.local/music/api/v1"
        );
        assert_eq!(
            normalize_base_url("http://nas.local:5666/music").unwrap(),
            "http://nas.local:5666/music/api/v1"
        );
    }

    #[test]
    fn matches_paths_by_last_three_segments() {
        assert_eq!(
            path_tail("/vol1/1000/Music/周杰伦/叶惠美/晴天.flac"),
            "周杰伦/叶惠美/晴天.flac"
        );
        assert_eq!(
            path_tail(r"D:\Music\周杰伦\叶惠美\晴天.flac"),
            "周杰伦/叶惠美/晴天.flac"
        );
    }

    #[test]
    fn hashes_fn_music_passwords_like_the_web_client() {
        assert_eq!(
            hex_sha256("p"),
            "148de9c5a7a44d19e56cd9ae1a554bf67847afb0c58f6e12fa29ac7ddfca9940"
        );
    }

    #[test]
    fn remote_index_falls_back_to_title_and_artist() {
        let index = RemoteTrackIndex::new(&[RemoteTrack {
            guid: "track-1".to_string(),
            title: "晴天".to_string(),
            artist: Some(RemoteName {
                name: "周杰伦".to_string(),
            }),
            path: "/vol1/Music/other/path/unknown.flac".to_string(),
        }]);
        let track = Track::new("song-1", crate::core::MusicPlatform::Lx, "晴天", "周杰伦");
        let matched = index
            .match_track(
                &track,
                std::path::Path::new("/music/周杰伦/叶惠美/晴天.flac"),
            )
            .unwrap();
        assert_eq!(matched.guid, "track-1");
    }
}
