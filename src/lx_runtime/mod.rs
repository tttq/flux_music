//! LX Music compatible source runtime.
//!
//! A source is a JavaScript file written against the LX Music 2.0 plugin API.
//! It is executed inside a QuickJS sandbox with a minimal host shim that
//! implements `lx.request`, `lx.utils` and the `inited` / `request` events.

pub mod event_bus;
pub mod http;
pub mod lx_global;
pub mod normalize;
pub mod quality_mapping;
pub mod sandbox;
pub mod source_script;

use std::{sync::Arc, time::Instant};

pub use event_bus::{LxAction, LxInitInfo, LxRequestPayload};
pub use sandbox::{LxRuntime, LxSandboxConfig, ScriptRuntimeInfo};
pub use source_script::{prepare_script, PreparedScript};

use serde_json::{json, Value};

use crate::{
    core::{source::SourceKind, HealthReport, LyricInfo, Quality, StreamInfo, Track},
    error::{AppError, Result},
};

/// A runnable LX source bound to an initialized script.
#[derive(Clone)]
pub struct LxMusicSource {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    pub script: Arc<String>,
    pub info: ScriptRuntimeInfo,
    pub runtime: Arc<LxRuntime>,
    pub source_key: String,
    pub supported_qualities: Vec<Quality>,
    /// LX actions advertised by this source key (`musicSearch`, `musicUrl`, ...).
    pub actions: Vec<String>,
}

impl std::fmt::Debug for LxMusicSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LxMusicSource")
            .field("id", &self.id)
            .field("source_key", &self.source_key)
            .finish()
    }
}

