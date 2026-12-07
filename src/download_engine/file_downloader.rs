//! Streaming HTTP downloader with resume, throttling and cancellation.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use reqwest::{
    header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE},
    Client, StatusCode,
};
use tokio::{fs, io::AsyncWriteExt, sync::Mutex, task::JoinHandle, time::sleep};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, Result};

/// A song is split into at most four range requests. Small files stay on the
/// single-stream path to avoid connection and merge overhead.
const MAX_SEGMENTS: u64 = 4;
const MIN_SEGMENT_BYTES: u64 = 1024 * 1024;
/// 连接不再有总时长限制，用“多久没收到数据”判断是否卡死。
const STALL_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy)]
struct Segment {
    index: u64,
    start: u64,
    end: u64,
}

impl Segment {
    fn len(self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }
}

struct SegmentRuntime {
    total: u64,
    downloaded: Arc<AtomicU64>,
    task_limiter: Option<Arc<SpeedLimiter>>,
}

#[derive(Debug, Clone, Default)]
pub struct ProgressSnapshot {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub percent: f32,
}

pub type ProgressFn = Arc<dyn Fn(ProgressSnapshot) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct DownloadSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub destination: PathBuf,
    pub part_path: PathBuf,
    pub expected_size: Option<u64>,
    pub max_speed_bps: u64,
    pub global_limiter: Option<Arc<SpeedLimiter>>,
    pub verify_size: bool,
    pub overwrite: bool,
}

impl DownloadSpec {
    pub fn new(url: impl Into<String>, destination: PathBuf, part_path: PathBuf) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            destination,
            part_path,
            expected_size: None,
            max_speed_bps: 0,
            global_limiter: None,
            verify_size: true,
            overwrite: false,
        }
    }

    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    pub fn with_expected_size(mut self, size: Option<u64>) -> Self {
        self.expected_size = size;
        self
    }

    pub fn with_speed_limit(mut self, bytes_per_second: u64) -> Self {
        self.max_speed_bps = bytes_per_second;
        self
    }

    pub fn with_global_limiter(mut self, limiter: Option<Arc<SpeedLimiter>>) -> Self {
        self.global_limiter = limiter;
        self
    }
}

#[derive(Debug, Clone)]
pub struct DownloadOutcome {
    pub path: PathBuf,
    pub size: u64,
    pub resumed_from: u64,
    pub skipped: bool,
}

/// Token-bucket limiter shared by all tasks when a global limit is configured.
#[derive(Debug)]
pub struct SpeedLimiter {
    rate: u64,
    state: Mutex<BucketState>,
}

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last: Instant,
}

