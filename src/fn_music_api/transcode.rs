//! 飞牛音乐 App 的服务端转码：本地音频 → AAC/fMP4 HLS。
//!
//! 官方 App 在「标准音质」下会先 `POST /api/v1/track/transcode`，然后请求
//! `GET /api/v1/track/hls/{guid}/preset.m3u8`，再按清单拉 `init.mp4` 与
//! `000NN.m4s`。这里用系统 ffmpeg 生成同一套 fMP4 分片：App 不再直接拉
//! 60–75 MB 的 FLAC，手机只下载约 320 kbps 的 AAC，卡顿会明显下降。已经是
//! 128–320 kbps 的 MP3/AAC/OGG 则直接播放原文件，不做二次有损转码。
//!
//! 设计上尽量少依赖 App 的时序：播放清单在 ffmpeg 还没完成时就按歌曲时长
//! 预生成完整 VOD；分片请求如果文件还没生成会短暂等待；ffmpeg 不可用或
//! 启动失败时返回 None，由调用方回落到原来的直出播放。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicU8, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::storage::music_index_repo::MusicIndexEntry;

const STATUS_STARTING: u8 = 0;
const STATUS_RUNNING: u8 = 1;
const STATUS_DONE: u8 = 2;
const STATUS_FAILED: u8 = 3;

const DEFAULT_BITRATE: &str = "320k";
const DEFAULT_HLS_TIME: f64 = 10.0;
/// 有损源文件平均码率低于这个值时直接播放原文件。对 MP3/AAC/OGG 这类
/// 本来就有损、体积也不大的曲目，再转一次码只会叠加一代损失；真正需要
/// 服务端转码的是 FLAC/APE/WAV 这类大体积无损文件。
const LOSSY_DIRECT_BITRATE: u64 = 360_000;
const DEFAULT_MAX_SESSIONS: usize = 2;
const DEFAULT_CACHE_MB: u64 = 512;
const DEFAULT_TTL: Duration = Duration::from_secs(120);

/// 是否真的需要对这首歌做服务端转码。
///
/// 官方 App 的「标准音质」会对所有曲目先请求 `/track/transcode`。如果源文件
/// 已经是 128–320 kbps 的 MP3/AAC/OGG，再编码成 128k AAC 会造成明显的二次
/// 损失；这类文件直接播放原始流即可，手机带宽也完全够用。FLAC、APE、WAV、
/// 高码率 ALAC 等大文件才转成 320k AAC，兼顾手机流畅度和听感。
/// 客户端是否明确要求“原始/无损”播放。
///
/// 官方 App 的「原始音质」通常直接走 `/track/stream`，但也可能在切换档位后
/// 仍然调用 `/track/transcode`。这里兼容常见的字段名和文案：只要请求里带了
/// 原始/无损/原音，或者目标码率高于 500 kbps，就视为要求源文件直出。
pub fn requests_source_quality(payload: &serde_json::Value) -> bool {
    for key in [
        "quality",
        "qualityLevel",
        "preset",
        "audioQuality",
        "soundQuality",
        "level",
        "mode",
    ] {
        let Some(text) = payload.get(key).and_then(serde_json::Value::as_str) else {
            continue;
        };
        let text = text.trim().to_ascii_lowercase();
        if [
            "original",
            "source",
            "lossless",
            "losslessaudio",
            "原音",
            "原始",
            "原文件",
            "无损",
            "hi-res",
            "hires",
            "沉浸声",
        ]
        .iter()
        .any(|needle| text.contains(needle))
        {
            return true;
        }
    }
    for key in ["bitrate", "bitRate", "audioBitrate", "targetBitrate"] {
        let Some(value) = payload.get(key) else {
            continue;
        };
        let kbps = match value {
            serde_json::Value::Number(number) => number.as_f64().map(|value| {
                if value >= 100_000.0 {
                    value / 1000.0
                } else {
                    value
                }
            }),
            serde_json::Value::String(text) => text
                .trim()
                .trim_end_matches("kbps")
                .trim_end_matches("k")
                .trim()
                .parse::<f64>()
                .ok()
                .map(|value| {
                    if value >= 100_000.0 {
                        value / 1000.0
                    } else {
                        value
                    }
                }),
            _ => None,
        };
        if kbps.is_some_and(|value| value >= 500.0) {
            return true;
        }
    }
    false
}

