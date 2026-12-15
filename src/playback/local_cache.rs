//! 音乐库文件的本地分块缓存。
//!
//! 飞牛把网盘挂载成 `/vol...` 下的目录后，播放器按 Range 直接读云盘会在
//! 拖动进度条或码率较高时卡顿。这里模仿 CloudDrive2 的“按需读取 + 本地
//! 稀疏缓存”思路：文件按固定大小分块，第一次读到哪个块就把该块写到 NAS
//! 本地磁盘，同时预读后面的块；再次播放同一首歌时直接命中本地缓存。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures_util::{
    stream::{try_unfold, BoxStream},
    StreamExt,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
};

use crate::{
    config::app_config::PlaybackCacheConfig,
    error::{AppError, Result},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    source: String,
    size: u64,
    mtime_ns: u64,
    chunk_size: u64,
    chunks: Vec<u64>,
    complete: bool,
}

/// 单首歌对应的本地缓存文件。
pub struct LocalCacheEntry {
    pub key: String,
    pub source_path: PathBuf,
    pub data_path: PathBuf,
    meta_path: PathBuf,
    pub size: u64,
    pub chunk_size: u64,
    source_mtime_ns: u64,
    chunks: RwLock<HashSet<u64>>,
    complete: AtomicBool,
    fill_lock: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for LocalCacheEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCacheEntry")
            .field("key", &self.key)
            .field("source", &self.source_path)
            .field("size", &self.size)
            .field("chunks", &self.chunks.read().len())
            .finish()
    }
}

impl LocalCacheEntry {
    fn total_chunks(&self) -> u64 {
        self.size.div_ceil(self.chunk_size)
    }

    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Relaxed)
    }

    pub fn cached_chunks(&self) -> usize {
        self.chunks.read().len()
    }

    /// 确保第 `index` 个分块已落到本地缓存。并发请求会串行填充同一个块。
    pub async fn ensure_chunk(&self, index: u64) -> Result<()> {
        if index >= self.total_chunks() || self.chunks.read().contains(&index) {
            return Ok(());
        }
        let _guard = self.fill_lock.lock().await;
        if self.chunks.read().contains(&index) {
            return Ok(());
        }

        let offset = index.saturating_mul(self.chunk_size);
        let length = (self.size - offset).min(self.chunk_size) as usize;
        let mut source = fs::File::open(&self.source_path)
            .await
            .map_err(|error| AppError::internal(format!("打开音乐缓存源文件失败：{error}")))?;
        source
            .seek(SeekFrom::Start(offset))
            .await
            .map_err(|error| AppError::internal(format!("定位音乐缓存源文件失败：{error}")))?;
        let mut buffer = vec![0u8; length];
        source
            .read_exact(&mut buffer)
            .await
            .map_err(|error| AppError::internal(format!("读取音乐缓存源文件失败：{error}")))?;

        let mut target = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&self.data_path)
            .await
            .map_err(|error| AppError::internal(format!("打开本地缓存文件失败：{error}")))?;
        target
            .seek(SeekFrom::Start(offset))
            .await
            .map_err(|error| AppError::internal(format!("定位本地缓存文件失败：{error}")))?;
        target
            .write_all(&buffer)
            .await
            .map_err(|error| AppError::internal(format!("写入本地缓存失败：{error}")))?;
        target
            .flush()
            .await
            .map_err(|error| AppError::internal(format!("刷新本地缓存失败：{error}")))?;

        self.chunks.write().insert(index);
        let complete = self.chunks.read().len() as u64 >= self.total_chunks();
        self.complete.store(complete, Ordering::Relaxed);
        self.persist_meta(complete).await?;
        Ok(())
    }

    async fn persist_meta(&self, complete: bool) -> Result<()> {
        let mut chunks = self.chunks.read().iter().copied().collect::<Vec<_>>();
        chunks.sort_unstable();
        if chunks.len() as u64 > self.total_chunks() {
            chunks.truncate(self.total_chunks() as usize);
        }
        let meta = CacheMeta {
            source: self.source_path.to_string_lossy().to_string(),
            size: self.size,
            mtime_ns: self.source_mtime_ns,
            chunk_size: self.chunk_size,
            chunks,
            complete,
        };
        let temp = self.meta_path.with_extension("json.part");
        fs::write(&temp, serde_json::to_vec(&meta)?).await?;
        if self.meta_path.exists() {
            let _ = fs::remove_file(&self.meta_path).await;
        }
        fs::rename(&temp, &self.meta_path).await?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct CacheStats {
    pub entries: usize,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
}

#[derive(Clone)]
pub struct LocalFileCache {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    enabled: AtomicBool,
    max_bytes: u64,
    chunk_size: u64,
    read_ahead: usize,
    cache_local_files: bool,
    entries: Mutex<HashMap<String, Arc<LocalCacheEntry>>>,
    path_entries: Mutex<HashMap<PathBuf, (Instant, Arc<LocalCacheEntry>)>>,
    prefetching: Mutex<HashSet<String>>,
    hits: AtomicU64,
    misses: AtomicU64,
    last_evict: Mutex<Instant>,
}

impl std::fmt::Debug for LocalFileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalFileCache")
            .field("root", &self.inner.root)
            .field("enabled", &self.enabled())
            .field("entries", &self.inner.entries.lock().len())
            .finish()
    }
}