impl SpeedLimiter {
    pub fn new(bytes_per_second: u64) -> Self {
        let rate = bytes_per_second.max(1);
        Self {
            rate,
            state: Mutex::new(BucketState {
                tokens: rate as f64,
                last: Instant::now(),
            }),
        }
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    pub async fn acquire(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        loop {
            let wait = {
                let mut state = self.state.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(state.last).as_secs_f64();
                state.tokens = (state.tokens + elapsed * self.rate as f64).min(self.rate as f64);
                state.last = now;
                if state.tokens >= bytes as f64 {
                    state.tokens -= bytes as f64;
                    return;
                }
                let missing = bytes as f64 - state.tokens;
                Duration::from_secs_f64(missing / self.rate as f64)
            };
            sleep(wait).await;
        }
    }
}

/// Downloads a file into `part_path` and atomically renames it on success.
pub async fn download(
    client: &Client,
    spec: &DownloadSpec,
    cancel: &CancellationToken,
    progress: Option<ProgressFn>,
) -> Result<DownloadOutcome> {
    if spec.destination.exists() && !spec.overwrite {
        let size = fs::metadata(&spec.destination).await?.len();
        return Ok(DownloadOutcome {
            path: spec.destination.clone(),
            size,
            resumed_from: size,
            skipped: true,
        });
    }
    if let Some(parent) = spec.destination.parent() {
        fs::create_dir_all(parent).await?;
    }
    if let Some(parent) = spec.part_path.parent() {
        fs::create_dir_all(parent).await?;
    }

    let existing = match fs::metadata(&spec.part_path).await {
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };
    if spec.verify_size {
        if let (Some(expected), true) = (spec.expected_size, existing > 0) {
            if existing == expected {
                finalize(&spec.part_path, &spec.destination, spec.overwrite).await?;
                return Ok(DownloadOutcome {
                    path: spec.destination.clone(),
                    size: existing,
                    resumed_from: existing,
                    skipped: false,
                });
            }
        }
    }

    // Multi-connection range download is used for fresh downloads only. If a
    // legacy `.part` file exists, keep the proven single-stream resume path so
    // an interrupted older download can still finish without losing bytes.
    if existing == 0 {
        if let Some(outcome) =
            try_segmented_download(client, spec, cancel, progress.clone()).await?
        {
            return Ok(outcome);
        }
    }

    let mut request = client.get(&spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name, value);
    }
    if existing > 0 {
        request = request.header(RANGE, format!("bytes={existing}-"));
    }

    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        response = request.send() => response?,
    };
    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE && spec.expected_size == Some(existing) {
        finalize(&spec.part_path, &spec.destination, spec.overwrite).await?;
        return Ok(DownloadOutcome {
            path: spec.destination.clone(),
            size: existing,
            resumed_from: existing,
            skipped: false,
        });
    }
    if !status.is_success() {
        return Err(AppError::provider(format!(
            "下载失败：HTTP {}",
            status.as_u16()
        )));
    }

    let resumed = status == StatusCode::PARTIAL_CONTENT && existing > 0;
    let mut downloaded = if resumed { existing } else { 0 };
    let content_length = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let total = if resumed {
        content_length
            .map(|length| length + existing)
            .or(spec.expected_size)
    } else {
        content_length.or(spec.expected_size)
    };
    if resumed {
        let content_range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range);
        if let Some((start, _, _)) = content_range {
            if start != existing {
                return Err(AppError::provider(format!(
                    "断点续传范围不匹配：请求从 {existing} 开始，服务器返回从 {start} 开始"
                )));
            }
        }
    }

    let mut file = if resumed {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&spec.part_path)
            .await?
    } else {
        fs::File::create(&spec.part_path).await?
    };

    let task_limiter = if spec.max_speed_bps > 0 {
        Some(SpeedLimiter::new(spec.max_speed_bps))
    } else {
        None
    };

    let started = Instant::now();
    let mut window_start = started;
    let mut window_bytes = 0u64;
    let mut last_report = Instant::now() - Duration::from_secs(1);
    let mut response = response;

    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = file.flush().await;
                return Err(AppError::Cancelled);
            }
            chunk = tokio::time::timeout(STALL_TIMEOUT, response.chunk()) => match chunk {
                Ok(chunk) => chunk?,
                Err(_) => {
                    let _ = file.flush().await;
                    return Err(AppError::provider(format!(
                        "下载停滞：{} 秒没有收到数据",
                        STALL_TIMEOUT.as_secs()
                    )));
                }
            },
        };
        let Some(chunk) = chunk else { break };
        if chunk.is_empty() {
            continue;
        }
        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        window_bytes += chunk.len() as u64;

        if let Some(limiter) = &spec.global_limiter {
            limiter.acquire(chunk.len() as u64).await;
        }
        if let Some(limiter) = &task_limiter {
            limiter.acquire(chunk.len() as u64).await;
        }

        if last_report.elapsed() >= Duration::from_millis(400) {
            let elapsed = window_start.elapsed().as_secs_f64().max(0.001);
            let speed = (window_bytes as f64 / elapsed) as u64;
            if let Some(progress) = &progress {
                progress(ProgressSnapshot {
                    downloaded,
                    total,
                    speed_bps: speed,
                    percent: total
                        .map(|total| (downloaded as f32 / total.max(1) as f32 * 100.0).min(100.0))
                        .unwrap_or(0.0),
                });
            }
            window_start = Instant::now();
            window_bytes = 0;
            last_report = Instant::now();
        }
    }

    file.flush().await?;
    drop(file);

    if spec.verify_size {
        if let Some(total) = total {
            if downloaded != total {
                return Err(AppError::provider(format!(
                    "文件大小校验失败：期望 {total} 字节，实际 {downloaded} 字节"
                )));
            }
        } else if let Some(expected) = spec.expected_size {
            if downloaded != expected {
                return Err(AppError::provider(format!(
                    "文件大小校验失败：期望 {expected} 字节，实际 {downloaded} 字节"
                )));
            }
        }
    }
    if downloaded == 0 {
        return Err(AppError::provider("下载结果为空文件"));
    }
    let part_size = fs::metadata(&spec.part_path).await?.len();
    if part_size != downloaded {
        return Err(AppError::provider(format!(
            "临时文件大小校验失败：期望 {downloaded} 字节，实际 {part_size} 字节"
        )));
    }

    if let Some(progress) = &progress {
        progress(ProgressSnapshot {
            downloaded,
            total: total.or(Some(downloaded)),
            speed_bps: 0,
            percent: 100.0,
        });
    }

    finalize(&spec.part_path, &spec.destination, spec.overwrite).await?;
    Ok(DownloadOutcome {
        path: spec.destination.clone(),
        size: downloaded,
        resumed_from: if resumed { existing } else { 0 },
        skipped: false,
    })
}

