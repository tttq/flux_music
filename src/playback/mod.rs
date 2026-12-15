//! Short-lived browser playback sessions and the streaming proxy.

pub mod cache;
pub mod file_stream;
pub mod local_cache;

pub use cache::{CachedAudio, PlaybackCache};
pub use file_stream::{parse_byte_range, stream_audio_file, stream_audio_file_cached};
pub use local_cache::{CacheStats, LocalFileCache};

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use reqwest::{header::RANGE, Client};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    config::app_config::NetworkConfig,
    core::{Quality, StreamInfo, Track},
    error::{AppError, Result},
    providers::manager::ProviderManager,
};

const SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_SESSIONS: usize = 200;

#[derive(Debug, Clone)]
pub struct PlaybackSession {
    pub id: String,
    pub track: Track,
    pub stream: StreamInfo,
    /// Set when the ticket points at a completed download in the music
    /// library. These sessions are served from disk and never hit an upstream.
    pub local_path: Option<PathBuf>,
    pub created: Instant,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackTicket {
    pub id: String,
    pub stream_url: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub duration_secs: u32,
    pub quality: String,
    pub quality_label: String,
    pub expires_in_secs: u64,
    pub cached: bool,
}

#[derive(Clone)]
pub struct PlaybackService {
    sessions: Arc<RwLock<HashMap<String, PlaybackSession>>>,
    client: Client,
    cache: PlaybackCache,
    ttl: Duration,
}

impl std::fmt::Debug for PlaybackService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackService")
            .field("sessions", &self.sessions.read().len())
            .finish()
    }
}