pub fn should_transcode(entry: &MusicIndexEntry) -> bool {
    let ext = entry
        .ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if !is_lossy_extension(&ext) {
        return true;
    }
    let seconds = u64::from(entry.duration_secs.max(1));
    let average_bps = entry.file_size.saturating_mul(8) / seconds;
    average_bps > LOSSY_DIRECT_BITRATE
}

fn is_lossy_extension(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "aac" | "m4a" | "mp4" | "ogg" | "oga" | "opus" | "wma"
    )
}

#[derive(Clone)]
pub struct TranscodeService {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    ffmpeg: Option<PathBuf>,
    bitrate: String,
    hls_time: f64,
    max_sessions: usize,
    max_cache_bytes: u64,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    running: Arc<AtomicU64>,
}

pub struct Session {
    guid: String,
    dir: PathBuf,
    duration_s: f64,
    hls_time: f64,
    segment_count: usize,
    status: AtomicU8,
    last_access: AtomicU64,
    child: Mutex<Option<Child>>,
}

impl std::fmt::Debug for TranscodeService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscodeService")
            .field("root", &self.inner.root)
            .field("ffmpeg", &self.inner.ffmpeg)
            .field("available", &self.available())
            .finish()
    }
}

impl TranscodeService {
    pub fn new(data_dir: &Path) -> Self {
        let root = data_dir.join("transcode-cache");
        let _ = std::fs::create_dir_all(&root);
        let ffmpeg = find_ffmpeg();
        let bitrate = std::env::var("FLUX_TRANSCODE_BITRATE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BITRATE.to_string());
        let hls_time = std::env::var("FLUX_TRANSCODE_HLS_TIME")
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| (3.0..=20.0).contains(value))
            .unwrap_or(DEFAULT_HLS_TIME);
        let max_sessions = std::env::var("FLUX_TRANSCODE_MAX_SESSIONS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_MAX_SESSIONS)
            .clamp(1, 8);
        let max_cache_bytes = std::env::var("FLUX_TRANSCODE_CACHE_MB")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(DEFAULT_CACHE_MB)
            .clamp(64, 8192)
            * 1024
            * 1024;
        if ffmpeg.is_some() {
            tracing::info!(root = %root.display(), bitrate, hls_time, max_sessions, "服务端转码已启用");
        } else {
            tracing::warn!(root = %root.display(), "未找到带 HLS muxer 的 ffmpeg，服务端转码不可用");
        }
        Self {
            inner: Arc::new(Inner {
                root,
                ffmpeg,
                bitrate,
                hls_time,
                max_sessions,
                max_cache_bytes,
                sessions: Mutex::new(HashMap::new()),
                running: Arc::new(AtomicU64::new(0)),
            }),
        }
    }

    pub fn available(&self) -> bool {
        self.inner.ffmpeg.is_some()
    }

    pub fn cache_root(&self) -> &Path {
        &self.inner.root
    }

    fn key(guid: &str, bitrate: &str, hls_time: f64) -> String {
        let mut hasher = Sha256::new();
        hasher.update(guid.as_bytes());
        hasher.update(b"|");
        hasher.update(bitrate.as_bytes());
        hasher.update(format!("|{hls_time:.1}").as_bytes());
        let digest = hasher.finalize();
        format!("{:x}", digest)[..32].to_string()
    }

    fn session_dir(&self, guid: &str) -> PathBuf {
        // 把码率和分片时长也纳入目录名。升级后码率从 128k/256k 改成 320k 时，
        // 旧的 128k 缓存不会被误认为新配置的完整缓存而直接复用。
        self.inner
            .root
            .join(Self::key(guid, &self.inner.bitrate, self.inner.hls_time))
    }

    fn touch(&self, session: &Session) {
        session.last_access.store(epoch_secs(), Ordering::Relaxed);
    }

    /// 取或创建转码会话。返回 None 表示 ffmpeg 不可用或并发已满，调用方
    /// 应回落到直出播放。
    pub async fn ensure(
        &self,
        guid: &str,
        source: &Path,
        duration_secs: u32,
    ) -> Option<Arc<Session>> {
        let ffmpeg = self.inner.ffmpeg.as_ref()?.clone();
        let duration = (duration_secs as f64).max(0.5);
        let segment_count = ((duration / self.inner.hls_time - 1e-9).ceil() as usize).max(1);
        let dir = self.session_dir(guid);

        {
            let sessions = self.inner.sessions.lock();
            if let Some(session) = sessions.get(guid) {
                self.touch(session);
                if session.status.load(Ordering::Relaxed) != STATUS_FAILED {
                    return Some(session.clone());
                }
            }
        }

        // 完整缓存可跨 App 重启复用：清单带 ENDLIST 且所有分片都在。
        if playlist_complete(&dir) {
            let session = Arc::new(Session {
                guid: guid.to_string(),
                dir,
                duration_s: duration,
                hls_time: self.inner.hls_time,
                segment_count,
                status: AtomicU8::new(STATUS_DONE),
                last_access: AtomicU64::new(epoch_secs()),
                child: Mutex::new(None),
            });
            self.inner
                .sessions
                .lock()
                .insert(guid.to_string(), session.clone());
            return Some(session);
        }

        if self.inner.running.load(Ordering::Relaxed) >= self.inner.max_sessions as u64 {
            tracing::warn!(guid, "转码并发已满，回落到直出播放");
            return None;
        }
        self.enforce_quota();
        self.inner.running.fetch_add(1, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            self.inner.running.fetch_sub(1, Ordering::Relaxed);
            tracing::warn!(%error, dir = %dir.display(), "创建转码目录失败");
            return None;
        }

        let mut commands = Command::new(&ffmpeg);
        commands
            .current_dir(&dir)
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-nostdin")
            .arg("-y")
            .arg("-i")
            .arg(source)
            .arg("-vn")
            .arg("-map_metadata")
            .arg("-1")
            .arg("-ac")
            .arg("2")
            .arg("-ar")
            .arg("44100")
            .arg("-c:a")
            .arg("aac")
            .arg("-b:a")
            .arg(&self.inner.bitrate)
            .arg("-f")
            .arg("hls")
            .arg("-hls_segment_type")
            .arg("fmp4")
            .arg("-hls_playlist_type")
            .arg("event")
            .arg("-hls_flags")
            .arg("temp_file+independent_segments")
            .arg("-hls_fmp4_init_filename")
            .arg("init.mp4")
            .arg("-hls_time")
            .arg(format!("{:.1}", self.inner.hls_time))
            .arg("-hls_segment_filename")
            .arg(dir.join("%05d.m4s"))
            .arg(dir.join("preset.m3u8"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = match commands.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.inner.running.fetch_sub(1, Ordering::Relaxed);
                let _ = std::fs::remove_dir_all(&dir);
                tracing::warn!(%error, source = %source.display(), "启动 ffmpeg 失败");
                return None;
            }
        };
        let session = Arc::new(Session {
            guid: guid.to_string(),
            dir,
            duration_s: duration,
            hls_time: self.inner.hls_time,
            segment_count,
            status: AtomicU8::new(STATUS_STARTING),
            last_access: AtomicU64::new(epoch_secs()),
            child: Mutex::new(Some(child)),
        });
        self.inner
            .sessions
            .lock()
            .insert(guid.to_string(), session.clone());
        let inner = self.inner.clone();
        let monitored = session.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let exit = {
                    let mut child = monitored.child.lock();
                    match child.as_mut() {
                        Some(process) => match process.try_wait() {
                            Ok(Some(status)) => Some(status.success()),
                            Ok(None) => None,
                            Err(_) => Some(false),
                        },
                        None => Some(false),
                    }
                };
                match exit {
                    None => {
                        if monitored.status.load(Ordering::Relaxed) == STATUS_STARTING {
                            monitored.status.store(STATUS_RUNNING, Ordering::Relaxed);
                        }
                    }
                    Some(success) => {
                        let status = if success && playlist_complete(&monitored.dir) {
                            STATUS_DONE
                        } else {
                            STATUS_FAILED
                        };
                        monitored.status.store(status, Ordering::Relaxed);
                        monitored.child.lock().take();
                        inner.running.fetch_sub(1, Ordering::Relaxed);
                        if status == STATUS_FAILED {
                            tracing::warn!(guid = %monitored.guid, "ffmpeg 转码失败");
                        }
                        break;
                    }
                }
            }
        });
        Some(session)
    }

    pub fn playlist(&self, guid: &str) -> Option<String> {
        let session = self.inner.sessions.lock().get(guid).cloned()?;
        self.touch(&session);
        match session.status.load(Ordering::Relaxed) {
            STATUS_FAILED => None,
            STATUS_DONE => Some(
                session
                    .actual_playlist()
                    .unwrap_or_else(|| session.playlist_text()),
            ),
            _ => Some(session.playlist_text()),
        }
    }

    pub async fn wait_for_file(&self, guid: &str, name: &str) -> Option<PathBuf> {
        let session = self.inner.sessions.lock().get(guid).cloned()?;
        let path = session.dir.join(name);
        let is_init = name == "init.mp4";
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(30) {
            if usable_file(&path) {
                // ffmpeg 的 temp_file 只保证分片原子发布，init.mp4 没有原子改名；
                // 首个分片出现才说明初始化段已经写完。
                if !is_init
                    || session.status.load(Ordering::Relaxed) == STATUS_DONE
                    || usable_file(&session.dir.join("00000.m4s"))
                {
                    self.touch(&session);
                    return Some(path);
                }
            }
            let status = session.status.load(Ordering::Relaxed);
            if status == STATUS_FAILED {
                return None;
            }
            if status == STATUS_DONE {
                return usable_file(&path).then_some(path);
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        None
    }

    /// 最后一个分片可能因为时长取整比清单少一点点。此时把已生成的尾部分片
    /// 顺序拼接成一个合法 fMP4 片段返回，避免 App 在最后几秒 404 跳歌。
    pub async fn tail_segment(&self, guid: &str, index: usize) -> Option<Vec<u8>> {
        let session = self.inner.sessions.lock().get(guid).cloned()?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(30) {
            if session.status.load(Ordering::Relaxed) == STATUS_DONE {
                let end = actual_segment_count(&session.dir).unwrap_or(session.segment_count);
                if index >= end {
                    return None;
                }
                let mut bytes = Vec::new();
                for position in index..end {
                    let path = session.dir.join(format!("{position:05}.m4s"));
                    if !usable_file(&path) {
                        continue;
                    }
                    let data = std::fs::read(&path).ok()?;
                    bytes.extend_from_slice(&data);
                }
                return (!bytes.is_empty()).then_some(bytes);
            }
            if session.status.load(Ordering::Relaxed) == STATUS_FAILED {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        None
    }

    /// 完整缓存超过配额时按最后访问时间淘汰；正在转码/播放的目录不动。
    fn enforce_quota(&self) {
        let limit = self.inner.max_cache_bytes;
        let active: HashSet<PathBuf> = self
            .inner
            .sessions
            .lock()
            .values()
            .filter(|session| session.status.load(Ordering::Relaxed) != STATUS_DONE)
            .map(|session| session.dir.clone())
            .collect();
        let Ok(entries) = std::fs::read_dir(&self.inner.root) else {
            return;
        };
        let mut candidates = Vec::new();
        let mut total = 0u64;
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() || active.contains(&dir) || !playlist_complete(&dir) {
                continue;
            }
            let size = directory_size(&dir);
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(UNIX_EPOCH);
            candidates.push((modified, dir, size));
            total = total.saturating_add(size);
        }
        if total <= limit {
            return;
        }
        candidates.sort_by_key(|(modified, _, _)| *modified);
        for (_, dir, size) in candidates {
            if total <= limit {
                break;
            }
            if std::fs::remove_dir_all(&dir).is_ok() {
                total = total.saturating_sub(size);
                tracing::info!(dir = %dir.display(), "转码缓存超配额，淘汰旧缓存");
            }
        }
    }

    pub fn heartbeat(&self, guid: &str) {
        if let Some(session) = self.inner.sessions.lock().get(guid) {
            self.touch(session);
        }
    }

    pub fn quit(&self, guid: &str) {
        let session = self.inner.sessions.lock().remove(guid);
        if let Some(session) = session {
            if let Some(child) = session.child.lock().as_mut() {
                let _ = child.kill();
            }
            if session.status.load(Ordering::Relaxed) != STATUS_DONE {
                let _ = std::fs::remove_dir_all(&session.dir);
            }
        }
    }

    /// 清理很久没有访问的会话，避免 App 异常退出后 ffmpeg 一直跑。
    pub fn sweep(&self) {
        let now = epoch_secs();
        let mut sessions = self.inner.sessions.lock();
        let stale: Vec<String> = sessions
            .iter()
            .filter(|(_, session)| {
                now.saturating_sub(session.last_access.load(Ordering::Relaxed))
                    > DEFAULT_TTL.as_secs()
            })
            .map(|(guid, _)| guid.clone())
            .collect();
        for guid in stale {
            if let Some(session) = sessions.remove(&guid) {
                if let Some(child) = session.child.lock().as_mut() {
                    let _ = child.kill();
                }
                if session.status.load(Ordering::Relaxed) != STATUS_DONE {
                    let _ = std::fs::remove_dir_all(&session.dir);
                }
            }
        }
    }
}

impl Session {
    pub fn playlist_text(&self) -> String {
        let mut lines = vec![
            "#EXTM3U".to_string(),
            "#EXT-X-VERSION:7".to_string(),
            format!("#EXT-X-TARGETDURATION:{:.0}", self.hls_time.max(1.0)),
            "#EXT-X-MEDIA-SEQUENCE:0".to_string(),
            "#EXT-X-PLAYLIST-TYPE:VOD".to_string(),
            "#EXT-X-MAP:URI=\"init.mp4\"".to_string(),
        ];
        for index in 0..self.segment_count {
            let remaining = self.duration_s - index as f64 * self.hls_time;
            let duration = if index + 1 == self.segment_count {
                remaining.max(0.001)
            } else {
                self.hls_time
            };
            let filename = if index + 1 == self.segment_count {
                format!("tail-{index:05}.m4s")
            } else {
                format!("{index:05}.m4s")
            };
            lines.push(format!("#EXTINF:{duration:.3},"));
            lines.push(filename);
        }
        lines.push("#EXT-X-ENDLIST".to_string());
        lines.join("\n") + "\n"
    }

    /// ffmpeg 完成后按真实生成的清单重排成 VOD，避免预测分片数与实际差一段。
    fn actual_playlist(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.dir.join("preset.m3u8")).ok()?;
        if !text.contains("#EXT-X-ENDLIST") {
            return None;
        }
        let mut entries: Vec<(f64, String)> = Vec::new();
        let mut pending_duration: Option<f64> = None;
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("#EXTINF:") {
                pending_duration = value
                    .split(',')
                    .next()
                    .and_then(|value| value.trim().parse::<f64>().ok());
            } else if !line.is_empty() && !line.starts_with('#') {
                if let Some(duration) = pending_duration.take() {
                    entries.push((duration, line.to_string()));
                }
            }
        }
        if entries.is_empty() {
            return None;
        }
        let target = entries
            .iter()
            .map(|(duration, _)| *duration)
            .fold(1.0_f64, f64::max)
            .ceil();
        let mut lines = vec![
            "#EXTM3U".to_string(),
            "#EXT-X-VERSION:7".to_string(),
            format!("#EXT-X-TARGETDURATION:{target:.0}"),
            "#EXT-X-MEDIA-SEQUENCE:0".to_string(),
            "#EXT-X-PLAYLIST-TYPE:VOD".to_string(),
            "#EXT-X-MAP:URI=\"init.mp4\"".to_string(),
        ];
        for (duration, name) in entries {
            lines.push(format!("#EXTINF:{duration:.3},"));
            lines.push(name);
        }
        lines.push("#EXT-X-ENDLIST".to_string());
        Some(lines.join("\n") + "\n")
    }
}

