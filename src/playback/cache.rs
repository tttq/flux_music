//! Playback cache shared by the streaming player and the download engine.
//!
//! Playback resolves a real audio URL, then fills this cache in the
//! background. Downloads can reuse a completed cache entry instead of asking
//! the source for the same URL again.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::{fs, io::AsyncWriteExt};

use crate::{
    core::{Quality, StreamInfo, Track},
    error::{AppError, Result},
};

const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CachedAudio {
    pub path: PathBuf,
    pub quality: Quality,
    pub ext: String,
    pub size: u64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    quality: Quality,
    ext: String,
    size: u64,
    source: String,
}

#[derive(Clone)]
pub struct PlaybackCache {
    root: Arc<PathBuf>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for PlaybackCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackCache")
            .field("root", &self.root)
            .field("in_flight", &self.in_flight.lock().len())
            .finish()
    }
}

impl PlaybackCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Arc::new(root.into()),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn root(&self) -> &Path {
        self.root.as_path()
    }

    #[cfg(test)]
    pub(crate) fn put_for_test(
        &self,
        track: &Track,
        quality: Quality,
        ext: &str,
        source: &str,
        bytes: &[u8],
    ) -> CachedAudio {
        std::fs::create_dir_all(self.root.as_path()).unwrap();
        let key = cache_key(track);
        let path = self.root.join(format!("{key}.{ext}"));
        std::fs::write(&path, bytes).unwrap();
        std::fs::write(
            self.root.join(format!("{key}.json")),
            serde_json::to_vec(&CacheMeta {
                quality,
                ext: ext.to_string(),
                size: bytes.len() as u64,
                source: source.to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        CachedAudio {
            path,
            quality,
            ext: ext.to_string(),
            size: bytes.len() as u64,
            source: source.to_string(),
        }
    }

    /// Returns a completed cache entry at or above `min_quality`.
    pub fn ready(&self, track: &Track, min_quality: Quality) -> Option<CachedAudio> {
        self.best_ready(track)
            .filter(|entry| entry.quality >= min_quality)
    }

    /// Returns the best completed cache entry for a track, regardless of the
    /// requested quality. Playback prefers an existing file over resolving a
    /// short-lived upstream URL again.
    pub fn best_ready(&self, track: &Track) -> Option<CachedAudio> {
        self.get_by_key(&cache_key(track))
    }

    /// Waits for an in-flight cache fill for `track` to finish. This lets the
    /// player defer prefetching the following tracks until the current track
    /// has been persisted, so preloading does not compete with the song that
    /// is already being played.
    pub async fn wait_until_ready(
        &self,
        track: &Track,
        min_quality: Quality,
        timeout: Duration,
    ) -> bool {
        let key = cache_key(track);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.ready(track, min_quality).is_some() {
                return true;
            }
            if !self.in_flight.lock().contains(&key) {
                return self.ready(track, min_quality).is_some();
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Looks up a completed entry by its stable cache key. The key is a fixed
    /// 32-char digest, so callers can safely use it in a URL.
    pub fn get_by_key(&self, key: &str) -> Option<CachedAudio> {
        if key.len() != 32 || !key.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return None;
        }
        let meta_path = self.root.join(format!("{key}.json"));
        let text = std::fs::read_to_string(meta_path).ok()?;
        let meta: CacheMeta = serde_json::from_str(&text).ok()?;
        if meta.size == 0 {
            return None;
        }
        let path = self.root.join(format!("{key}.{}", meta.ext));
        let size = std::fs::metadata(&path).ok()?.len();
        if size != meta.size {
            return None;
        }
        Some(CachedAudio {
            path,
            quality: meta.quality,
            ext: meta.ext,
            size,
            source: meta.source,
        })
    }

    /// Starts a background cache fill for a resolved playback stream.
    pub fn spawn_store(&self, client: Client, track: Track, stream: StreamInfo) {
        if !cacheable(&stream) {
            return;
        }
        if self
            .ready(&track, stream.quality)
            .is_some_and(|entry| entry.quality >= stream.quality)
        {
            return;
        }
        let key = cache_key(&track);
        if !self.in_flight.lock().insert(key.clone()) {
            return;
        }
        let cache = self.clone();
        tokio::spawn(async move {
            let result = cache.store(&client, &track, &stream).await;
            cache.in_flight.lock().remove(&key);
            match result {
                Ok(Some(entry)) => tracing::debug!(
                    path = %entry.path.display(),
                    quality = %entry.quality,
                    "播放缓存已写入"
                ),
                Ok(None) => {}
                Err(error) => tracing::debug!(%error, "播放缓存写入失败"),
            }
        });
    }

    async fn store(
        &self,
        client: &Client,
        track: &Track,
        stream: &StreamInfo,
    ) -> Result<Option<CachedAudio>> {
        if !cacheable(stream) {
            return Ok(None);
        }
        fs::create_dir_all(self.root.as_path()).await?;
        let key = cache_key(track);
        let ext = safe_ext(&stream.ext, stream.quality);
        let destination = self.root.join(format!("{key}.{ext}"));
        let part = self.root.join(format!("{key}.{ext}.part"));
        let meta_path = self.root.join(format!("{key}.json"));

        let mut request = client
            .get(&stream.url)
            .timeout(Duration::from_secs(30 * 60));
        for (name, value) in &stream.headers {
            request = request.header(name, value);
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| AppError::provider(format!("缓存音频请求失败：{error}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::provider(format!(
                "缓存音频返回 HTTP {}",
                status.as_u16()
            )));
        }

        let _ = fs::remove_file(&part).await;
        let mut file = fs::File::create(&part).await?;
        let mut downloaded = 0u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| AppError::provider(format!("读取缓存音频失败：{error}")))?
        {
            if chunk.is_empty() {
                continue;
            }
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_CACHE_BYTES {
                drop(file);
                let _ = fs::remove_file(&part).await;
                return Err(AppError::provider("音频超过播放缓存上限"));
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);

        if downloaded == 0 {
            let _ = fs::remove_file(&part).await;
            return Err(AppError::provider("缓存音频为空"));
        }

        if let Some(existing) = self.ready(track, stream.quality) {
            if existing.quality >= stream.quality {
                let _ = fs::remove_file(&part).await;
                return Ok(Some(existing));
            }
        }

        if destination.exists() {
            let _ = fs::remove_file(&destination).await;
        }
        fs::rename(&part, &destination).await?;

        let meta = CacheMeta {
            quality: stream.quality,
            ext: ext.clone(),
            size: downloaded,
            source: stream.source.clone(),
        };
        let tmp_meta = meta_path.with_extension("json.part");
        fs::write(&tmp_meta, serde_json::to_vec(&meta)?).await?;
        if meta_path.exists() {
            let _ = fs::remove_file(&meta_path).await;
        }
        fs::rename(&tmp_meta, &meta_path).await?;

        Ok(Some(CachedAudio {
            path: destination,
            quality: stream.quality,
            ext,
            size: downloaded,
            source: stream.source.clone(),
        }))
    }
}

fn cacheable(stream: &StreamInfo) -> bool {
    let ext = stream.ext.to_ascii_lowercase();
    !stream.url.trim().is_empty()
        && !stream.url.starts_with("data:")
        && !stream.url.starts_with("file:")
        && !ext.contains("m3u8")
        && !ext.contains("mpd")
}

fn safe_ext(ext: &str, quality: Quality) -> String {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 8 || !ext.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        quality.extension().to_string()
    } else {
        ext
    }
}

pub fn cache_key(track: &Track) -> String {
    use md5::{Digest, Md5};
    let identity = if track.id.trim().is_empty() {
        format!("{}:{}:{}", track.platform.key(), track.title, track.artist)
    } else {
        format!(
            "{}:{}:{}",
            track.platform.key(),
            track.source_id.as_deref().unwrap_or_default(),
            track.id
        )
    };
    let digest = Md5::digest(identity.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MusicPlatform;

    #[test]
    fn cache_key_is_stable_and_distinguishes_sources() {
        let mut first = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        first.source_id = Some("wy".to_string());
        let mut second = first.clone();
        assert_eq!(cache_key(&first), cache_key(&second));
        second.source_id = Some("tx".to_string());
        assert_ne!(cache_key(&first), cache_key(&second));
    }

    #[tokio::test]
    async fn stores_a_resolved_stream() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                .await
                .unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let cache = PlaybackCache::new(dir.path());
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream =
            StreamInfo::new(format!("http://{address}/a.mp3"), Quality::High, "wy").with_ext("mp3");
        let entry = cache
            .store(&Client::new(), &track, &stream)
            .await
            .unwrap()
            .expect("cache entry");
        assert_eq!(entry.size, 5);
        assert_eq!(std::fs::read(&entry.path).unwrap(), b"hello");
        let ready = cache.ready(&track, Quality::High).unwrap();
        assert_eq!(ready.path, entry.path);
    }

    #[test]
    fn completed_entries_respect_quality() {
        let dir = tempfile::tempdir().unwrap();
        let cache = PlaybackCache::new(dir.path());
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let key = cache_key(&track);
        std::fs::write(dir.path().join(format!("{key}.flac")), b"abc").unwrap();
        std::fs::write(
            dir.path().join(format!("{key}.json")),
            serde_json::to_vec(&CacheMeta {
                quality: Quality::Lossless,
                ext: "flac".to_string(),
                size: 3,
                source: "wy".to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        assert!(cache.ready(&track, Quality::High).is_some());
        assert!(cache.ready(&track, Quality::HiRes).is_none());
    }

    #[tokio::test]
    async fn wait_until_ready_finishes_after_an_in_flight_fill() {
        let dir = tempfile::tempdir().unwrap();
        let cache = PlaybackCache::new(dir.path());
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let key = cache_key(&track);
        cache.in_flight.lock().insert(key.clone());
        let worker = cache.clone();
        let worker_track = track.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            worker.put_for_test(&worker_track, Quality::High, "mp3", "wy", b"audio");
            worker.in_flight.lock().remove(&key);
        });

        assert!(
            cache
                .wait_until_ready(&track, Quality::High, Duration::from_secs(2))
                .await
        );
        assert!(cache.ready(&track, Quality::High).is_some());
    }
}