/// Downloads a fresh file through several HTTP Range requests when the
/// upstream supports byte ranges. Returns `None` to let the caller fall back
/// to the normal single-stream downloader.
async fn try_segmented_download(
    client: &Client,
    spec: &DownloadSpec,
    cancel: &CancellationToken,
    progress: Option<ProgressFn>,
) -> Result<Option<DownloadOutcome>> {
    let Some(total) = probe_total(client, spec, cancel).await? else {
        return Ok(None);
    };
    let count = total.div_ceil(MIN_SEGMENT_BYTES).clamp(1, MAX_SEGMENTS);
    if count < 2 {
        return Ok(None);
    }
    let chunk = total.div_ceil(count);
    let segments: Vec<Segment> = (0..count)
        .filter_map(|index| {
            let start = index * chunk;
            if start >= total {
                return None;
            }
            let end = ((index + 1) * chunk).min(total) - 1;
            Some(Segment { index, start, end })
        })
        .collect();
    if segments.len() < 2 {
        return Ok(None);
    }

    let dir = segment_dir(&spec.part_path);
    fs::create_dir_all(&dir).await?;
    let downloaded = Arc::new(AtomicU64::new(0));
    let mut resumed_from = 0u64;
    for segment in &segments {
        let path = segment_path(&dir, segment.index);
        let existing = match fs::metadata(&path).await {
            Ok(meta) => meta.len(),
            Err(_) => 0,
        };
        let existing = if existing > segment.len() {
            let _ = fs::remove_file(&path).await;
            0
        } else {
            existing
        };
        downloaded.fetch_add(existing, Ordering::Relaxed);
        resumed_from += existing;
    }

    let progress_task =
        spawn_segment_progress(progress.clone(), downloaded.clone(), total).map(AbortOnDrop);
    let runtime = SegmentRuntime {
        total,
        downloaded,
        task_limiter: (spec.max_speed_bps > 0)
            .then(|| Arc::new(SpeedLimiter::new(spec.max_speed_bps))),
    };
    let child = CancellationToken::new();
    let futures = segments
        .iter()
        .map(|segment| download_segment(client, spec, *segment, &dir, &child, &runtime));
    let results = join_all(futures).await;
    if let Some(task) = progress_task {
        task.0.abort();
    }

    let mut unsupported = false;
    let mut first_error = None;
    for result in results {
        match result {
            Ok(()) => {}
            Err(AppError::Unsupported(_)) => unsupported = true,
            Err(error) if first_error.is_none() => first_error = Some(error),
            Err(_) => {}
        }
    }
    if unsupported {
        let _ = fs::remove_dir_all(&dir).await;
        return Ok(None);
    }
    if let Some(error) = first_error {
        return Err(error);
    }

    if let Err(error) = merge_segments(&segments, &dir, &spec.part_path, total).await {
        let _ = fs::remove_file(&spec.part_path).await;
        return Err(error);
    }
    let _ = fs::remove_dir_all(&dir).await;

    if spec.verify_size {
        if let Some(expected) = spec.expected_size {
            if expected != total {
                let _ = fs::remove_file(&spec.part_path).await;
                return Err(AppError::provider(format!(
                    "文件大小校验失败：期望 {expected} 字节，实际 {total} 字节"
                )));
            }
        }
    }

    if let Some(callback) = progress.as_ref() {
        callback(ProgressSnapshot {
            downloaded: total,
            total: Some(total),
            speed_bps: 0,
            percent: 100.0,
        });
    }
    finalize(&spec.part_path, &spec.destination, spec.overwrite).await?;
    Ok(Some(DownloadOutcome {
        path: spec.destination.clone(),
        size: total,
        resumed_from,
        skipped: false,
    }))
}