impl LxMusicSource {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        script: impl Into<String>,
        info: ScriptRuntimeInfo,
        runtime: Arc<LxRuntime>,
        source_key: impl Into<String>,
        supported_qualities: Vec<Quality>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind: SourceKind::Repo,
            script: Arc::new(script.into()),
            info,
            runtime,
            source_key: source_key.into(),
            supported_qualities,
            actions: Vec::new(),
        }
    }

    pub fn with_actions(mut self, actions: Vec<String>) -> Self {
        self.actions = actions;
        self
    }

    /// Whether this source key advertises search support. Scripts that omit
    /// `actions` are treated optimistically so older sources keep working.
    pub fn supports_search(&self) -> bool {
        self.actions.is_empty()
            || self
                .actions
                .iter()
                .any(|action| action.eq_ignore_ascii_case("musicSearch") || action == "search")
    }

    pub fn supports_music_url(&self) -> bool {
        self.actions.is_empty()
            || self
                .actions
                .iter()
                .any(|action| action.eq_ignore_ascii_case("musicUrl"))
    }

    pub fn with_kind(mut self, kind: SourceKind) -> Self {
        self.kind = kind;
        self
    }

    pub async fn init(&self) -> Result<LxInitInfo> {
        self.runtime.init_script(&self.script, &self.info).await
    }

    fn music_info(&self, track: &Track) -> Value {
        let mut object = track.raw.clone().unwrap_or_else(|| json!({}));
        if let Some(map) = object.as_object_mut() {
            map.insert("songmid".to_string(), json!(track.id));
            map.insert("id".to_string(), json!(track.id));
            map.insert("name".to_string(), json!(track.title));
            map.insert("title".to_string(), json!(track.title));
            map.insert("singer".to_string(), json!(track.artist));
            map.insert("artist".to_string(), json!(track.artist));
            map.insert("albumName".to_string(), json!(track.album));
            map.insert("album".to_string(), json!(track.album));
            map.insert("interval".to_string(), json!(track.duration_secs));
            map.insert("source".to_string(), json!(self.source_key));
        } else {
            object = json!({
                "songmid": track.id,
                "id": track.id,
                "name": track.title,
                "singer": track.artist,
                "albumName": track.album,
                "interval": track.duration_secs,
                "source": self.source_key,
            });
        }
        object
    }

    pub async fn search(&self, keyword: &str, page: u32, limit: u32) -> Result<Vec<Track>> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("搜索关键词不能为空"));
        }
        let payload = json!({
            "keyword": keyword,
            "page": page.max(1),
            "limit": limit.clamp(1, 100),
        });
        let mut last_error = None;
        // The official LX Music action is `musicSearch`; a number of older
        // community scripts only handle `search`, so keep both shapes.
        for action in [LxAction::Search, LxAction::SearchLegacy] {
            match self
                .runtime
                .request(
                    &self.script,
                    &self.info,
                    &self.source_key,
                    action,
                    payload.clone(),
                )
                .await
            {
                Ok(value) => {
                    let tracks = normalize::normalize_search(
                        &value,
                        &self.source_key,
                        &self.supported_qualities,
                    );
                    if !tracks.is_empty() {
                        return Ok(tracks);
                    }
                }
                Err(error) => last_error = Some(error),
            }
        }
        if let Some(error) = last_error {
            Err(AppError::provider(format!(
                "音源 {} 搜索失败：{}",
                self.name,
                error.user_message()
            )))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn get_music_url(&self, track: &Track, quality: Quality) -> Result<StreamInfo> {
        let payload = json!({
            "type": quality.lx_id(),
            "musicInfo": self.music_info(track),
        });
        let value = self
            .runtime
            .request(
                &self.script,
                &self.info,
                &self.source_key,
                LxAction::MusicUrl,
                payload,
            )
            .await?;
        normalize::normalize_stream(&value, quality, &self.source_key)
            .ok_or_else(|| AppError::provider(format!("音源 {} 未返回可用的播放地址", self.name)))
    }

    pub async fn get_lyric(&self, track: &Track) -> Result<LyricInfo> {
        let payload = json!({ "musicInfo": self.music_info(track) });
        let value = self
            .runtime
            .request(
                &self.script,
                &self.info,
                &self.source_key,
                LxAction::Lyric,
                payload,
            )
            .await?;
        Ok(normalize::normalize_lyric(&value))
    }

    pub async fn get_pic(&self, track: &Track) -> Result<Option<String>> {
        let payload = json!({ "musicInfo": self.music_info(track) });
        let value = self
            .runtime
            .request(
                &self.script,
                &self.info,
                &self.source_key,
                LxAction::Pic,
                payload,
            )
            .await?;
        Ok(normalize::normalize_pic(&value))
    }

    /// Runs the documented health test: init, three keyword searches, then
    /// 320k and lossless URL checks on up to three sample tracks.
    pub async fn health_check(
        &self,
        per_call_timeout: std::time::Duration,
        min_results: usize,
        keywords: &[&str],
    ) -> HealthReport {
        self.health_check_with_progress(per_call_timeout, min_results, keywords, 3, |_, _| {})
            .await
    }

    /// Manual tests use the same checks with a configurable sample budget and
    /// report progress to the caller.
    pub async fn health_check_with_progress<F>(
        &self,
        per_call_timeout: std::time::Duration,
        min_results: usize,
        keywords: &[&str],
        max_samples: usize,
        progress: F,
    ) -> HealthReport
    where
        F: Fn(u8, &str),
    {
        let started = Instant::now();
        progress(4, "初始化音源脚本");
        let init = match tokio::time::timeout(per_call_timeout, self.init()).await {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                return HealthReport::failed(
                    &self.id,
                    error.user_message(),
                    started.elapsed().as_millis() as u64,
                );
            }
            Err(_) => {
                return HealthReport::failed(
                    &self.id,
                    "脚本初始化超时",
                    started.elapsed().as_millis() as u64,
                );
            }
        };
        self.health_check_after_init(
            init,
            per_call_timeout,
            min_results,
            keywords,
            max_samples,
            &progress,
        )
        .await
    }

    /// Same checks as [`Self::health_check_with_progress`] but reuses an
    /// initialization already performed by the caller. This avoids executing a
    /// large LX script twice during a manual test.
    pub async fn health_check_from_init<F>(
        &self,
        init: LxInitInfo,
        per_call_timeout: std::time::Duration,
        min_results: usize,
        keywords: &[&str],
        max_samples: usize,
        progress: F,
    ) -> HealthReport
    where
        F: Fn(u8, &str),
    {
        self.health_check_after_init(
            init,
            per_call_timeout,
            min_results,
            keywords,
            max_samples,
            &progress,
        )
        .await
    }

    /// Verifies URL resolution against one explicitly selected song. Standard
    /// LX scripts only implement `musicUrl` and cannot search, so the caller
    /// supplies a catalog track and this check does not require `musicSearch`.
    pub async fn health_check_track_from_init<F>(
        &self,
        init: LxInitInfo,
        per_call_timeout: std::time::Duration,
        track: &Track,
        progress: F,
    ) -> HealthReport
    where
        F: Fn(u8, &str),
    {
        use crate::core::HealthDimension;

        if !init.status {
            let message = if init.message.is_empty() {
                "脚本返回 status=false".to_string()
            } else {
                init.message.clone()
            };
            return HealthReport::failed(&self.id, message, 0);
        }
        progress(
            22,
            &format!("使用《{}》检查 {} 播放地址", track.title, self.source_key),
        );

        let mut dimensions = vec![
            HealthDimension {
                name: "脚本初始化".to_string(),
                weight: 0.0,
                score: 100.0,
                passed: true,
                detail: "脚本成功触发 inited".to_string(),
            },
            HealthDimension {
                name: "歌曲搜索".to_string(),
                weight: 0.15,
                score: 100.0,
                passed: true,
                detail: format!(
                    "已选定测试歌曲：{} - {}（{}）",
                    track.title,
                    track.artist,
                    track.platform.label()
                ),
            },
        ];

        let checks = [
            (
                Quality::High,
                "320k 链接",
                0.35,
                self.supported_qualities.contains(&Quality::High),
            ),
            (
                Quality::Lossless,
                "无损链接",
                0.35,
                self.supported_qualities.contains(&Quality::Lossless),
            ),
        ];
        let mut latencies = Vec::new();
        let mut url_320_rate = 1.0;
        let mut url_lossless_rate = 1.0;
        let mut any_supported_passed = false;
        let mut attempted = 0usize;
        for (index, (quality, label, weight, supported)) in checks.into_iter().enumerate() {
            if !supported {
                dimensions.push(HealthDimension {
                    name: label.to_string(),
                    weight,
                    score: 100.0,
                    passed: true,
                    detail: format!("该音源未声明 {}，已跳过", quality.label()),
                });
                continue;
            }
            attempted += 1;
            progress(
                45 + index as u8 * 22,
                &format!("检查 {} 播放地址", quality.short_label()),
            );
            let begin = Instant::now();
            let result =
                tokio::time::timeout(per_call_timeout, self.get_music_url(track, quality)).await;
            latencies.push(begin.elapsed().as_millis() as u64);
            let (passed, detail) = match result {
                Ok(Ok(_)) => (true, "成功返回可播放地址".to_string()),
                Ok(Err(error)) => (false, format!("解析失败：{}", error.user_message())),
                Err(_) => (false, "解析超时".to_string()),
            };
            if passed {
                any_supported_passed = true;
            } else if quality == Quality::High {
                url_320_rate = 0.0;
            } else {
                url_lossless_rate = 0.0;
            }
            dimensions.push(HealthDimension {
                name: label.to_string(),
                weight,
                score: if passed { 100.0 } else { 0.0 },
                passed,
                detail,
            });
        }

        let avg_latency = if latencies.is_empty() {
            0
        } else {
            latencies.iter().sum::<u64>() / latencies.len() as u64
        };
        let latency_score = if avg_latency < 3_000 {
            100.0
        } else if avg_latency < 8_000 {
            70.0
        } else if avg_latency < 15_000 {
            30.0
        } else {
            0.0
        };
        dimensions.push(HealthDimension {
            name: "响应耗时".to_string(),
            weight: 0.15,
            score: latency_score,
            passed: avg_latency < 8_000,
            detail: format!("平均 {avg_latency} ms"),
        });
        dimensions.push(HealthDimension {
            name: "测试歌曲".to_string(),
            weight: 0.0,
            score: 100.0,
            passed: true,
            detail: format!(
                "{} - {} · {} · {}",
                track.title,
                track.artist,
                track.album,
                track.duration_display()
            ),
        });

        let total_weight = dimensions
            .iter()
            .map(|dimension| dimension.weight)
            .sum::<f64>();
        let score = if total_weight <= f64::EPSILON {
            0.0
        } else {
            dimensions
                .iter()
                .map(|dimension| dimension.weight * dimension.score)
                .sum::<f64>()
                / total_weight
        };
        let passed = (attempted == 0 || any_supported_passed) && avg_latency < 15_000;
        progress(95, "汇总测试评分");
        HealthReport {
            source_id: self.id.clone(),
            init_ok: true,
            search_ok: true,
            search_success_rate: 1.0,
            url_320_rate,
            url_lossless_rate,
            avg_latency_ms: avg_latency,
            score,
            passed,
            dimensions,
            error: None,
            tested_at: chrono::Local::now(),
        }
    }

    async fn health_check_after_init<F>(
        &self,
        init: LxInitInfo,
        per_call_timeout: std::time::Duration,
        min_results: usize,
        keywords: &[&str],
        max_samples: usize,
        progress: &F,
    ) -> HealthReport
    where
        F: Fn(u8, &str),
    {
        if !init.status {
            let message = if init.message.is_empty() {
                "脚本返回 status=false".to_string()
            } else {
                init.message.clone()
            };
            return HealthReport::failed(&self.id, message, 0);
        }
        progress(16, "脚本初始化通过，开始搜索检查");

        let keywords: Vec<&str> = if keywords.is_empty() {
            vec!["周杰伦", "Taylor Swift", "林俊杰"]
        } else {
            keywords.to_vec()
        };
        let min_results = min_results.max(1);
        let max_samples = max_samples.max(1);
        let mut search_success = 0usize;
        let mut latencies = Vec::new();
        let mut samples: Vec<Track> = Vec::new();
        for (position, keyword) in keywords.iter().enumerate() {
            let begin = Instant::now();
            let result = tokio::time::timeout(per_call_timeout, self.search(keyword, 1, 20)).await;
            latencies.push(begin.elapsed().as_millis() as u64);
            match result {
                Ok(Ok(tracks)) if tracks.len() >= min_results => {
                    search_success += 1;
                    for track in tracks {
                        if samples.len() < max_samples
                            && !samples.iter().any(|item| item.id == track.id)
                        {
                            samples.push(track);
                        }
                    }
                }
                _ => {}
            }
            let percent = 18 + ((position + 1) * 30 / keywords.len().max(1)) as u8;
            progress(
                percent,
                &format!("搜索检查 {}/{}", position + 1, keywords.len()),
            );
        }
        let search_rate = search_success as f64 / keywords.len().max(1) as f64;
        progress(52, "搜索检查完成，开始解析播放地址");

        let mut url_320_success = 0usize;
        let mut url_320_attempts = 0usize;
        let mut lossless_success = 0usize;
        let mut lossless_attempts = 0usize;
        progress(58, &format!("使用 {} 首样本检查播放地址", samples.len()));
        for (position, track) in samples.iter().enumerate() {
            let percent = 60 + ((position + 1) * 32 / samples.len().max(1)) as u8;
            progress(
                percent,
                &format!("检查播放地址 {}/{}", position + 1, samples.len()),
            );
            if self.supported_qualities.contains(&Quality::High) {
                url_320_attempts += 1;
                if let Ok(Ok(_)) =
                    tokio::time::timeout(per_call_timeout, self.get_music_url(track, Quality::High))
                        .await
                {
                    url_320_success += 1;
                }
            }
            if self.supported_qualities.contains(&Quality::Lossless) {
                lossless_attempts += 1;
                if let Ok(Ok(_)) = tokio::time::timeout(
                    per_call_timeout,
                    self.get_music_url(track, Quality::Lossless),
                )
                .await
                {
                    lossless_success += 1;
                }
            }
        }
        let url_320_rate = if url_320_attempts == 0 {
            0.0
        } else {
            url_320_success as f64 / url_320_attempts as f64
        };
        let lossless_rate = if lossless_attempts == 0 {
            0.0
        } else {
            lossless_success as f64 / lossless_attempts as f64
        };
        let avg_latency = if latencies.is_empty() {
            0
        } else {
            latencies.iter().sum::<u64>() / latencies.len() as u64
        };
        progress(95, "汇总测试评分");

        HealthReport::evaluate(
            &self.id,
            true,
            search_rate,
            url_320_rate,
            lossless_rate,
            avg_latency,
            1.0,
        )
        .with_error_if_empty_search(search_success == 0)
    }
}

