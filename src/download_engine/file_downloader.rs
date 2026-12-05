//! Streaming HTTP downloader with resume, throttling and cancellation.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::{
    header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE},
    Client, StatusCode,
};
use tokio::{fs, io::AsyncWriteExt, sync::Mutex, time::sleep};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, Result};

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
    let _ = response.headers().get(CONTENT_RANGE);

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
            chunk = response.chunk() => chunk?,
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

    if let Some(expected) = spec.expected_size {
        if spec.verify_size && downloaded != expected {
            return Err(AppError::provider(format!(
                "文件大小校验失败：期望 {expected} 字节，实际 {downloaded} 字节"
            )));
        }
    }
    if downloaded == 0 {
        return Err(AppError::provider("下载结果为空文件"));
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
            // Cross-device or Windows sharing violation: copy then remove.
            fs::copy(part, destination).await?;
            let _ = fs::remove_file(part).await;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn limiter_eventually_releases() {
        let limiter = SpeedLimiter::new(10_000);
        let start = Instant::now();
        limiter.acquire(1_000).await;
        assert!(start.elapsed() < Duration::from_secs(1));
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
}