async fn probe_total(
    client: &Client,
    spec: &DownloadSpec,
    cancel: &CancellationToken,
) -> Result<Option<u64>> {
    let mut request = client.get(&spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name, value);
    }
    request = request.header(RANGE, "bytes=0-0");
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        response = request.send() => match response {
            Ok(response) => response,
            Err(_) => return Ok(None),
        },
    };
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Ok(None);
    }
    let total = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range)
        .and_then(|(_, _, total)| total);
    Ok(total.filter(|total| *total > 0))
}

fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let value = value.trim().strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim().parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((start, end, total))
}

/// Drops a partial file and its segmented-download directory. Used when a
/// timeout or a different source makes resuming unsafe.
pub async fn discard_partial(part: &Path) {
    let _ = fs::remove_file(part).await;
    let _ = fs::remove_dir_all(segment_dir(part)).await;
}

fn segment_dir(part: &Path) -> PathBuf {
    let name = part
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.part".to_string());
    part.with_file_name(format!("{name}.segments"))
}

fn segment_path(dir: &Path, index: u64) -> PathBuf {
    dir.join(format!("seg-{index:03}"))
}

async fn download_segment(
    client: &Client,
    spec: &DownloadSpec,
    segment: Segment,
    dir: &Path,
    cancel: &CancellationToken,
    runtime: &SegmentRuntime,
) -> Result<()> {
    let expected = segment.len();
    let path = segment_path(dir, segment.index);
    let existing = match fs::metadata(&path).await {
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };
    let existing = if existing > expected {
        let _ = fs::remove_file(&path).await;
        0
    } else {
        existing
    };
    if existing == expected {
        return Ok(());
    }

    let requested_start = segment.start + existing;
    let mut request = client.get(&spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name, value);
    }
    request = request.header(RANGE, format!("bytes={requested_start}-{}", segment.end));
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        response = request.send() => response?,
    };
    let status = response.status();
    if status == StatusCode::PARTIAL_CONTENT {
        let parsed = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range);
        let Some((start, end, response_total)) = parsed else {
            return Err(AppError::provider("分片响应缺少有效的 Content-Range"));
        };
        if start != requested_start || end != segment.end {
            return Err(AppError::provider(format!(
                "分片范围不匹配：请求 {requested_start}-{}，返回 {start}-{end}",
                segment.end
            )));
        }
        if response_total.is_some_and(|value| value != runtime.total) {
            return Err(AppError::provider("分片响应中的文件总大小不一致"));
        }
    } else if status == StatusCode::OK {
        // The upstream ignored Range. The caller will restart through the
        // single-stream path and clean up the partial segments.
        return Err(AppError::Unsupported(
            "服务器不支持分片 Range 下载".to_string(),
        ));
    } else {
        return Err(AppError::provider(format!(
            "分片下载失败：HTTP {}",
            status.as_u16()
        )));
    }

    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await?;
    let mut response = response;
    let mut written = existing;
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = file.flush().await;
                return Err(AppError::Cancelled);
            }
            chunk = tokio::time::timeout(STALL_TIMEOUT, response.chunk()) => match chunk {
                Ok(chunk) => chunk?,
                Err(_) => {
                    let _ = file.flush().await;
                    return Err(AppError::provider(format!(
                        "下载停滞：{} 秒没有收到数据",
                        STALL_TIMEOUT.as_secs()
                    )));
                }
            },
        };
        let Some(chunk) = chunk else { break };
        if chunk.is_empty() {
            continue;
        }
        file.write_all(&chunk).await?;
        written += chunk.len() as u64;
        runtime
            .downloaded
            .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        if let Some(limiter) = &spec.global_limiter {
            limiter.acquire(chunk.len() as u64).await;
        }
        if let Some(limiter) = &runtime.task_limiter {
            limiter.acquire(chunk.len() as u64).await;
        }
    }
    file.flush().await?;
    drop(file);

    let actual = fs::metadata(&path).await?.len();
    if actual != expected {
        return Err(AppError::provider(format!(
            "分片大小校验失败：分片 {} 期望 {expected} 字节，实际 {actual} 字节",
            segment.index
        )));
    }
    if written != expected {
        return Err(AppError::provider(format!(
            "分片写入不完整：分片 {} 期望 {expected} 字节，写入 {written} 字节",
            segment.index
        )));
    }
    Ok(())
}