trait HealthReportExt {
    fn with_error_if_empty_search(self, empty: bool) -> Self;
}

impl HealthReportExt for HealthReport {
    fn with_error_if_empty_search(mut self, empty: bool) -> Self {
        if empty {
            self.error = Some("所有关键词均未搜索到结果".to_string());
            self.passed = false;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn runtime() -> Arc<LxRuntime> {
        Arc::new(
            LxRuntime::with_timeout(
                &crate::config::app_config::NetworkConfig::default(),
                Duration::from_secs(5),
            )
            .unwrap(),
        )
    }

    const SCRIPT: &str = r#"
const { EVENT_NAMES, on, send } = globalThis.lx;
const qualitys = { '320k': '320', flac: 'flac' };
on(EVENT_NAMES.request, ({ action, info }) => {
  if (action === 'search') {
    const list = [];
    for (let i = 1; i <= 6; i++) {
      list.push({ songmid: String(i), name: '歌曲' + i, singer: '歌手', albumName: '专辑', interval: 200 });
    }
    return { list };
  }
  if (action === 'musicUrl') {
    return { url: 'https://example.com/audio.flac', type: 'flac', size: 100 };
  }
  if (action === 'lyric') return '[00:00]test';
  if (action === 'pic') return 'https://example.com/p.jpg';
  return null;
});
send(EVENT_NAMES.inited, { status: true, sources: { test: {} }, qualitys });
"#;

    fn source() -> LxMusicSource {
        LxMusicSource::new(
            "demo",
            "演示源",
            SCRIPT,
            ScriptRuntimeInfo::default(),
            runtime(),
            "test",
            vec![Quality::High, Quality::Lossless],
        )
    }

    #[tokio::test]
    async fn searches_and_resolves_urls() {
        let source = source();
        let tracks = source.search("周杰伦", 1, 10).await.unwrap();
        assert_eq!(tracks.len(), 6);
        let stream = source
            .get_music_url(&tracks[0], Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.ext, "flac");
        assert_eq!(
            source.get_lyric(&tracks[0]).await.unwrap().text,
            "[00:00]test"
        );
        assert_eq!(
            source.get_pic(&tracks[0]).await.unwrap().as_deref(),
            Some("https://example.com/p.jpg")
        );
    }

    #[tokio::test]
    async fn health_check_passes_for_good_source() {
        let report = source()
            .health_check(Duration::from_secs(5), 5, &["a", "b", "c"])
            .await;
        assert!(report.passed, "{:?}", report);
        assert!(report.score > 80.0);
    }

    #[tokio::test]
    async fn health_check_reports_progress_for_a_single_keyword() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let report = source()
            .health_check_with_progress(Duration::from_secs(5), 5, &["a"], 1, |percent, _| {
                recorder.lock().unwrap().push(percent);
            })
            .await;
        assert!(report.passed, "{:?}", report);
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&4));
        assert!(seen.contains(&52));
        assert!(seen.iter().any(|percent| *percent >= 90));
        assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]));
    }
}