fn find_ffmpeg() -> Option<PathBuf> {
    let explicit = std::env::var_os("FLUX_FFMPEG")
        .or_else(|| std::env::var_os("FFMPEG_PATH"))
        .map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        candidates.push(path);
    }
    candidates.extend([
        PathBuf::from("ffmpeg"),
        PathBuf::from("/usr/bin/ffmpeg"),
        PathBuf::from("/usr/local/bin/ffmpeg"),
        PathBuf::from("/usr/trim/bin/ffmpeg"),
        PathBuf::from("/usr/trim/ffmpeg"),
        PathBuf::from("/opt/ffmpeg/bin/ffmpeg"),
    ]);
    candidates
        .into_iter()
        .find(|candidate| ffmpeg_supports_hls(candidate))
}

fn ffmpeg_supports_hls(candidate: &Path) -> bool {
    let output = Command::new(candidate)
        .args(["-hide_banner", "-h", "muxer=hls"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let Ok(output) = output else {
        return false;
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    text.contains("Muxer hls") || (text.contains("hls") && !text.contains("Unknown format"))
}

fn playlist_complete(dir: &Path) -> bool {
    let playlist = dir.join("preset.m3u8");
    let init = dir.join("init.mp4");
    if !usable_file(&init) || !usable_file(&playlist) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(playlist) else {
        return false;
    };
    if !text.contains("#EXT-X-ENDLIST") {
        return false;
    }
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .all(|line| usable_file(&dir.join(line.trim())))
}

fn usable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

fn directory_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
                .sum()
        })
        .unwrap_or(0)
}