async fn merge_segments(segments: &[Segment], dir: &Path, part: &Path, total: u64) -> Result<u64> {
    let mut output = fs::File::create(part).await?;
    let mut merged = 0u64;
    for segment in segments {
        let mut input = fs::File::open(segment_path(dir, segment.index)).await?;
        let copied = tokio::io::copy(&mut input, &mut output).await?;
        if copied != segment.len() {
            return Err(AppError::provider(format!(
                "合并分片失败：分片 {} 期望 {} 字节，实际 {copied} 字节",
                segment.index,
                segment.len()
            )));
        }
        merged += copied;
    }
    output.flush().await?;
    if merged != total {
        return Err(AppError::provider(format!(
            "合并分片大小校验失败：期望 {total} 字节，实际 {merged} 字节"
        )));
    }
    Ok(merged)
}

/// Aborts the progress reporter when the enclosing download future is dropped
/// (for example by the ten-minute timeout in the task scheduler).
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn spawn_segment_progress(
    progress: Option<ProgressFn>,
    downloaded: Arc<AtomicU64>,
    total: u64,
) -> Option<JoinHandle<()>> {
    let progress = progress?;
    Some(tokio::spawn(async move {
        let mut last_report = Instant::now();
        let mut last_bytes = downloaded.load(Ordering::Relaxed);
        loop {
            sleep(Duration::from_millis(300)).await;
            let bytes = downloaded.load(Ordering::Relaxed);
            let elapsed = last_report.elapsed().as_secs_f64().max(0.001);
            let speed = ((bytes.saturating_sub(last_bytes)) as f64 / elapsed) as u64;
            progress(ProgressSnapshot {
                downloaded: bytes.min(total),
                total: Some(total),
                speed_bps: speed,
                percent: (bytes as f32 / total.max(1) as f32 * 100.0).min(100.0),
            });
            if bytes >= total {
                break;
            }
            last_report = Instant::now();
            last_bytes = bytes;
        }
    }))
}