impl PlaybackService {
    pub fn new(network: &NetworkConfig, cache: PlaybackCache) -> Result<Self> {
        let mut builder = Client::builder()
            // Playback can last several minutes. Use connect/read timeouts at
            // the connection level rather than an overall request deadline.
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(
                network.max_redirects.clamp(1, 20),
            ));
        if let Some(agent) = network.user_agents.first() {
            builder = builder.user_agent(agent);
        }
        if !network.proxy.trim().is_empty() {
            let proxy = reqwest::Proxy::all(network.proxy.trim())
                .map_err(|error| AppError::config(format!("代理地址无效：{error}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|error| AppError::internal(format!("初始化播放客户端失败：{error}")))?;
        Ok(Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            client,
            cache,
            ttl: SESSION_TTL,
        })
    }

    pub async fn create(
        &self,
        providers: &ProviderManager,
        track: Track,
        quality: Quality,
        local_path: Option<PathBuf>,
    ) -> Result<PlaybackTicket> {
        self.prune();

        // A completed download is the fastest and most reliable source. Serve
        // it from the music library before looking at caches or upstream APIs.
        if let Some(local_path) = local_path.filter(|path| local_file_ready(path)) {
            let id = Uuid::new_v4().to_string();
            let session = PlaybackSession {
                id: id.clone(),
                track: track.clone(),
                stream: StreamInfo::new("", quality, "本地音乐"),
                local_path: Some(local_path),
                created: Instant::now(),
            };
            self.insert_session(session);
            return Ok(PlaybackTicket {
                id: id.clone(),
                stream_url: format!("/api/playback/local/{id}"),
                title: track.title,
                artist: track.artist,
                album: track.album,
                cover_url: track.cover_url,
                duration_secs: track.duration_secs,
                quality: quality.key().to_string(),
                quality_label: "本地音乐".to_string(),
                expires_in_secs: self.ttl.as_secs(),
                cached: true,
            });
        }

        // Prefer an already cached file. A HiRes request may reuse a completed
        // lossless cache: it is locally available and avoids a new upstream
        // resolution, while still being a high-quality source.
        let cache_floor = if quality >= Quality::Lossless {
            Quality::Lossless
        } else {
            quality
        };
        if let Some(entry) = self
            .cache
            .best_ready(&track)
            .filter(|entry| entry.quality >= cache_floor)
        {
            let key = cache::cache_key(&track);
            return Ok(PlaybackTicket {
                id: format!("cache-{key}"),
                stream_url: format!("/api/playback/cache/{key}"),
                title: track.title,
                artist: track.artist,
                album: track.album,
                cover_url: track.cover_url,
                duration_secs: track.duration_secs,
                quality: entry.quality.key().to_string(),
                quality_label: format!("{} · 本地缓存", entry.quality.label()),
                expires_in_secs: self.ttl.as_secs(),
                cached: true,
            });
        }

        let stream = providers.get_music_url_playback(&track, quality).await?;
        // Caching starts right after resolution, so the audio is persisted
        // while the browser is already streaming it.
        self.cache
            .spawn_store(self.client.clone(), track.clone(), stream.clone());
        let id = Uuid::new_v4().to_string();
        let session = PlaybackSession {
            id: id.clone(),
            track: track.clone(),
            stream: stream.clone(),
            local_path: None,
            created: Instant::now(),
        };
        self.insert_session(session);
        Ok(PlaybackTicket {
            id: id.clone(),
            stream_url: format!("/api/playback/stream/{id}"),
            title: track.title,
            artist: track.artist,
            album: track.album,
            cover_url: track.cover_url,
            duration_secs: track.duration_secs,
            quality: stream.quality.key().to_string(),
            quality_label: stream.quality.label().to_string(),
            expires_in_secs: self.ttl.as_secs(),
            cached: false,
        })
    }

    fn insert_session(&self, session: PlaybackSession) {
        let id = session.id.clone();
        let mut sessions = self.sessions.write();
        sessions.insert(id, session);
        while sessions.len() > MAX_SESSIONS {
            if let Some(oldest) = sessions
                .values()
                .min_by_key(|session| session.created)
                .map(|session| session.id.clone())
            {
                sessions.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Resolves the on-disk file behind a local playback session.
    pub fn local_file(&self, id: &str) -> Option<PathBuf> {
        self.get(id).and_then(|session| session.local_path)
    }

    pub fn cached(&self, key: &str) -> Option<CachedAudio> {
        self.cache.get_by_key(key)
    }

    /// Resolves and caches the next few queue tracks in the background.
    ///
    /// The task first waits until the current track's cache fill has finished
    /// (or disappeared), then resolves each following track and starts its
    /// cache fill. The HTTP caller returns immediately.
    pub fn prefetch(
        &self,
        providers: Arc<ProviderManager>,
        current: Option<Track>,
        tracks: Vec<Track>,
        quality: Quality,
        limit: usize,
    ) -> usize {
        let mut planned = Vec::new();
        for track in tracks.into_iter().take(limit.max(1)) {
            if self.cache.ready(&track, quality).is_some() {
                continue;
            }
            let key = cache::cache_key(&track);
            if planned
                .iter()
                .any(|item: &Track| cache::cache_key(item) == key)
            {
                continue;
            }
            planned.push(track);
        }
        if planned.is_empty() {
            return 0;
        }
        let queued = planned.len();
        let service = self.clone();
        tokio::spawn(async move {
            if let Some(track) = current {
                // Do not compete with the song that is already playing. If its
                // cache was not started (for example an M3U8 stream), this
                // returns immediately and prefetch continues normally.
                service
                    .cache
                    .wait_until_ready(&track, quality, Duration::from_secs(90))
                    .await;
            }
            for track in planned {
                if service.cache.ready(&track, quality).is_some() {
                    continue;
                }
                match providers.get_music_url_playback(&track, quality).await {
                    Ok(stream) => {
                        service
                            .cache
                            .spawn_store(service.client.clone(), track, stream);
                    }
                    Err(error) => {
                        tracing::debug!(%error, title = %track.title, "预加载歌曲解析失败");
                    }
                }
            }
        });
        queued
    }

    pub fn get(&self, id: &str) -> Option<PlaybackSession> {
        let session = self.sessions.read().get(id).cloned();
        session.filter(|session| session.created.elapsed() < self.ttl)
    }

    pub async fn open_stream(&self, id: &str, range: Option<&str>) -> Result<reqwest::Response> {
        let session = self
            .get(id)
            .ok_or_else(|| AppError::NotFound("播放会话不存在或已过期".to_string()))?;
        let mut request = self.client.get(&session.stream.url);
        for (name, value) in &session.stream.headers {
            request = request.header(name, value);
        }
        if let Some(range) = range.filter(|value| !value.trim().is_empty()) {
            request = request.header(RANGE, range);
        }
        let response = request
            .send()
            .await
            .map_err(|error| AppError::provider(format!("请求音频失败：{error}")))?;
        let status = response.status();
        if !status.is_success() && status.as_u16() != 416 {
            let text = response.text().await.unwrap_or_default();
            return Err(AppError::provider(format!(
                "音频源返回 HTTP {}：{}",
                status.as_u16(),
                text.chars().take(160).collect::<String>()
            )));
        }
        Ok(response)
    }

    fn prune(&self) {
        let ttl = self.ttl;
        self.sessions
            .write()
            .retain(|_, session| session.created.elapsed() < ttl);
    }
}

fn local_file_ready(path: &Path) -> bool {
    path.is_file()
        && std::fs::metadata(path)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MusicPlatform;

    fn service(ttl: Duration) -> PlaybackService {
        PlaybackService {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            client: Client::new(),
            cache: PlaybackCache::new(std::env::temp_dir().join("flux-playback-test-cache")),
            ttl,
        }
    }

    fn session(id: &str, created: Instant) -> PlaybackSession {
        let mut track = Track::new(id, MusicPlatform::Netease, "Test", "Artist");
        track.album = "Album".to_string();
        track.duration_secs = 180;
        PlaybackSession {
            id: id.to_string(),
            track,
            stream: StreamInfo::new("https://example.com/audio.mp3", Quality::High, "test"),
            local_path: None,
            created,
        }
    }

    #[test]
    fn expired_sessions_are_not_returned() {
        let service = service(Duration::from_millis(5));
        service
            .sessions
            .write()
            .insert("old".to_string(), session("old", Instant::now()));
        std::thread::sleep(Duration::from_millis(12));
        assert!(service.get("old").is_none());
    }

    #[test]
    fn prune_removes_only_expired_sessions() {
        let service = service(Duration::from_secs(60));
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(120))
            .expect("clock supports subtraction");
        service
            .sessions
            .write()
            .insert("old".to_string(), session("old", expired));
        service
            .sessions
            .write()
            .insert("fresh".to_string(), session("fresh", Instant::now()));
        service.prune();
        let sessions = service.sessions.read();
        assert_eq!(sessions.len(), 1);
        assert!(sessions.contains_key("fresh"));
    }

    #[tokio::test]
    async fn local_library_file_wins_before_cache_and_providers() {
        let service = service(Duration::from_secs(60));
        let providers = ProviderManager::new(vec![], None, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("晴天.flac");
        std::fs::write(&path, b"fake-flac").unwrap();
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");

        let ticket = service
            .create(&providers, track, Quality::Lossless, Some(path.clone()))
            .await
            .unwrap();
        assert!(ticket.cached);
        assert!(ticket.stream_url.starts_with("/api/playback/local/"));
        assert!(ticket.quality_label.contains("本地音乐"));
        assert_eq!(service.local_file(&ticket.id), Some(path));
    }
}