fn actual_segment_count(dir: &Path) -> Option<usize> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_suffix(".m4s")
                .and_then(|value| value.parse::<usize>().ok())
        })
        .max()
        .map(|index| index + 1)
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(duration: f64, hls_time: f64) -> Session {
        let segment_count = ((duration / hls_time - 1e-9).ceil() as usize).max(1);
        Session {
            guid: "test-guid".to_string(),
            dir: std::env::temp_dir(),
            duration_s: duration,
            hls_time,
            segment_count,
            status: AtomicU8::new(STATUS_RUNNING),
            last_access: AtomicU64::new(0),
            child: Mutex::new(None),
        }
    }

    #[test]
    fn low_bitrate_lossy_sources_are_played_directly() {
        let mp3 = entry("mp3", 3_758_679, 266);
        assert!(!should_transcode(&mp3));

        let aac = entry("m4a", 8 * 1024 * 1024, 300);
        assert!(!should_transcode(&aac));

        let flac = entry("flac", 60 * 1024 * 1024, 300);
        assert!(should_transcode(&flac));

        let alac = entry("m4a", 30 * 1024 * 1024, 300);
        assert!(should_transcode(&alac));
    }

    fn entry(ext: &str, file_size: u64, duration_secs: u32) -> MusicIndexEntry {
        MusicIndexEntry::new(
            "song-key",
            crate::core::Quality::Standard,
            "qqmusic",
            "track-id",
            "title",
            "artist",
            "album",
            "/music/title.mp3",
            file_size,
            ext,
            duration_secs,
            "download",
        )
    }

    #[test]
    fn original_quality_requests_are_detected() {
        let payload = serde_json::json!({ "quality": "original" });
        assert!(requests_source_quality(&payload));
        let payload = serde_json::json!({ "quality": "无损" });
        assert!(requests_source_quality(&payload));
        let payload = serde_json::json!({ "bitrate": 192000 });
        assert!(!requests_source_quality(&payload));
        let payload = serde_json::json!({ "bitrate": 1411000 });
        assert!(requests_source_quality(&payload));
        let payload = serde_json::json!({ "bitrate": "320k" });
        assert!(!requests_source_quality(&payload));
    }

    #[test]
    fn running_playlist_uses_a_virtual_tail_segment() {
        let playlist = session(30.0, 10.0).playlist_text();
        assert_eq!(
            playlist
                .lines()
                .filter(|line| line.starts_with("#EXTINF:"))
                .count(),
            3
        );
        assert!(playlist.contains("tail-00002.m4s"));
        assert!(!playlist.lines().any(|line| line == "00002.m4s"));
        assert!(playlist.ends_with("#EXT-X-ENDLIST\n"));
    }

    #[test]
    fn running_playlist_rounds_up_segment_count() {
        let playlist = session(65.0, 10.0).playlist_text();
        assert_eq!(
            playlist
                .lines()
                .filter(|line| line.starts_with("#EXTINF:"))
                .count(),
            7
        );
        assert!(playlist.contains("tail-00006.m4s"));
    }

    #[test]
    fn finished_playlist_uses_the_actual_ffmpeg_segments() {
        let dir = std::env::temp_dir().join(format!(
            "flux-transcode-test-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("init.mp4"), b"init").unwrap();
        std::fs::write(dir.join("00000.m4s"), b"segment0").unwrap();
        std::fs::write(dir.join("00001.m4s"), b"segment1").unwrap();
        std::fs::write(
            dir.join("preset.m3u8"),
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:10.008,\n00000.m4s\n#EXTINF:5.000,\n00001.m4s\n#EXT-X-ENDLIST\n",
        )
        .unwrap();
        assert!(playlist_complete(&dir));
        let finished = Session {
            dir: dir.clone(),
            status: AtomicU8::new(STATUS_DONE),
            ..session(15.0, 10.0)
        };
        let playlist = finished.actual_playlist().unwrap();
        assert_eq!(
            playlist
                .lines()
                .filter(|line| line.starts_with("#EXTINF:"))
                .count(),
            2
        );
        assert!(playlist.contains("00001.m4s"));
        assert!(!playlist.contains("tail-"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn incomplete_cache_is_not_considered_complete() {
        let dir = std::env::temp_dir().join(format!(
            "flux-transcode-test-incomplete-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("init.mp4"), b"init").unwrap();
        std::fs::write(dir.join("preset.m3u8"), "#EXTM3U\n#EXTINF:10,\n00000.m4s\n").unwrap();
        assert!(!playlist_complete(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