async fn finalize(part: &PathBuf, destination: &PathBuf, overwrite: bool) -> Result<()> {
    if destination.exists() {
        if !overwrite {
            let _ = fs::remove_file(part).await;
            return Ok(());
        }
        let _ = fs::remove_file(destination).await;
    }
    match fs::rename(part, destination).await {
        Ok(()) => Ok(()),
        Err(_) => {
            // Cross-device or remote mount without rename support: copy with
            // sequential read/write instead of std::fs::copy. On FUSE mounts
            // std::fs::copy may use copy_file_range and fail with ESPIPE
            // ("Illegal seek").
            stream_copy(part, destination).await?;
            let _ = fs::remove_file(part).await;
            Ok(())
        }
    }
}

async fn stream_copy(source: &PathBuf, destination: &PathBuf) -> Result<u64> {
    let mut input = fs::File::open(source).await?;
    let mut output = fs::File::create(destination).await?;
    let copied = tokio::io::copy(&mut input, &mut output).await?;
    output.flush().await?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::AsyncReadExt;

    async fn spawn_range_server(
        body: Vec<u8>,
        honor_range: bool,
    ) -> (String, Arc<StdMutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ranges = Arc::new(StdMutex::new(Vec::new()));
        let ranges_for_server = ranges.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                let ranges = ranges_for_server.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let range = request
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|line| line.split_once(':'))
                        .map(|(_, value)| value.trim().to_string());
                    ranges
                        .lock()
                        .unwrap()
                        .push(range.clone().unwrap_or_default());

                    let (status, content_range, payload) = match range {
                        Some(value) if honor_range => {
                            let spec = value.strip_prefix("bytes=").unwrap_or(&value);
                            let (start, end) = spec.split_once('-').unwrap_or(("0", ""));
                            let start = start.parse::<usize>().unwrap_or(0);
                            let end = end
                                .parse::<usize>()
                                .unwrap_or_else(|_| body.len().saturating_sub(1))
                                .min(body.len().saturating_sub(1));
                            if start >= body.len() {
                                (416, None, Vec::new())
                            } else {
                                (
                                    206,
                                    Some(format!("bytes {start}-{end}/{}", body.len())),
                                    body[start..=end].to_vec(),
                                )
                            }
                        }
                        _ => (200, None, body.clone()),
                    };
                    let mut header = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nContent-Type: audio/mpeg\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
                        payload.len()
                    );
                    if let Some(range) = content_range {
                        header.push_str(&format!("Content-Range: {range}\r\n"));
                    }
                    header.push_str("\r\n");
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&payload).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), ranges)
    }

    #[tokio::test]
    async fn slow_download_outlives_the_old_short_request_timeout() {
        // 32 字节、每 520ms 一个：总耗时约 16.6 秒，刚好超过旧的 15 秒
        // 整体请求超时。下载客户端必须只看“多久没数据”，而不是总时长。
        let body: Vec<u8> = (0..32).map(|index| (index % 251) as u8).collect();
        let base = spawn_trickle_server(body.clone(), Duration::from_millis(520)).await;
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("slow.mp3");
        let spec = DownloadSpec::new(
            format!("{base}/slow.mp3"),
            destination.clone(),
            dir.path().join(".slow.mp3.part"),
        )
        .with_expected_size(Some(body.len() as u64));
        let client =
            crate::app::build_download_client(&crate::config::NetworkConfig::default()).unwrap();
        let outcome = download(&client, &spec, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(outcome.size, body.len() as u64);
        assert_eq!(std::fs::read(&destination).unwrap(), body);
    }

    async fn spawn_trickle_server(body: Vec<u8>, interval: Duration) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: audio/mpeg\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if socket.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    for byte in &body {
                        if socket.write_all(&[*byte]).await.is_err() {
                            return;
                        }
                        sleep(interval).await;
                    }
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn limiter_eventually_releases() {
        let limiter = SpeedLimiter::new(10_000);
        let start = Instant::now();
        limiter.acquire(1_000).await;
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn downloads_in_parallel_segments() {
        let body: Vec<u8> = (0..5 * 1024 * 1024 + 123)
            .map(|index| (index % 251) as u8)
            .collect();
        let (base, ranges) = spawn_range_server(body.clone(), true).await;
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("song.flac");
        let spec = DownloadSpec::new(
            format!("{base}/song.flac"),
            destination.clone(),
            dir.path().join(".song.flac.part"),
        )
        .with_expected_size(Some(body.len() as u64));
        let outcome = download(&Client::new(), &spec, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), body);
        assert_eq!(outcome.size, body.len() as u64);
        assert_eq!(outcome.resumed_from, 0);
        let requests = ranges.lock().unwrap().clone();
        assert!(
            requests
                .iter()
                .filter(|value| value.starts_with("bytes="))
                .count()
                >= 5,
            "expected a probe plus four range segments: {requests:?}"
        );
        assert!(!segment_dir(&spec.part_path).exists());
    }

    #[tokio::test]
    async fn falls_back_to_single_stream_when_range_is_ignored() {
        let body: Vec<u8> = (0..2 * 1024 * 1024)
            .map(|index| (index % 239) as u8)
            .collect();
        let (base, ranges) = spawn_range_server(body.clone(), false).await;
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("song.mp3");
        let spec = DownloadSpec::new(
            format!("{base}/song.mp3"),
            destination.clone(),
            dir.path().join(".song.mp3.part"),
        )
        .with_expected_size(Some(body.len() as u64));
        let outcome = download(&Client::new(), &spec, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), body);
        assert_eq!(outcome.size, body.len() as u64);
        assert!(!ranges.lock().unwrap().is_empty());
        assert!(!segment_dir(&spec.part_path).exists());
    }

    #[tokio::test]
    async fn resumes_a_legacy_part_file() {
        let body: Vec<u8> = (0..1024 * 1024).map(|index| (index % 233) as u8).collect();
        let (base, ranges) = spawn_range_server(body.clone(), true).await;
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("song.mp3");
        let part = dir.path().join(".song.mp3.part");
        std::fs::write(&part, &body[..1234]).unwrap();
        let spec = DownloadSpec::new(format!("{base}/song.mp3"), destination.clone(), part)
            .with_expected_size(Some(body.len() as u64));
        let outcome = download(&Client::new(), &spec, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(outcome.resumed_from, 1234);
        assert_eq!(std::fs::read(&destination).unwrap(), body);
        assert!(ranges
            .lock()
            .unwrap()
            .iter()
            .any(|value| value.starts_with("bytes=1234-")));
    }

    #[tokio::test]
    async fn skipped_when_destination_exists() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("a.mp3");
        std::fs::write(&destination, b"hello").unwrap();
        let spec = DownloadSpec::new(
            "https://example.com/a.mp3",
            destination.clone(),
            dir.path().join(".a.mp3.part"),
        );
        let client = Client::new();
        let outcome = download(&client, &spec, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert!(outcome.skipped);
        assert_eq!(outcome.size, 5);
    }

    #[tokio::test]
    async fn discarding_partial_removes_part_and_segments_only() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(".song.mp3.part");
        let segments = segment_dir(&part);
        let published = dir.path().join("song.mp3");
        std::fs::create_dir_all(&segments).unwrap();
        std::fs::write(&part, b"partial").unwrap();
        std::fs::write(segments.join("seg-000"), b"segment").unwrap();
        std::fs::write(&published, b"published").unwrap();

        discard_partial(&part).await;

        assert!(!part.exists());
        assert!(!segments.exists());
        assert_eq!(std::fs::read(&published).unwrap(), b"published");
    }
}