impl LocalFileCache {
    pub fn new(root: impl Into<PathBuf>, config: &PlaybackCacheConfig) -> Self {
        let root = root.into();
        let _ = std::fs::create_dir_all(&root);
        Self {
            inner: Arc::new(Inner {
                root,
                enabled: AtomicBool::new(config.enabled),
                max_bytes: config.max_bytes(),
                chunk_size: config.chunk_size_bytes(),
                read_ahead: config.read_ahead(),
                cache_local_files: config.cache_local_files,
                entries: Mutex::new(HashMap::new()),
                path_entries: Mutex::new(HashMap::new()),
                prefetching: Mutex::new(HashSet::new()),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                last_evict: Mutex::new(Instant::now() - Duration::from_secs(3600)),
            }),
        }
    }

    pub fn root(&self) -> &Path {
        self.inner.root.as_path()
    }

    pub fn enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    /// 设置页保存后立即生效；缓存目录/分块大小仍需重启。
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.enabled.store(enabled, Ordering::Relaxed);
    }

    /// 返回文件对应的缓存条目；不需要缓存（本地盘、关闭缓存、空文件）时返回 `None`。
    pub async fn entry_for(&self, path: &Path) -> Result<Option<Arc<LocalCacheEntry>>> {
        self.entry_for_mode(path, false).await
    }

    /// 强制缓存音乐库文件（即使它与缓存目录在同一设备）。飞牛 App 的播放
    /// 流量必须走这里，否则远程挂载被识别为本地盘时会绕过缓存。
    pub async fn entry_for_always(&self, path: &Path) -> Result<Option<Arc<LocalCacheEntry>>> {
        self.entry_for_mode(path, true).await
    }

    async fn entry_for_mode(
        &self,
        path: &Path,
        force: bool,
    ) -> Result<Option<Arc<LocalCacheEntry>>> {
        if !self.enabled() {
            return Ok(None);
        }
        // Range 播放会对同一文件连续发很多请求。路径缓存把重复的远程 stat
        // 降为一次，30 秒内的后续请求直接复用内存条目。
        if let Some((checked, entry)) = self.inner.path_entries.lock().get(path).cloned() {
            if checked.elapsed() < Duration::from_secs(30) {
                return Ok(Some(entry));
            }
        }
        let metadata = match fs::metadata(path).await {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => metadata,
            _ => return Ok(None),
        };
        if !force && !self.inner.cache_local_files && !is_remote_mount(path, &self.inner.root) {
            return Ok(None);
        }

        let size = metadata.len();
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        let key = cache_key(path, size, mtime);
        if let Some(entry) = self.inner.entries.lock().get(&key).cloned() {
            self.inner
                .path_entries
                .lock()
                .insert(path.to_path_buf(), (Instant::now(), entry.clone()));
            return Ok(Some(entry));
        }

        let dir = self.inner.root.join(&key);
        let data_path = dir.join("data.bin");
        let meta_path = dir.join("meta.json");
        fs::create_dir_all(&dir)
            .await
            .map_err(|error| AppError::internal(format!("创建播放缓存目录失败：{error}")))?;
        if !data_path.exists() {
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&data_path)
                .await
                .map_err(|error| AppError::internal(format!("创建播放缓存文件失败：{error}")))?;
        }

        let mut chunks = HashSet::new();
        let mut complete = false;
        if let Ok(text) = fs::read_to_string(&meta_path).await {
            if let Ok(meta) = serde_json::from_str::<CacheMeta>(&text) {
                if meta.source == path.to_string_lossy()
                    && meta.size == size
                    && meta.mtime_ns == mtime
                    && meta.chunk_size == self.inner.chunk_size
                {
                    chunks = meta.chunks.into_iter().collect();
                    complete = meta.complete
                        || chunks.len() as u64 >= size.div_ceil(self.inner.chunk_size);
                }
            }
        }

        let entry = Arc::new(LocalCacheEntry {
            key: key.clone(),
            source_path: path.to_path_buf(),
            data_path,
            meta_path,
            size,
            chunk_size: self.inner.chunk_size,
            source_mtime_ns: mtime,
            chunks: RwLock::new(chunks),
            complete: AtomicBool::new(complete),
            fill_lock: tokio::sync::Mutex::new(()),
        });
        self.inner.entries.lock().insert(key, entry.clone());
        self.inner
            .path_entries
            .lock()
            .insert(path.to_path_buf(), (Instant::now(), entry.clone()));
        self.evict();
        Ok(Some(entry))
    }

    /// 命中缓存条目（用于统计）。
    pub fn note_hit(&self) {
        self.inner.hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_miss(&self) {
        self.inner.misses.fetch_add(1, Ordering::Relaxed);
    }

    /// 播放分块后，后台预读后续分块。预读不阻塞当前响应。
    pub fn prefetch(&self, entry: &Arc<LocalCacheEntry>, index: u64) {
        if self.inner.read_ahead == 0 || entry.is_complete() {
            return;
        }
        let total = entry.total_chunks();
        for offset in 1..=self.inner.read_ahead as u64 {
            let next = index.saturating_add(offset);
            if next >= total {
                break;
            }
            if entry.chunks.read().contains(&next) {
                continue;
            }
            let token = format!("{}:{next}", entry.key);
            if !self.inner.prefetching.lock().insert(token.clone()) {
                continue;
            }
            let entry = entry.clone();
            let cache = self.clone();
            tokio::spawn(async move {
                let _ = entry.ensure_chunk(next).await;
                cache.inner.prefetching.lock().remove(&token);
            });
        }
    }

    /// 读取 `[start, end]` 的字节流，按分块从本地缓存/源文件读取。
    pub fn read_stream(
        &self,
        entry: Arc<LocalCacheEntry>,
        start: u64,
        end: u64,
    ) -> BoxStream<'static, std::result::Result<Bytes, std::io::Error>> {
        let cache = self.clone();
        try_unfold(
            (entry, start, end, cache),
            move |(entry, position, end, cache)| async move {
                if position > end {
                    return Ok(None);
                }
                let index = position / entry.chunk_size;
                entry.ensure_chunk(index).await.map_err(to_io_error)?;
                let chunk_end = ((index + 1) * entry.chunk_size).min(entry.size);
                let read_end = (end + 1).min(chunk_end);
                let length = read_end.saturating_sub(position) as usize;
                let mut file = fs::File::open(&entry.data_path).await?;
                file.seek(SeekFrom::Start(position)).await?;
                let mut buffer = vec![0u8; length];
                file.read_exact(&mut buffer).await?;
                cache.prefetch(&entry, index);
                Ok(Some((Bytes::from(buffer), (entry, read_end, end, cache))))
            },
        )
        .boxed()
    }

    pub fn stats(&self) -> CacheStats {
        let mut entries = 0;
        let mut bytes: u64 = 0;
        if let Ok(read_dir) = std::fs::read_dir(&self.inner.root) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                if let Ok(metadata) = std::fs::metadata(path.join("data.bin")) {
                    entries += 1;
                    bytes = bytes.saturating_add(metadata.len());
                }
            }
        }
        CacheStats {
            entries,
            bytes,
            hits: self.inner.hits.load(Ordering::Relaxed),
            misses: self.inner.misses.load(Ordering::Relaxed),
        }
    }

    pub async fn clear(&self) -> Result<()> {
        self.inner.entries.lock().clear();
        self.inner.path_entries.lock().clear();
        self.inner.prefetching.lock().clear();
        let root = self.inner.root.clone();
        if root.exists() {
            fs::remove_dir_all(&root)
                .await
                .map_err(|error| AppError::internal(format!("清空播放缓存失败：{error}")))?;
        }
        fs::create_dir_all(&root)
            .await
            .map_err(|error| AppError::internal(format!("重新创建播放缓存目录失败：{error}")))?;
        self.inner.hits.store(0, Ordering::Relaxed);
        self.inner.misses.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn evict(&self) {
        if self.inner.max_bytes == u64::MAX {
            return;
        }
        let mut last = self.inner.last_evict.lock();
        if last.elapsed() < Duration::from_secs(30) {
            return;
        }
        *last = Instant::now();
        drop(last);

        let active = self
            .inner
            .entries
            .lock()
            .keys()
            .cloned()
            .collect::<HashSet<_>>();
        let Ok(read_dir) = std::fs::read_dir(&self.inner.root) else {
            return;
        };
        let mut items = Vec::new();
        let mut total = 0u64;
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let data = path.join("data.bin");
            let Ok(metadata) = std::fs::metadata(&data) else {
                continue;
            };
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(metadata.len());
            items.push((modified, metadata.len(), path));
        }
        let target = self.inner.max_bytes.saturating_mul(8) / 10;
        if total <= self.inner.max_bytes {
            return;
        }
        items.sort_by_key(|(modified, _, _)| *modified);
        for (_, size, path) in items {
            if total <= target {
                break;
            }
            let key = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            if active.contains(&key) {
                continue;
            }
            if std::fs::remove_dir_all(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

fn cache_key(path: &Path, size: u64, mtime: u64) -> String {
    use md5::{Digest, Md5};
    let identity = format!("{}:{size}:{mtime}", path.to_string_lossy());
    let digest = Md5::digest(identity.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn to_io_error(error: AppError) -> std::io::Error {
    std::io::Error::other(error.user_message())
}

/// 判断文件是否位于与缓存目录不同的设备（fnOS 的网盘挂载通常表现为独立的
/// FUSE 设备）。在非 Unix 平台上无法判断，默认不缓存，交给配置开关。
#[cfg(unix)]
fn is_remote_mount(path: &Path, cache_root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(path), std::fs::metadata(cache_root)) {
        (Ok(file), Ok(root)) => file.dev() != root.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_remote_mount(_path: &Path, _cache_root: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    #[tokio::test]
    async fn caches_chunks_and_reads_ranges() {
        let source = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let file = source.path().join("song.flac");
        let data = (0..64 * 1024).map(|index| index as u8).collect::<Vec<_>>();
        std::fs::write(&file, &data).unwrap();

        let config = PlaybackCacheConfig {
            enabled: true,
            cache_local_files: true,
            chunk_size_kb: 64,
            read_ahead_chunks: 1,
            ..PlaybackCacheConfig::default()
        };
        let cache = LocalFileCache::new(cache_dir.path().join("cache"), &config);
        let entry = cache.entry_for(&file).await.unwrap().expect("entry");

        let mut stream = cache.read_stream(entry.clone(), 10, 1000);
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.try_next().await.unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, &data[10..=1000]);

        // 第二次读取同一范围应全部命中，不再访问源文件。
        std::fs::write(&file, b"changed").unwrap();
        let mut stream = cache.read_stream(entry.clone(), 10, 1000);
        let mut second = Vec::new();
        while let Some(chunk) = stream.try_next().await.unwrap() {
            second.extend_from_slice(&chunk);
        }
        assert_eq!(second, bytes);
        assert_eq!(entry.cached_chunks(), 1);
    }

    #[tokio::test]
    async fn stats_and_clear_work() {
        let source = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let file = source.path().join("song.mp3");
        std::fs::write(&file, b"hello").unwrap();
        let config = PlaybackCacheConfig {
            enabled: true,
            cache_local_files: true,
            chunk_size_kb: 64,
            ..PlaybackCacheConfig::default()
        };
        let cache = LocalFileCache::new(cache_dir.path().join("cache"), &config);
        let entry = cache.entry_for(&file).await.unwrap().expect("entry");
        assert!(entry.ensure_chunk(0).await.is_ok());
        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert!(stats.bytes > 0);
        cache.clear().await.unwrap();
        assert_eq!(cache.stats().entries, 0);
    }
}
