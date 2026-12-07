//! pdone LX source repository synchronization, health checks and rollback.

use std::{
    collections::BTreeMap,
    io::Read,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use chrono::Local;
use flate2::read::GzDecoder;
use parking_lot::Mutex;
use serde_json::Value;
use tar::Archive;

use crate::{
    config::{
        app_config::AppConfig,
        loader::ConfigManager,
        source_repo::{readme_source_ids, RepoSpec, ScriptMeta},
    },
    core::{
        HealthDimension, HealthReport, LxSource, LxSourceVersion, ManualTestReport, MusicPlatform,
        Quality, SourceKind, SourceMatrixCell, SourceMatrixRow, SourceStatus, SourceTestMatrix,
        SourceTestTarget, Track,
    },
    error::{AppError, Result},
    lx_runtime::{prepare_script, LxMusicSource, LxRuntime, ScriptRuntimeInfo},
    providers::{
        http::{default_headers, Headers, HttpTransport, RawRequest},
        manager::ProviderManager,
    },
    storage::lx_source_repo::LxSourceRepo,
};

const KEYWORDS: &[&str] = &["周杰伦", "Taylor Swift", "林俊杰"];

struct TestProfile<'a> {
    max_samples: usize,
    keywords: &'a [&'a str],
}

#[derive(Debug, Clone)]
struct MatrixTarget {
    label: String,
    platform: String,
    track: Option<Track>,
    error: Option<String>,
}

pub type MatrixProgress = Arc<dyn Fn(usize, usize, &str) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestPlatform {
    Netease,
    QqMusic,
    Kuwo,
    Kugou,
    Migu,
}

impl TestPlatform {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wy" | "netease" | "163" => Ok(Self::Netease),
            "tx" | "qq" | "qqmusic" => Ok(Self::QqMusic),
            "kw" | "kuwo" => Ok(Self::Kuwo),
            "kg" | "kugou" => Ok(Self::Kugou),
            "mg" | "migu" => Ok(Self::Migu),
            other => Err(AppError::bad_request(format!("不支持的测试平台：{other}"))),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Netease => "网易云音乐",
            Self::QqMusic => "QQ 音乐",
            Self::Kuwo => "酷我音乐",
            Self::Kugou => "酷狗音乐",
            Self::Migu => "咪咕音乐",
        }
    }

    fn from_music_platform(platform: MusicPlatform) -> Option<Self> {
        match platform {
            MusicPlatform::Netease => Some(Self::Netease),
            MusicPlatform::QQMusic => Some(Self::QqMusic),
            MusicPlatform::Lx => None,
        }
    }
}

#[derive(Clone)]
pub struct SourceService {
    config: Arc<ConfigManager>,
    repo: LxSourceRepo,
    transport: Arc<dyn HttpTransport>,
    providers: Option<Arc<ProviderManager>>,
    syncing: Arc<AtomicBool>,
    last_sync: Arc<Mutex<Option<String>>>,
}

impl SourceService {
    pub fn new(
        config: Arc<ConfigManager>,
        repo: LxSourceRepo,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            config,
            repo,
            transport,
            providers: None,
            syncing: Arc::new(AtomicBool::new(false)),
            last_sync: Arc::new(Mutex::new(None)),
        }
    }

    /// Supplies the official providers used to obtain a sample song for LX
    /// scripts that only implement `musicUrl`.
    pub fn with_providers(mut self, providers: Arc<ProviderManager>) -> Self {
        self.providers = Some(providers);
        self
    }

    /// Reserve the single background synchronization slot.
    pub fn try_begin_sync(&self) -> bool {
        self.syncing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn finish_sync(&self, message: Option<String>) {
        if let Some(message) = message {
            *self.last_sync.lock() = Some(message);
        }
        self.syncing.store(false, Ordering::Release);
    }

    pub fn sync_note(&self) -> Option<String> {
        if self.syncing.load(Ordering::Acquire) {
            Some("正在后台同步 pdone 仓库，进度显示在页面右上角。".to_string())
        } else {
            self.last_sync.lock().clone()
        }
    }

    pub fn repo(&self) -> &LxSourceRepo {
        &self.repo
    }

    fn cache_root(&self) -> Result<PathBuf> {
        Ok(self.config.resolved_paths()?.source_cache_dir)
    }

    /// Headers for GitHub's REST API. A configured token lifts the anonymous
    /// 60/hour limit to 5000/hour, so the API stays usable on shared networks.
    fn api_headers(&self) -> Headers {
        let mut headers = default_headers();
        headers.push((
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ));
        let token = self.config.snapshot().source_repo.github_token;
        let token = token.trim();
        if !token.is_empty() {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }
        headers
    }

    async fn fetch_api(&self, url: &str) -> Result<Value> {
        // The anonymous API is rate limited per IP and often unreachable on
        // shared/NAS networks, so it is only one of several discovery paths.
        self.transport
            .get_json(url, &self.api_headers())
            .await
            .map_err(|error| {
                AppError::provider(format!("GitHub API 不可用：{}", error.user_message()))
            })
    }

    /// Downloads the GitHub source archive and extracts every top-level
    /// `{source_id}/latest.js`. This works when the anonymous Contents API is
    /// rate limited and is more complete than jsDelivr's cached file index.
    async fn fetch_repo_archive(
        &self,
        spec: &RepoSpec,
        git_ref: &str,
    ) -> Result<BTreeMap<String, String>> {
        let urls = [
            format!(
                "https://codeload.github.com/{}/{}/tar.gz/refs/heads/{}",
                spec.owner, spec.repo, git_ref
            ),
            format!(
                "https://codeload.github.com/{}/{}/tar.gz/refs/tags/{}",
                spec.owner, spec.repo, git_ref
            ),
            format!(
                "https://codeload.github.com/{}/{}/tar.gz/{}",
                spec.owner, spec.repo, git_ref
            ),
        ];
        let mut last_error = None;
        for url in urls {
            match self.transport.get_bytes(&url, &default_headers()).await {
                Ok(bytes) => return Self::extract_archive(&bytes),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| AppError::provider("无法下载仓库归档")))
    }

    fn extract_archive(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
        const MAX_TOTAL: usize = 32 * 1024 * 1024;
        let decoder = GzDecoder::new(bytes);
        let mut archive = Archive::new(decoder);
        let entries = archive
            .entries()
            .map_err(|error| AppError::provider(format!("无法读取仓库归档：{error}")))?;
        let mut scripts = BTreeMap::new();
        let mut total = 0usize;
        for entry in entries {
            let mut entry =
                entry.map_err(|error| AppError::provider(format!("无法读取归档条目：{error}")))?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry
                .path()
                .map_err(|error| AppError::provider(format!("归档条目路径无效：{error}")))?;
            let parts: Vec<String> = path
                .components()
                .map(|component| component.as_os_str().to_string_lossy().to_string())
                .collect();
            // Layout: <repo>-<ref>/<source_id>/latest.js
            if parts.len() != 3 || parts[2] != "latest.js" || parts[1].starts_with('.') {
                continue;
            }
            let id = parts[1].clone();
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|error| AppError::provider(format!("音源脚本不是 UTF-8：{error}")))?;
            total += text.len();
            if total > MAX_TOTAL {
                return Err(AppError::provider("仓库归档解压后超过 32MB 限制"));
            }
            if !text.trim().is_empty() {
                scripts.insert(id, text);
            }
        }
        if scripts.is_empty() {
            return Err(AppError::provider("仓库归档中没有找到 latest.js"));
        }
        Ok(scripts)
    }

    /// Lists source directories through jsDelivr's package metadata API. This
    /// keeps repository sync usable when GitHub's anonymous API is rate
    /// limited, which is common on shared/NAS networks.
    async fn fetch_dirs_from_cdn(&self, spec: &RepoSpec, git_ref: &str) -> Result<Vec<String>> {
        let url = format!(
            "https://data.jsdelivr.com/v1/package/gh/{}/{}@{}/flat",
            spec.owner, spec.repo, git_ref
        );
        let value = self
            .transport
            .get_json(&url, &default_headers())
            .await
            .map_err(|error| {
                AppError::provider(format!("jsDelivr 目录列表不可用：{}", error.user_message()))
            })?;
        let mut dirs = Vec::new();
        if let Some(files) = value.get("files").and_then(Value::as_array) {
            for file in files {
                let Some(name) = file.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let parts: Vec<_> = name.trim_start_matches('/').split('/').collect();
                if parts.len() == 2 && parts[1] == "latest.js" {
                    let dir = parts[0];
                    if !dir.is_empty() && !dir.starts_with('.') && !dirs.iter().any(|d| d == dir) {
                        dirs.push(dir.to_string());
                    }
                }
            }
        }
        Ok(dirs)
    }

    /// Reads the source list from the repository README.  The upstream project
    /// documents every importable `latest.js` there, and raw/CDN/mirror
    /// variants of the file are reachable far more often than the GitHub API,
    /// codeload or jsDelivr's data API.
    async fn fetch_readme_dirs(&self, spec: &RepoSpec, git_ref: &str) -> Result<Vec<String>> {
        let raw = format!(
            "https://raw.githubusercontent.com/{}/{}/{}/README.md",
            spec.owner, spec.repo, git_ref
        );
        let readme = self.fetch_text(&raw).await?;
        let ids = readme_source_ids(&readme, spec);
        if ids.is_empty() {
            return Err(AppError::provider("README 中没有找到 latest.js 音源路径"));
        }
        Ok(ids)
    }

    /// Resolves the source directories of the repository, trying every
    /// independent discovery path before giving up.
    ///
    /// README → Contents API → repository archive → jsDelivr index.  The
    /// archive is preferred over the jsDelivr index because it also carries the
    /// script bodies, which saves one request per source.
    async fn discover_source_ids(
        &self,
        spec: &RepoSpec,
        config: &AppConfig,
    ) -> Result<(Vec<String>, Option<BTreeMap<String, String>>)> {
        let git_ref = &config.source_repo.git_ref;
        let mut attempts: Vec<String> = Vec::new();

        match self.fetch_readme_dirs(spec, git_ref).await {
            Ok(ids) if !ids.is_empty() => {
                tracing::info!(count = ids.len(), "已从 README 获取音源清单");
                return Ok((ids, None));
            }
            Ok(_) => attempts.push("README 清单为空".to_string()),
            Err(error) => {
                tracing::warn!(%error, "README 音源清单不可用，改用 GitHub API");
                attempts.push(error.user_message());
            }
        }

        match self.fetch_api(&spec.contents_api("", git_ref)).await {
            Ok(root) => {
                let dirs: Vec<String> = root
                    .as_array()
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|entry| {
                                entry.get("type").and_then(Value::as_str) == Some("dir")
                            })
                            .filter_map(|entry| {
                                entry
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|name| !name.starts_with('.'))
                                    .map(ToString::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !dirs.is_empty() {
                    tracing::info!(count = dirs.len(), "已获取仓库目录列表");
                    return Ok((dirs, None));
                }
                attempts.push("GitHub API 目录为空".to_string());
            }
            Err(error) => {
                tracing::warn!(%error, "GitHub API 目录列表失败，尝试下载仓库归档");
                attempts.push(error.user_message());
            }
        }

        match self.fetch_repo_archive(spec, git_ref).await {
            Ok(scripts) => {
                tracing::info!(count = scripts.len(), "已从仓库归档获取音源列表");
                let ids = scripts.keys().cloned().collect();
                return Ok((ids, Some(scripts)));
            }
            Err(error) => {
                tracing::warn!(%error, "仓库归档不可用，改用 jsDelivr");
                attempts.push(error.user_message());
            }
        }

        match self.fetch_dirs_from_cdn(spec, git_ref).await {
            Ok(dirs) if !dirs.is_empty() => {
                tracing::info!(count = dirs.len(), "已通过 jsDelivr 获取仓库目录列表");
                Ok((dirs, None))
            }
            Ok(_) => {
                attempts.push("jsDelivr 目录为空".to_string());
                Err(Self::discovery_error(attempts))
            }
            Err(error) => {
                attempts.push(error.user_message());
                Err(Self::discovery_error(attempts))
            }
        }
    }

    fn discovery_error(attempts: Vec<String>) -> AppError {
        AppError::provider(format!(
            "无法获取音源仓库目录（已尝试 README、GitHub API、仓库归档与 jsDelivr）：{}",
            attempts.join("；")
        ))
    }

    fn jsdelivr(raw_url: &str) -> Option<String> {
        let rest = raw_url
            .trim()
            .strip_prefix("https://raw.githubusercontent.com/")?;
        let mut parts = rest.splitn(4, '/');
        let owner = parts.next()?;
        let repo = parts.next()?;
        let git_ref = parts.next()?;
        let path = parts.next()?;
        if owner.is_empty() || repo.is_empty() || git_ref.is_empty() || path.is_empty() {
            return None;
        }
        Some(format!(
            "https://cdn.jsdelivr.net/gh/{owner}/{repo}@{git_ref}/{path}"
        ))
    }

    /// Downloads a repository file through jsDelivr, raw GitHub and the
    /// accelerators recommended upstream, capped per attempt so a blocked host
    /// cannot burn the full request timeout once per mirror.
    async fn fetch_text(&self, url: &str) -> Result<String> {
        let mut last_error = None;
        let mut candidates = Vec::new();
        if let Some(cdn) = Self::jsdelivr(url) {
            candidates.push(cdn);
        }
        candidates.push(url.to_string());
        for prefix in crate::config::source_repo::ACCELERATOR_PREFIXES {
            candidates.push(format!("{prefix}{url}"));
        }
        for candidate in candidates {
            match tokio::time::timeout(
                Duration::from_secs(12),
                self.transport.get_bytes(&candidate, &default_headers()),
            )
            .await
            {
                Ok(Ok(bytes)) => match String::from_utf8(bytes) {
                    Ok(text) if !text.trim().is_empty() => return Ok(text),
                    Ok(_) => {}
                    Err(error) => {
                        last_error =
                            Some(AppError::provider(format!("音源脚本不是 UTF-8：{error}")));
                    }
                },
                Ok(Err(error)) => last_error = Some(error),
                Err(_) => {
                    last_error = Some(AppError::provider(format!("请求超时：{candidate}")));
                }
            }
        }
        Err(last_error.unwrap_or_else(|| AppError::provider("无法下载音源文件")))
    }

    /// Downloads `<id>/latest.js` through the mirror chain above.
    async fn fetch_script(&self, spec: &RepoSpec, id: &str, git_ref: &str) -> Result<String> {
        let raw = format!(
            "https://raw.githubusercontent.com/{}/{}/{}/{}/latest.js",
            spec.owner, spec.repo, git_ref, id
        );
        self.fetch_text(&raw).await.map_err(|error| {
            AppError::provider(format!("无法下载 {id}/latest.js：{}", error.user_message()))
        })
    }

    fn script_path(&self, id: &str, version: &str) -> Result<PathBuf> {
        let safe_version = crate::lx_runtime::source_script::sanitize_id(version);
        let safe_version = if safe_version.is_empty() {
            "unknown".to_string()
        } else {
            safe_version
        };
        Ok(self
            .cache_root()?
            .join(id)
            .join(format!("{safe_version}.js")))
    }

    fn write_cache(&self, id: &str, version: &str, script: &str) -> Result<PathBuf> {
        let path = self.script_path(id, version)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, script)?;
        let latest = path.with_file_name("latest.js");
        std::fs::write(latest, script)?;
        Ok(path)
    }

    /// Full repository sync: download `latest.js`, compare hashes, test and
    /// roll back when the new version is unusable.
    pub async fn sync_all(&self) -> Result<crate::core::SourceSyncReport> {
        self.sync_all_with(|_, _| {}).await
    }

    pub async fn sync_all_with<F>(&self, progress: F) -> Result<crate::core::SourceSyncReport>
    where
        F: Fn(u8, &str) + Send + Sync,
    {
        progress(2, "连接音源仓库");
        let config = self.config.snapshot();
        let spec = RepoSpec::parse(&config.source_repo.repo_url)?;
        tracing::info!(repo = %spec.canonical_url(), "开始同步 LX 音源仓库");
        progress(5, "读取音源清单");
        let (dirs, archive) = self.discover_source_ids(&spec, &config).await?;
        if dirs.is_empty() {
            return Err(AppError::provider("音源仓库为空或目录结构不符合预期"));
        }
        let total = dirs.len();
        let concurrency = config.source_repo.max_concurrent_syncs.clamp(1, 8);
        tracing::info!(count = total, concurrency, "开始并行同步音源");
        progress(
            8,
            &format!("发现 {total} 个音源，并行同步（并发 {concurrency}）"),
        );

        let mut report = crate::core::SourceSyncReport {
            total: total as u32,
            ..Default::default()
        };
        let total = total.max(1);
        use futures_util::stream::{self, StreamExt};
        let service = self.clone();
        let spec = Arc::new(spec);
        let config = Arc::new(config);
        let archive = Arc::new(archive);
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let reported = Arc::new(AtomicUsize::new(8));
        let progress = Arc::new(progress);
        let mut outcomes = stream::iter(dirs)
            .map(|id| {
                let service = service.clone();
                let spec = spec.clone();
                let config = config.clone();
                let archive = archive.clone();
                let started = started.clone();
                let finished = finished.clone();
                let reported = reported.clone();
                let progress = progress.clone();
                async move {
                    let started_no = started.fetch_add(1, Ordering::Relaxed) + 1;
                    let start_percent = (10 + started_no.saturating_sub(1) * 80 / total).min(99);
                    let start_percent = reported
                        .fetch_max(start_percent, Ordering::Relaxed)
                        .max(start_percent);
                    progress.as_ref()(
                        start_percent as u8,
                        &format!("并行同步 {id}（已开始 {started_no}/{total}）"),
                    );
                    tracing::info!(%id, "同步音源");
                    let script = archive
                        .as_ref()
                        .as_ref()
                        .and_then(|scripts| scripts.get(&id))
                        .map(String::as_str);
                    let outcome = service
                        .sync_one(spec.as_ref(), &id, config.as_ref(), script)
                        .await;
                    let done = finished.fetch_add(1, Ordering::Relaxed) + 1;
                    let percent = (10 + done * 80 / total).min(99);
                    let percent = reported.fetch_max(percent, Ordering::Relaxed).max(percent);
                    progress.as_ref()(percent as u8, &format!("已完成 {id}（{done}/{total}）"));
                    (id, outcome)
                }
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await;

        // Keep report lines stable even though workers finish out of order.
        outcomes.sort_by(|left, right| left.0.cmp(&right.0));
        for (id, result) in outcomes {
            match result {
                Ok(SyncOutcome::Imported) => report.imported += 1,
                Ok(SyncOutcome::Updated) => report.updated += 1,
                Ok(SyncOutcome::Unchanged) => report.unchanged += 1,
                Ok(SyncOutcome::ImportedUnhealthy(message)) => {
                    report.imported += 1;
                    report
                        .messages
                        .push(format!("{id}：已导入，但健康测试失败：{message}"));
                }
                Ok(SyncOutcome::UpdatedUnhealthy(message)) => {
                    report.updated += 1;
                    report
                        .messages
                        .push(format!("{id}：已更新，但健康测试失败：{message}"));
                }
                Ok(SyncOutcome::Failed(message)) => {
                    tracing::warn!(%id, %message, "音源同步失败");
                    report.failed += 1;
                    report.messages.push(format!("{id}：{message}"));
                }
                Err(error) => {
                    tracing::warn!(%id, %error, "音源同步失败");
                    report.failed += 1;
                    report
                        .messages
                        .push(format!("{id}：{}", error.user_message()));
                }
            }
        }
        report
            .messages
            .push(format!("同步完成：{}", report.summary()));
        progress(100, &report.summary());
        Ok(report)
    }

    async fn sync_one(
        &self,
        spec: &RepoSpec,
        id: &str,
        config: &AppConfig,
        script_override: Option<&str>,
    ) -> Result<SyncOutcome> {
        // A directory listing is only an optimization; when GitHub is rate
        // limited the jsDelivr URL below is enough to fetch latest.js.
        let listing = self
            .fetch_api(&spec.contents_api(id, &config.source_repo.git_ref))
            .await
            .ok();
        let script_url = listing
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|entry| entry.get("name").and_then(Value::as_str) == Some("latest.js"))
                    .or_else(|| {
                        entries.iter().find(|entry| {
                            entry
                                .get("name")
                                .and_then(Value::as_str)
                                .map(|name| name.ends_with(".js"))
                                .unwrap_or(false)
                        })
                    })
            })
            .and_then(|entry| entry.get("download_url").and_then(Value::as_str))
            .map(ToString::to_string);

        let script = if let Some(script) = script_override {
            script.to_string()
        } else if let Some(url) = script_url {
            self.fetch_text(&url).await?
        } else {
            // No archive entry: try jsDelivr, raw GitHub and the accelerators
            // in order so one blocked host does not take every source down.
            self.fetch_script(spec, id, &config.source_repo.git_ref)
                .await?
        };

        if config.source_repo.max_consecutive_failures > 0 {
            if let Some(existing) = self.repo.get(id).await? {
                if existing.consecutive_failures >= config.source_repo.max_consecutive_failures {
                    return Ok(SyncOutcome::Failed(format!(
                        "连续 {} 次失败，已暂停自动更新",
                        existing.consecutive_failures
                    )));
                }
            }
        }

        let prepared = prepare_script(id, &script)?;
        let existing = self.repo.get(id).await?;
        if let Some(existing) = &existing {
            if existing.script_hash == prepared.hash {
                return Ok(SyncOutcome::Unchanged);
            }
        }

        let version_path = self.write_cache(
            id,
            &prepared.meta.version.clone().unwrap_or_default(),
            &script,
        )?;

        let source = LxSource {
            id: prepared.id.clone(),
            name: prepared
                .meta
                .name
                .clone()
                .unwrap_or_else(|| prepared.id.clone()),
            version: prepared.meta.version.clone().unwrap_or_default(),
            author: prepared.meta.author.clone().unwrap_or_default(),
            description: prepared.meta.description.clone().unwrap_or_default(),
            homepage: prepared.meta.homepage.clone(),
            kind: existing
                .as_ref()
                .map(|source| source.kind)
                .unwrap_or(SourceKind::Repo),
            status: SourceStatus::Unknown,
            supported_qualities: prepared.qualities.clone(),
            script_path: version_path.to_string_lossy().to_string(),
            script_hash: prepared.hash.clone(),
            is_enabled: existing
                .as_ref()
                .map(|source| source.is_enabled)
                .unwrap_or(true),
            last_tested_at: None,
            last_score: None,
            consecutive_failures: existing
                .as_ref()
                .map(|source| source.consecutive_failures)
                .unwrap_or(0),
            priority: existing.as_ref().map(|source| source.priority).unwrap_or(0),
            created_at: existing
                .as_ref()
                .map(|source| source.created_at)
                .unwrap_or_else(Local::now),
            updated_at: Local::now(),
        };
        self.repo.upsert(&source).await?;
        let version_id = self
            .repo
            .insert_version(&LxSourceVersion {
                id: 0,
                source_id: prepared.id.clone(),
                version: prepared.meta.version.clone().unwrap_or_default(),
                script_path: version_path.to_string_lossy().to_string(),
                script_hash: prepared.hash.clone(),
                score: None,
                passed: false,
                is_current: false,
                note: "仓库同步".to_string(),
                created_at: Local::now(),
                tested_at: None,
            })
            .await?;

        let report = self
            .test_script(&prepared.id, &source.name, &script, &prepared.meta)
            .await;
        self.repo.record_test(&report).await?;
        self.repo
            .update_version_test(version_id, report.score, report.passed)
            .await?;

        if report.passed {
            self.repo.set_current(&prepared.id, version_id).await?;
            self.repo
                .update_status(&prepared.id, report.status(), Some(report.score))
                .await?;
            self.repo
                .prune_versions(&prepared.id, config.source_repo.keep_versions)
                .await?;
            Ok(if existing.is_some() {
                SyncOutcome::Updated
            } else {
                SyncOutcome::Imported
            })
        } else {
            let message = format!("新版本测试失败：{}", report.summary());
            if existing.is_some() && config.source_repo.auto_rollback {
                let _ = self.rollback_to_previous(&prepared.id).await;
            } else {
                self.repo
                    .update_status(&prepared.id, SourceStatus::Unavailable, Some(report.score))
                    .await?;
            }
            if existing.is_some() {
                Ok(SyncOutcome::UpdatedUnhealthy(message))
            } else {
                Ok(SyncOutcome::ImportedUnhealthy(message))
            }
        }
    }

    async fn test_script(
        &self,
        id: &str,
        name: &str,
        script: &str,
        meta: &ScriptMeta,
    ) -> HealthReport {
        self.test_script_with_progress(
            id,
            name,
            script,
            meta,
            TestProfile {
                max_samples: 3,
                keywords: KEYWORDS,
            },
            &|_, _| {},
        )
        .await
    }

    async fn test_script_with_progress<F>(
        &self,
        id: &str,
        name: &str,
        script: &str,
        meta: &ScriptMeta,
        profile: TestProfile<'_>,
        progress: &F,
    ) -> HealthReport
    where
        F: Fn(u8, &str) + Sync,
    {
        let config = self.config.snapshot();
        let runtime = match LxRuntime::new(&config.network, config.source_repo.test_timeout_secs) {
            Ok(runtime) => runtime,
            Err(error) => {
                return HealthReport::failed(id, error.user_message(), 0);
            }
        };
        let info = ScriptRuntimeInfo {
            id: id.to_string(),
            name: name.to_string(),
            version: meta.version.clone().unwrap_or_default(),
            author: meta.author.clone().unwrap_or_default(),
            description: meta.description.clone().unwrap_or_default(),
            homepage: meta.homepage.clone().unwrap_or_default(),
        };
        progress(3, "初始化音源脚本");
        let init = match runtime.init_script(script, &info).await {
            Ok(init) => init,
            Err(error) => return HealthReport::failed(id, error.user_message(), 0),
        };
        if !init.status {
            return HealthReport::failed(
                id,
                if init.message.is_empty() {
                    "脚本返回 status=false".to_string()
                } else {
                    init.message.clone()
                },
                0,
            );
        }
        let Some(source_map) = init.raw.get("sources").and_then(Value::as_object) else {
            return HealthReport::failed(id, "脚本未声明可用音源", 0);
        };
        if source_map.is_empty() {
            return HealthReport::failed(id, "脚本未声明可用音源", 0);
        }

        // Prefer songs returned by the script's own search: those tracks carry
        // the provider-specific fields scripts expect in `musicInfo`. Probe a
        // few candidates because the first search hit can be a VIP/cover track
        // the source cannot resolve.
        let mut candidates = self
            .search_sample_tracks(id, name, script, meta, &init)
            .await;
        candidates.extend(self.auto_sample_tracks(&init).await);
        candidates.truncate(8);
        let mut fallback: Option<(LxMusicSource, Track)> = None;
        for (key, track) in &candidates {
            let source = self.lx_source_for_key(id, name, script, meta, &init, key);
            if fallback.is_none() {
                fallback = Some((source.clone(), track.clone()));
            }
            if self.probe_track(&source, track).await {
                return source
                    .health_check_track_from_init(
                        init,
                        Duration::from_secs(config.source_repo.test_timeout_secs.max(1)),
                        track,
                        |percent, detail| progress(percent, detail),
                    )
                    .await;
            }
        }
        if let Some((source, track)) = fallback {
            return source
                .health_check_track_from_init(
                    init,
                    Duration::from_secs(config.source_repo.test_timeout_secs.max(1)),
                    &track,
                    |percent, detail| progress(percent, detail),
                )
                .await;
        }

        // No catalog sample matched any advertised platform. Fall back to the
        // script's own search so unusual sources can still be diagnosed.
        if let Some((key, _)) = source_map.iter().find(|(_, meta)| {
            actions_from_meta(meta)
                .iter()
                .any(|action| action.eq_ignore_ascii_case("musicSearch") || action == "search")
        }) {
            let source = self.lx_source_for_key(id, name, script, meta, &init, key.as_str());
            return source
                .health_check_from_init(
                    init,
                    Duration::from_secs(config.source_repo.test_timeout_secs.max(1)),
                    config.source_repo.min_search_results,
                    profile.keywords,
                    profile.max_samples,
                    |percent, detail| progress(percent, detail),
                )
                .await;
        }

        let Some(source_key) = init.primary_source().map(ToString::to_string) else {
            return HealthReport::failed(id, "脚本未声明可用音源", 0);
        };
        let source = self.lx_source_for_key(id, name, script, meta, &init, &source_key);
        source
            .health_check_from_init(
                init,
                Duration::from_secs(config.source_repo.test_timeout_secs.max(1)),
                config.source_repo.min_search_results,
                profile.keywords,
                profile.max_samples,
                |percent, detail| progress(percent, detail),
            )
            .await
    }

    fn lx_source_for_key(
        &self,
        id: &str,
        name: &str,
        script: &str,
        meta: &ScriptMeta,
        init: &crate::lx_runtime::LxInitInfo,
        key: &str,
    ) -> LxMusicSource {
        let config = self.config.snapshot();
        let info = ScriptRuntimeInfo {
            id: id.to_string(),
            name: name.to_string(),
            version: meta.version.clone().unwrap_or_default(),
            author: meta.author.clone().unwrap_or_default(),
            description: meta.description.clone().unwrap_or_default(),
            homepage: meta.homepage.clone().unwrap_or_default(),
        };
        let runtime = LxRuntime::new(&config.network, config.source_repo.test_timeout_secs)
            .expect("LX runtime configuration is validated at startup");
        LxMusicSource::new(
            id,
            name,
            script,
            info,
            Arc::new(runtime),
            key,
            qualities_for_key(init, key),
        )
        .with_actions(
            init.raw
                .get("sources")
                .and_then(|sources| sources.get(key))
                .map(actions_from_meta)
                .unwrap_or_default(),
        )
    }

    /// Searches well-known songs through the script's own `musicSearch`
    /// implementation. The returned tracks keep the script's raw provider
    /// fields, which `musicUrl` handlers rely on. Several candidates are
    /// returned so one dead/VIP track does not fail the whole source.
    async fn search_sample_tracks(
        &self,
        id: &str,
        name: &str,
        script: &str,
        meta: &ScriptMeta,
        init: &crate::lx_runtime::LxInitInfo,
    ) -> Vec<(String, Track)> {
        let mut candidates = Vec::new();
        let Some(source_map) = init.raw.get("sources").and_then(Value::as_object) else {
            return candidates;
        };
        let searchable = source_map
            .iter()
            .filter(|(_, meta)| {
                actions_from_meta(meta)
                    .iter()
                    .any(|action| action.eq_ignore_ascii_case("musicSearch") || action == "search")
            })
            .take(3);
        for (key, _) in searchable {
            let source = self.lx_source_for_key(id, name, script, meta, init, key);
            for keyword in ["周杰伦", "起风了"] {
                match source.search(keyword, 1, 10).await {
                    Ok(tracks) => {
                        for track in tracks
                            .into_iter()
                            .filter(|track| track.raw.is_some())
                            .take(1)
                        {
                            candidates.push((key.clone(), track));
                        }
                    }
                    Err(error) => {
                        tracing::debug!(source = %id, key, "sample search failed: {}", error);
                    }
                }
                if candidates.len() >= 6 {
                    return candidates;
                }
            }
        }
        candidates
    }

    /// Checks whether a selected track resolves for any advertised quality.
    /// One working quality is enough; a failed FLAC probe must not reject a
    /// valid 320k stream.
    async fn probe_track(&self, source: &LxMusicSource, track: &Track) -> bool {
        let qualities = if source.supported_qualities.is_empty() {
            vec![Quality::High, Quality::Lossless]
        } else {
            let mut qualities = source.supported_qualities.clone();
            qualities.sort_unstable_by(|a, b| b.cmp(a));
            qualities
        };
        for quality in qualities {
            let result =
                tokio::time::timeout(Duration::from_secs(8), source.get_music_url(track, quality))
                    .await;
            if let Ok(Ok(stream)) = result {
                let actual = stream.detected_quality(quality).unwrap_or(quality);
                if actual >= quality {
                    return true;
                }
            }
        }
        false
    }

    /// Finds one catalog song per advertised source key. NetEase and QQ are
    /// queried through official providers; Kuwo, Kugou and Migu use the small
    /// catalog fallback above.
    async fn auto_sample_tracks(
        &self,
        init: &crate::lx_runtime::LxInitInfo,
    ) -> Vec<(String, Track)> {
        let mut samples = Vec::new();
        let Some(source_keys) = init.raw.get("sources").and_then(Value::as_object) else {
            return samples;
        };
        let candidates = [
            ("wy", TestPlatform::Netease),
            ("tx", TestPlatform::QqMusic),
            ("kw", TestPlatform::Kuwo),
            ("kg", TestPlatform::Kugou),
            ("mg", TestPlatform::Migu),
        ];
        for (key, platform) in candidates {
            if !source_keys.contains_key(key) {
                continue;
            }
            for keyword in KEYWORDS {
                let tracks = match platform {
                    TestPlatform::Netease => {
                        let Some(providers) = &self.providers else {
                            continue;
                        };
                        providers
                            .search_platform(MusicPlatform::Netease, keyword, 1, 10)
                            .await
                            .unwrap_or_default()
                    }
                    TestPlatform::QqMusic => {
                        let mut tracks = self.search_qq_smartbox(keyword).await.unwrap_or_default();
                        if tracks.is_empty() {
                            if let Some(providers) = &self.providers {
                                tracks = providers
                                    .search_platform(MusicPlatform::QQMusic, keyword, 1, 10)
                                    .await
                                    .unwrap_or_default();
                            }
                        }
                        tracks
                    }
                    TestPlatform::Kuwo | TestPlatform::Kugou | TestPlatform::Migu => self
                        .search_catalog(platform, keyword)
                        .await
                        .unwrap_or_default(),
                };
                if let Some(track) = tracks.into_iter().find(|track| track.raw.is_some()) {
                    samples.push((key.to_string(), track));
                    break;
                }
            }
        }
        if samples.is_empty() && source_keys.contains_key("tx") {
            if let Some(track) = builtin_qq_sample() {
                samples.push(("tx".to_string(), track));
            }
        }
        samples
    }

    pub async fn test_source(&self, id: &str) -> Result<HealthReport> {
        let source = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("音源 {id} 不存在")))?;
        let script = std::fs::read_to_string(&source.script_path)
            .map_err(|error| AppError::provider(format!("读取音源脚本失败：{error}")))?;
        let meta = ScriptMeta {
            name: Some(source.name.clone()),
            version: Some(source.version.clone()),
            author: Some(source.author.clone()),
            description: Some(source.description.clone()),
            homepage: source.homepage.clone(),
        };
        let report = self
            .test_script(&source.id, &source.name, &script, &meta)
            .await;
        self.repo.record_test(&report).await?;
        // A manual diagnostic must not switch the active version: a transient
        // upstream failure would otherwise silently roll the user back.
        Ok(report)
    }

    /// QQ Music's normal search CGI currently answers HTTP 500 without a
    /// cookie. The public smartbox endpoint still returns song mids, which is
    /// enough for URL-only LX scripts.
    async fn search_qq_smartbox(&self, keyword: &str) -> Result<Vec<Track>> {
        let encoded = crate::providers::encode_query(keyword);
        let url = format!(
            "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg?key={encoded}&format=json"
        );
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), "https://y.qq.com/".to_string()));
        let body = self
            .transport
            .send_raw(RawRequest::get(url, headers))
            .await?
            .text();
        parse_qq_smartbox(&body)
    }

    /// Minimal catalog search for platforms that have no official provider in
    /// this app. It exists so the source test form can still pick a real song
    /// for URL-only LX scripts covering Kuwo/Kugou.
    async fn search_catalog(&self, platform: TestPlatform, keyword: &str) -> Result<Vec<Track>> {
        let encoded = crate::providers::encode_query(keyword);
        match platform {
            TestPlatform::Kuwo => {
                let url = format!(
                    "http://search.kuwo.cn/r.s?all={encoded}&ft=music&itemset=web_2013&client=kt&pn=0&rn=20&rformat=json&encoding=utf8"
                );
                let mut headers = default_headers();
                headers.push(("Referer".to_string(), "http://www.kuwo.cn/".to_string()));
                let body = self
                    .transport
                    .send_raw(RawRequest::get(url, headers))
                    .await?
                    .text();
                parse_kuwo_search(&body)
            }
            TestPlatform::Kugou => {
                let url = format!(
                    "http://mobilecdn.kugou.com/api/v3/search/song?format=json&keyword={encoded}&page=1&pagesize=20"
                );
                let mut headers = default_headers();
                headers.push(("Referer".to_string(), "https://www.kugou.com/".to_string()));
                let body = self
                    .transport
                    .send_raw(RawRequest::get(url, headers))
                    .await?
                    .text();
                parse_kugou_search(&body)
            }
            TestPlatform::Migu => {
                let search_switch = crate::providers::encode_query(
                    r#"{"song":1,"album":0,"singer":0,"tagSong":0,"mvSong":0,"songlist":0,"bestShow":1}"#,
                );
                let url = format!(
                    "https://app.c.nf.migu.cn/MIGUM2.0/v1.0/content/search_all.do?text={encoded}&pageNo=1&pageSize=20&isCopyright=1&sort=1&searchSwitch={search_switch}"
                );
                let mut headers = default_headers();
                headers.push(("Referer".to_string(), "https://music.migu.cn/".to_string()));
                let body = self
                    .transport
                    .send_raw(RawRequest::get(url, headers))
                    .await?
                    .text();
                parse_migu_search(&body)
            }
            _ => Err(AppError::Unsupported("该平台不需要目录兜底".to_string())),
        }
    }

    /// Searches a song for the manual test form. LX scripts that advertise
    /// `musicSearch` are queried directly; normal URL-only scripts fall back to
    /// the platform catalog (NetEase / QQ Music / Kuwo / Kugou).
    pub async fn search_test_tracks(
        &self,
        id: &str,
        platform_key: &str,
        keyword: &str,
    ) -> Result<Vec<Track>> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("请输入歌曲名或歌手名"));
        }
        let platform = parse_test_platform(platform_key)?;
        let source = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("音源 {id} 不存在")))?;
        let script = std::fs::read_to_string(&source.script_path)
            .map_err(|error| AppError::provider(format!("读取音源脚本失败：{error}")))?;
        let meta = ScriptMeta {
            name: Some(source.name.clone()),
            version: Some(source.version.clone()),
            author: Some(source.author.clone()),
            description: Some(source.description.clone()),
            homepage: source.homepage.clone(),
        };
        let config = self.config.snapshot();
        let runtime = LxRuntime::new(&config.network, config.source_repo.test_timeout_secs)?;
        let info = ScriptRuntimeInfo {
            id: source.id.clone(),
            name: source.name.clone(),
            version: source.version.clone(),
            author: source.author.clone(),
            description: source.description.clone(),
            homepage: source.homepage.clone().unwrap_or_default(),
        };
        let init = runtime.init_script(&script, &info).await.map_err(|error| {
            AppError::provider(format!("音源初始化失败：{}", error.user_message()))
        })?;
        if !init.status {
            return Err(AppError::provider(if init.message.is_empty() {
                "音源初始化失败".to_string()
            } else {
                init.message
            }));
        }
        let key = source_key_for_platform(&init, platform).ok_or_else(|| {
            AppError::Unsupported(format!(
                "该音源未声明 {} 平台，请换一个平台或音源",
                platform.label()
            ))
        })?;
        let candidate =
            self.lx_source_for_key(&source.id, &source.name, &script, &meta, &init, &key);
        if candidate.supports_search() {
            match candidate.search(keyword, 1, 20).await {
                Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(source = %source.id, "LX search failed, falling back: {}", error);
                }
            }
        }
        let catalog = match platform {
            TestPlatform::Netease => {
                if let Some(providers) = &self.providers {
                    providers
                        .search_platform(MusicPlatform::Netease, keyword, 1, 20)
                        .await
                } else {
                    Err(AppError::provider("官方搜索未初始化"))
                }
            }
            TestPlatform::QqMusic => {
                let smartbox = self.search_qq_smartbox(keyword).await;
                match smartbox {
                    Ok(tracks) if !tracks.is_empty() => Ok(tracks),
                    Ok(_) => {
                        if let Some(providers) = &self.providers {
                            providers
                                .search_platform(MusicPlatform::QQMusic, keyword, 1, 20)
                                .await
                        } else {
                            Err(AppError::provider("官方搜索未初始化"))
                        }
                    }
                    Err(error) => {
                        tracing::debug!("QQ smartbox search failed: {}", error);
                        if let Some(providers) = &self.providers {
                            providers
                                .search_platform(MusicPlatform::QQMusic, keyword, 1, 20)
                                .await
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            TestPlatform::Kuwo | TestPlatform::Kugou | TestPlatform::Migu => {
                self.search_catalog(platform, keyword).await
            }
        };
        match catalog {
            Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(platform = %platform.label(), "catalog search failed: {}", error);
            }
        }
        // QQ Music's public search endpoint rejects cookie-less requests with
        // HTTP 500. Keep one known-good song available so the source can still
        // be diagnosed instead of blocking the whole test form.
        if platform == TestPlatform::QqMusic {
            if let Some(sample) = builtin_qq_sample() {
                if ["周杰伦", "发如雪", "Jay"]
                    .iter()
                    .any(|hint| keyword.contains(hint))
                {
                    return Ok(vec![sample]);
                }
            }
        }
        Err(AppError::provider(format!(
            "{} 未搜索到「{}」",
            platform.label(),
            keyword
        )))
    }

    /// Resolves one matrix target through the same public catalogs used by
    /// manual tests, without initializing every LX source first.
    pub async fn resolve_matrix_target(&self, target: &SourceTestTarget) -> Result<Track> {
        let platform = parse_test_platform(&target.platform)?;
        let keyword = target.keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("测试歌曲关键词不能为空"));
        }
        let tracks = match platform {
            TestPlatform::Netease => {
                let providers = self
                    .providers
                    .as_ref()
                    .ok_or_else(|| AppError::provider("官方搜索未初始化"))?;
                providers
                    .search_platform(MusicPlatform::Netease, keyword, 1, 20)
                    .await?
            }
            TestPlatform::QqMusic => {
                let mut tracks = self.search_qq_smartbox(keyword).await.unwrap_or_default();
                if tracks.iter().all(|track| track.raw.is_none()) {
                    if let Some(providers) = &self.providers {
                        let fallback = providers
                            .search_platform(MusicPlatform::QQMusic, keyword, 1, 20)
                            .await
                            .unwrap_or_default();
                        if !fallback.is_empty() {
                            tracks = fallback;
                        }
                    }
                }
                tracks
            }
            TestPlatform::Kuwo | TestPlatform::Kugou | TestPlatform::Migu => {
                self.search_catalog(platform, keyword).await?
            }
        };
        tracks
            .into_iter()
            .find(|track| track.raw.is_some())
            .or_else(|| {
                // QQ's public search can be unavailable without login. Keep
                // one known-good sample for the default 发如雪 target.
                if platform == TestPlatform::QqMusic
                    && ["发如雪", "周杰伦"]
                        .iter()
                        .any(|hint| keyword.contains(hint))
                {
                    builtin_qq_sample()
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                AppError::provider(format!("{} 未搜索到「{}」", platform.label(), keyword))
            })
    }

    /// One-click all-source test. Targets are resolved once, then each source
    /// is initialized once and probed against every target. Three sources run
    /// concurrently to keep the page responsive on slow upstreams.
    pub async fn run_source_matrix(
        &self,
        specs: Vec<SourceTestTarget>,
        progress: MatrixProgress,
    ) -> Result<SourceTestMatrix> {
        if specs.is_empty() {
            return Err(AppError::bad_request("请选择至少一个测试目标歌曲"));
        }
        if specs.len() > 8 {
            return Err(AppError::bad_request("一次最多测试 8 首目标歌曲"));
        }
        let mut targets = Vec::new();
        for spec in specs {
            let platform_label = parse_test_platform(&spec.platform)
                .map(|platform| platform.label().to_string())
                .unwrap_or_else(|_| spec.platform.clone());
            let label = format!("{} · {}", platform_label, spec.keyword);
            match self.resolve_matrix_target(&spec).await {
                Ok(track) => targets.push(MatrixTarget {
                    label,
                    platform: spec.platform,
                    track: Some(track),
                    error: None,
                }),
                Err(error) => targets.push(MatrixTarget {
                    label,
                    platform: spec.platform,
                    track: None,
                    error: Some(error.user_message()),
                }),
            }
        }
        let sources = self.repo.list().await?;
        let total = sources.len();
        if total == 0 {
            return Err(AppError::NotFound("没有可测试的音源".to_string()));
        }

        use futures_util::stream::{self, StreamExt};
        let service = self.clone();
        let targets_for_workers = Arc::new(targets.clone());
        let finished = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rows = stream::iter(sources)
            .map(|source| {
                let service = service.clone();
                let targets = targets_for_workers.clone();
                let progress = progress.clone();
                let finished = finished.clone();
                async move {
                    let name = source.name.clone();
                    let row = service.matrix_test_source(&source, &targets).await;
                    let done = finished.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    progress(done, total, &format!("已完成 {name}"));
                    row
                }
            })
            .buffer_unordered(3)
            .collect::<Vec<_>>()
            .await;

        let mut rows = rows;
        sort_matrix_rows(&mut rows);
        let usable = rows.iter().filter(|row| row.usable).count();
        Ok(SourceTestMatrix {
            targets: targets.iter().map(|target| target.label.clone()).collect(),
            rows,
            created_at: Local::now(),
            usable,
            total,
        })
    }

    async fn matrix_test_source(
        &self,
        source: &LxSource,
        targets: &[MatrixTarget],
    ) -> SourceMatrixRow {
        let started = std::time::Instant::now();
        let failed_row = |error: String| SourceMatrixRow {
            source_id: source.id.clone(),
            source_name: source.name.clone(),
            enabled: source.is_enabled,
            usable: false,
            best_quality: None,
            score: 0.0,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: Some(error.clone()),
            cells: targets
                .iter()
                .map(|target| SourceMatrixCell {
                    target: target.label.clone(),
                    status: "failed".to_string(),
                    quality: None,
                    detail: error.clone(),
                })
                .collect(),
        };

        let script = match std::fs::read_to_string(&source.script_path) {
            Ok(script) => script,
            Err(error) => {
                let message = format!("读取音源脚本失败：{error}");
                let report = HealthReport::failed(&source.id, &message, 0);
                let _ = self.repo.record_test(&report).await;
                return failed_row(message);
            }
        };
        let meta = ScriptMeta {
            name: Some(source.name.clone()),
            version: Some(source.version.clone()),
            author: Some(source.author.clone()),
            description: Some(source.description.clone()),
            homepage: source.homepage.clone(),
        };
        let config = self.config.snapshot();
        let runtime = match LxRuntime::new(&config.network, config.source_repo.test_timeout_secs) {
            Ok(runtime) => runtime,
            Err(error) => {
                let message = format!("初始化 LX 运行时失败：{}", error.user_message());
                let report = HealthReport::failed(&source.id, &message, 0);
                let _ = self.repo.record_test(&report).await;
                return failed_row(message);
            }
        };
        let info = ScriptRuntimeInfo {
            id: source.id.clone(),
            name: source.name.clone(),
            version: source.version.clone(),
            author: source.author.clone(),
            description: source.description.clone(),
            homepage: source.homepage.clone().unwrap_or_default(),
        };
        let init_timeout = Duration::from_secs(config.source_repo.test_timeout_secs.max(1));
        let init =
            match tokio::time::timeout(init_timeout, runtime.init_script(&script, &info)).await {
                Ok(Ok(init)) if init.status => init,
                Ok(Ok(init)) => {
                    let message = if init.message.is_empty() {
                        "音源初始化失败".to_string()
                    } else {
                        init.message
                    };
                    let report = HealthReport::failed(&source.id, &message, 0);
                    let _ = self.repo.record_test(&report).await;
                    return failed_row(message);
                }
                Ok(Err(error)) => {
                    let report = HealthReport::failed(&source.id, error.user_message(), 0);
                    let _ = self.repo.record_test(&report).await;
                    return failed_row(error.user_message());
                }
                Err(_) => {
                    let message = "音源初始化超时".to_string();
                    let report = HealthReport::failed(&source.id, &message, 0);
                    let _ = self.repo.record_test(&report).await;
                    return failed_row(message);
                }
            };

        let mut cells = Vec::new();
        let mut best_quality: Option<Quality> = None;
        let mut child_errors = Vec::new();
        for target in targets {
            if let Some(error) = &target.error {
                cells.push(SourceMatrixCell {
                    target: target.label.clone(),
                    status: "failed".to_string(),
                    quality: None,
                    detail: format!("测试歌曲解析失败：{error}"),
                });
                continue;
            }
            let Some(track) = target.track.as_ref() else {
                continue;
            };
            let Some(platform) = TestPlatform::parse(&target.platform).ok() else {
                cells.push(SourceMatrixCell {
                    target: target.label.clone(),
                    status: "unsupported".to_string(),
                    quality: None,
                    detail: "未知测试平台".to_string(),
                });
                continue;
            };
            let Some(key) = source_key_for_platform(&init, platform) else {
                cells.push(SourceMatrixCell {
                    target: target.label.clone(),
                    status: "unsupported".to_string(),
                    quality: None,
                    detail: format!("未声明 {} 平台", platform.label()),
                });
                continue;
            };
            let candidate =
                self.lx_source_for_key(&source.id, &source.name, &script, &meta, &init, &key);
            let mut qualities = if candidate.supported_qualities.is_empty() {
                Quality::all().to_vec()
            } else {
                candidate.supported_qualities.clone()
            };
            qualities.sort_unstable_by(|left, right| right.cmp(left));
            let mut passed_quality = None;
            let mut details = Vec::new();
            for quality in qualities {
                let result = tokio::time::timeout(
                    Duration::from_secs(8),
                    candidate.get_music_url(track, quality),
                )
                .await;
                match result {
                    Ok(Ok(stream)) => {
                        let actual = stream.detected_quality(quality).unwrap_or(quality);
                        if actual < quality {
                            details.push(format!(
                                "{} 返回实际 {}",
                                quality.short_label(),
                                actual.short_label()
                            ));
                            continue;
                        }
                        passed_quality = Some(actual);
                        break;
                    }
                    Ok(Err(error)) => details.push(error.user_message()),
                    Err(_) => details.push(format!("{} 超时", quality.short_label())),
                }
            }
            match passed_quality {
                Some(quality) => {
                    if best_quality.is_none_or(|best| quality > best) {
                        best_quality = Some(quality);
                    }
                    cells.push(SourceMatrixCell {
                        target: target.label.clone(),
                        status: "passed".to_string(),
                        quality: Some(quality),
                        detail: format!("{} 可播放", quality.label()),
                    });
                }
                None => {
                    let detail = details
                        .into_iter()
                        .last()
                        .unwrap_or_else(|| "所有已声明音质均失败".to_string());
                    child_errors.push(format!("{}：{detail}", target.label));
                    cells.push(SourceMatrixCell {
                        target: target.label.clone(),
                        status: "failed".to_string(),
                        quality: None,
                        detail,
                    });
                }
            }
        }

        let usable = best_quality.is_some();
        let score = match best_quality {
            Some(Quality::HiRes) => 100.0,
            Some(Quality::Lossless) => 96.0,
            Some(Quality::High) => 78.0,
            Some(Quality::Standard) => 60.0,
            None => 0.0,
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let error = if usable {
            None
        } else {
            Some(if child_errors.is_empty() {
                "没有可用音质".to_string()
            } else {
                child_errors.join("；")
            })
        };
        let report = HealthReport {
            source_id: source.id.clone(),
            init_ok: true,
            search_ok: true,
            search_success_rate: 1.0,
            url_320_rate: if best_quality.is_some_and(|quality| quality >= Quality::High) {
                1.0
            } else {
                0.0
            },
            url_lossless_rate: if best_quality.is_some_and(|quality| quality >= Quality::Lossless) {
                1.0
            } else {
                0.0
            },
            avg_latency_ms: elapsed_ms / targets.len().max(1) as u64,
            score,
            passed: usable,
            dimensions: vec![
                HealthDimension {
                    name: "脚本初始化".to_string(),
                    weight: 0.0,
                    score: 100.0,
                    passed: true,
                    detail: "脚本成功触发 inited".to_string(),
                },
                HealthDimension {
                    name: "任一音质".to_string(),
                    weight: 1.0,
                    score,
                    passed: usable,
                    detail: best_quality
                        .map(|quality| format!("最高可用音质：{}", quality.label()))
                        .unwrap_or_else(|| "没有可用音质".to_string()),
                },
            ],
            error: error.clone(),
            tested_at: Local::now(),
        };
        if let Err(record_error) = self.repo.record_test(&report).await {
            tracing::warn!(source = %source.id, %record_error, "写入音源矩阵测试结果失败");
        }
        SourceMatrixRow {
            source_id: source.id.clone(),
            source_name: source.name.clone(),
            enabled: source.is_enabled,
            usable,
            best_quality,
            score,
            elapsed_ms,
            error,
            cells,
        }
    }

    /// Runs a non-destructive diagnostic against one explicitly selected song.
    /// It never changes the source status and never rolls back.
    pub async fn manual_test_track<F>(
        &self,
        id: &str,
        mode: &str,
        track: Track,
        progress: &F,
    ) -> Result<ManualTestReport>
    where
        F: Fn(u8, &str) + Sync,
    {
        let started = std::time::Instant::now();
        let source = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("音源 {id} 不存在")))?;
        let mode_label = if mode == "full" { "full" } else { "quick" };
        let script = std::fs::read_to_string(&source.script_path)
            .map_err(|error| AppError::provider(format!("读取音源脚本失败：{error}")))?;
        let meta = ScriptMeta {
            name: Some(source.name.clone()),
            version: Some(source.version.clone()),
            author: Some(source.author.clone()),
            description: Some(source.description.clone()),
            homepage: source.homepage.clone(),
        };
        let config = self.config.snapshot();
        let runtime = LxRuntime::new(&config.network, config.source_repo.test_timeout_secs)?;
        let info = ScriptRuntimeInfo {
            id: source.id.clone(),
            name: source.name.clone(),
            version: source.version.clone(),
            author: source.author.clone(),
            description: source.description.clone(),
            homepage: source.homepage.clone().unwrap_or_default(),
        };
        progress(3, "初始化音源脚本");
        let init = runtime.init_script(&script, &info).await.map_err(|error| {
            AppError::provider(format!("音源初始化失败：{}", error.user_message()))
        })?;
        if !init.status {
            return Err(AppError::provider(if init.message.is_empty() {
                "音源初始化失败".to_string()
            } else {
                init.message
            }));
        }
        let key = match track.platform {
            MusicPlatform::Lx => track
                .source_id
                .clone()
                .filter(|key| {
                    init.raw
                        .get("sources")
                        .and_then(Value::as_object)
                        .is_some_and(|sources| sources.contains_key(key))
                })
                .or_else(|| init.primary_source().map(ToString::to_string)),
            platform => TestPlatform::from_music_platform(platform)
                .and_then(|platform| source_key_for_platform(&init, platform)),
        }
        .ok_or_else(|| {
            AppError::Unsupported(format!(
                "该音源未声明 {} 平台，无法测试这首歌",
                track.platform.label()
            ))
        })?;
        let source_for_key =
            self.lx_source_for_key(&source.id, &source.name, &script, &meta, &init, &key);
        let report = source_for_key
            .health_check_track_from_init(
                init,
                Duration::from_secs(config.source_repo.test_timeout_secs.max(1)),
                &track,
                |percent, detail| progress(percent, detail),
            )
            .await;
        let mut dimensions = report.dimensions.clone();
        dimensions.push(HealthDimension {
            name: "测试模式".to_string(),
            weight: 0.0,
            score: 100.0,
            passed: true,
            detail: if mode_label == "quick" {
                "快速检查：选定单曲，测试 320k / 无损取链".to_string()
            } else {
                "完整检查：选定单曲，测试全部已声明音质".to_string()
            },
        });
        Ok(ManualTestReport {
            source_id: source.id,
            source_name: source.name,
            mode: mode_label.to_string(),
            passed: report.passed,
            score: report.score,
            error: report.error,
            elapsed_ms: started.elapsed().as_millis() as u64,
            tested_at: report.tested_at,
            dimensions,
        })
    }

    async fn rollback_to_previous(&self, id: &str) -> Result<Option<LxSource>> {
        let versions = self.repo.list_versions(id, 20).await?;
        let target = versions
            .into_iter()
            .find(|version| version.passed && !version.is_current)
            .ok_or_else(|| AppError::provider("没有可回滚的稳定版本"))?;
        self.activate_version(id, &target).await.map(Some)
    }

    pub async fn rollback(&self, source_id: &str, version_id: Option<i64>) -> Result<LxSource> {
        let versions = self.repo.list_versions(source_id, 50).await?;
        let target = match version_id {
            Some(id) => versions
                .into_iter()
                .find(|version| version.id == id)
                .ok_or_else(|| AppError::NotFound("版本不存在".to_string()))?,
            None => versions
                .into_iter()
                .find(|version| version.passed && !version.is_current)
                .ok_or_else(|| AppError::provider("没有可回滚的历史版本"))?,
        };
        self.activate_version(source_id, &target).await
    }

    async fn activate_version(
        &self,
        source_id: &str,
        version: &LxSourceVersion,
    ) -> Result<LxSource> {
        let script = std::fs::read_to_string(&version.script_path)
            .map_err(|error| AppError::provider(format!("读取版本脚本失败：{error}")))?;
        let prepared = prepare_script(source_id, &script)?;
        let mut source = self
            .repo
            .get(source_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("音源 {source_id} 不存在")))?;
        source.version = version.version.clone();
        source.script_path = version.script_path.clone();
        source.script_hash = version.script_hash.clone();
        source.supported_qualities = prepared.qualities;
        source.updated_at = Local::now();
        self.repo.upsert(&source).await?;
        self.repo.set_current(source_id, version.id).await?;
        self.repo
            .update_status(source_id, SourceStatus::Available, version.score)
            .await?;
        source.status = SourceStatus::Available;
        self.write_cache(source_id, &version.version, &script)?;
        Ok(source)
    }

    async fn validate_script_init(
        &self,
        id: &str,
        name: &str,
        script: &str,
        meta: &ScriptMeta,
    ) -> Result<crate::lx_runtime::LxInitInfo> {
        let config = self.config.snapshot();
        let runtime = LxRuntime::new(&config.network, config.source_repo.test_timeout_secs)?;
        let info = ScriptRuntimeInfo {
            id: id.to_string(),
            name: name.to_string(),
            version: meta.version.clone().unwrap_or_default(),
            author: meta.author.clone().unwrap_or_default(),
            description: meta.description.clone().unwrap_or_default(),
            homepage: meta.homepage.clone().unwrap_or_default(),
        };
        let init = runtime.init_script(script, &info).await?;
        if !init.status {
            return Err(AppError::provider(if init.message.is_empty() {
                "音源脚本初始化失败（status=false）".to_string()
            } else {
                format!("音源脚本初始化失败：{}", init.message)
            }));
        }
        if init.primary_source().is_none() {
            return Err(AppError::provider("音源脚本未声明可用音源"));
        }
        Ok(init)
    }

    /// Imports or replaces a custom source from pasted text.
    pub async fn import_custom(
        &self,
        id: &str,
        script: &str,
        name_override: Option<&str>,
        enable: bool,
    ) -> Result<LxSource> {
        let prepared = prepare_script(id, script)?;
        let version = prepared
            .meta
            .version
            .clone()
            .unwrap_or_else(|| "0.0.0".to_string());
        let name = name_override
            .map(ToString::to_string)
            .or_else(|| prepared.meta.name.clone())
            .unwrap_or_else(|| prepared.id.clone());
        // Match HollyMusic's save-time validation: do not persist a script
        // that cannot initialize or announce a source.
        let init = self
            .validate_script_init(&prepared.id, &name, script, &prepared.meta)
            .await?;
        let qualities = if init.qualities.is_empty() {
            prepared.qualities.clone()
        } else {
            init.qualities.clone()
        };
        let path = self.write_cache(&prepared.id, &version, script)?;
        let existing = self.repo.get(&prepared.id).await?;
        let source = LxSource {
            id: prepared.id.clone(),
            name,
            version: version.clone(),
            author: prepared.meta.author.clone().unwrap_or_default(),
            description: prepared.meta.description.clone().unwrap_or_default(),
            homepage: prepared.meta.homepage.clone(),
            kind: SourceKind::Custom,
            status: SourceStatus::Unknown,
            supported_qualities: qualities,
            script_path: path.to_string_lossy().to_string(),
            script_hash: prepared.hash.clone(),
            is_enabled: enable,
            last_tested_at: None,
            last_score: None,
            consecutive_failures: 0,
            priority: existing.as_ref().map(|source| source.priority).unwrap_or(0),
            created_at: existing
                .as_ref()
                .map(|source| source.created_at)
                .unwrap_or_else(Local::now),
            updated_at: Local::now(),
        };
        self.repo.upsert(&source).await?;
        let version_id = self
            .repo
            .insert_version(&LxSourceVersion {
                id: 0,
                source_id: source.id.clone(),
                version: version.clone(),
                script_path: source.script_path.clone(),
                script_hash: source.script_hash.clone(),
                score: None,
                passed: false,
                is_current: true,
                note: "手动导入".to_string(),
                created_at: Local::now(),
                tested_at: None,
            })
            .await?;
        self.repo.set_current(&source.id, version_id).await?;
        let report = self
            .test_script(&source.id, &source.name, script, &prepared.meta)
            .await;
        self.repo.record_test(&report).await?;
        self.repo
            .update_version_test(version_id, report.score, report.passed)
            .await?;
        let mut source = source;
        source.status = report.status();
        source.last_score = Some(report.score);
        Ok(source)
    }

    /// Builds runnable source objects for the provider manager.
    ///
    /// A stored health status can be stale after a runtime fix, so an enabled
    /// source is loaded whenever its script initializes successfully. Sources
    /// that were previously marked unavailable are downgraded to `Degraded`
    /// (usable, but not fully health-tested) instead of staying permanently
    /// excluded from the provider manager.
    pub async fn runnable_sources(&self) -> Result<Vec<Arc<LxMusicSource>>> {
        let config = self.config.snapshot();
        let mut sources = self.repo.list().await?;
        // Try the sources that just passed the matrix first. This cuts the
        // number of dead-source timeouts before playback reaches a working
        // high-quality stream.
        sources.sort_by(|left, right| {
            right
                .last_score
                .unwrap_or(50.0)
                .total_cmp(&left.last_score.unwrap_or(50.0))
        });
        let mut runnable = Vec::new();
        for source in sources {
            if !source.is_enabled {
                continue;
            }
            // A source that failed a real test is excluded. An unavailable
            // row with no recorded failure is stale (for example after a
            // runtime fix), so reload it and mark it degraded for a retest.
            if source.status == SourceStatus::Unavailable && source.consecutive_failures > 0 {
                continue;
            }
            // A zero score after a failed test means no advertised quality
            // resolved. Keeping such a source in the playback fallback chain
            // only adds timeouts before a working source is reached.
            if source.consecutive_failures > 0 && source.last_score.unwrap_or(0.0) <= 0.0 {
                continue;
            }
            let script = match std::fs::read_to_string(&source.script_path) {
                Ok(script) => script,
                Err(error) => {
                    tracing::warn!(id = %source.id, %error, "读取音源脚本失败");
                    continue;
                }
            };
            let runtime =
                match LxRuntime::new(&config.network, config.source_repo.test_timeout_secs) {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        tracing::warn!(id = %source.id, %error, "创建音源沙箱失败");
                        continue;
                    }
                };
            let info = ScriptRuntimeInfo {
                id: source.id.clone(),
                name: source.name.clone(),
                version: source.version.clone(),
                author: source.author.clone(),
                description: source.description.clone(),
                homepage: source.homepage.clone().unwrap_or_default(),
            };
            let init = match runtime.init_script(&script, &info).await {
                Ok(init) if init.status => init,
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(id = %source.id, %error, "音源初始化失败");
                    continue;
                }
            };
            // A brand-new source is marked Degraded once its script
            // initializes. A stale unavailable row with no failures is also
            // promoted for a retest. Explicitly failed sources stay failed
            // until the user reruns a test; otherwise one-click matrix
            // results would be immediately overwritten.
            if source.status == SourceStatus::Unknown || source.status == SourceStatus::Unavailable
            {
                if let Err(error) = self
                    .repo
                    .update_status(&source.id, SourceStatus::Degraded, source.last_score)
                    .await
                {
                    tracing::warn!(id = %source.id, %error, "更新音源状态失败");
                }
            }
            let Some(source_map) = init.raw.get("sources").and_then(Value::as_object) else {
                continue;
            };
            for (source_key, meta) in source_map {
                if source_key.trim().is_empty() {
                    continue;
                }
                let mut qualities = qualities_from_meta(meta);
                if qualities.is_empty() {
                    qualities = if init.qualities.is_empty() {
                        source.supported_qualities.clone()
                    } else {
                        init.qualities.clone()
                    };
                }
                let actions = actions_from_meta(meta);
                let mut runnable_source = LxMusicSource::new(
                    source.id.clone(),
                    source.name.clone(),
                    script.clone(),
                    info.clone(),
                    Arc::new(runtime.clone()),
                    source_key.clone(),
                    qualities,
                )
                .with_actions(actions);
                runnable_source.kind = source.kind;
                runnable.push(Arc::new(runnable_source));
            }
        }
        Ok(runnable)
    }
}

fn actions_from_meta(meta: &Value) -> Vec<String> {
    meta.get("actions")
        .and_then(Value::as_array)
        .map(|actions| {
            actions
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn qualities_from_meta(meta: &Value) -> Vec<Quality> {
    let mut qualities = meta
        .get("qualitys")
        .map(crate::lx_runtime::event_bus::qualities_from_value)
        .unwrap_or_default();
    qualities.sort();
    qualities.dedup();
    qualities
}

fn qualities_for_key(init: &crate::lx_runtime::LxInitInfo, key: &str) -> Vec<Quality> {
    let mut qualities = init
        .raw
        .get("sources")
        .and_then(|sources| sources.get(key))
        .map(qualities_from_meta)
        .unwrap_or_default();
    if qualities.is_empty() {
        qualities = init.qualities.clone();
    }
    if qualities.is_empty() {
        qualities = Quality::all().to_vec();
    }
    qualities
}

fn parse_test_platform(value: &str) -> Result<TestPlatform> {
    TestPlatform::parse(value)
}

fn source_key_for_platform(
    init: &crate::lx_runtime::LxInitInfo,
    platform: TestPlatform,
) -> Option<String> {
    let aliases: &[&str] = match platform {
        TestPlatform::Netease => &["wy", "netease", "163"],
        TestPlatform::QqMusic => &["tx", "qq", "qqmusic"],
        TestPlatform::Kuwo => &["kw", "kuwo"],
        TestPlatform::Kugou => &["kg", "kugou"],
        TestPlatform::Migu => &["mg", "migu"],
    };
    let sources = init.raw.get("sources").and_then(Value::as_object)?;
    aliases
        .iter()
        .find(|key| sources.contains_key(**key))
        .map(|key| (*key).to_string())
}

fn parse_qq_smartbox(body: &str) -> Result<Vec<Track>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| AppError::provider(format!("解析 QQ 音乐搜索失败：{error}")))?;
    let mut tracks = Vec::new();
    for item in value
        .get("data")
        .and_then(|data| data.get("song"))
        .and_then(|song| song.get("itemlist"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(mid) = item.get("mid").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let artist = item
            .get("singer")
            .and_then(Value::as_str)
            .unwrap_or("未知歌手");
        let songid = item
            .get("id")
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToString::to_string)
                    .or_else(|| value.as_u64().map(|id| id.to_string()))
            })
            .unwrap_or_default();
        let mut track = Track::new(mid, MusicPlatform::QQMusic, title, artist);
        track.raw = Some(serde_json::json!({
            "songmid": mid,
            "songid": songid,
            "id": mid,
            "name": title,
            "songname": title,
            "singer": artist,
            "albumName": "",
            "interval": 0,
        }));
        tracks.push(track);
    }
    Ok(tracks)
}

fn parse_migu_search(body: &str) -> Result<Vec<Track>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| AppError::provider(format!("解析咪咕音乐搜索失败：{error}")))?;
    if let Some(code) = value.get("code").and_then(Value::as_str) {
        if code != "000000" {
            let message = value
                .get("info")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(AppError::provider(format!("咪咕搜索失败：{message}")));
        }
    }
    let results = value
        .get("songResultData")
        .and_then(|data| data.get("result"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut tracks = Vec::new();
    for item in results {
        let Some(copyright_id) = item.get("copyrightId").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let singers = item
            .get("singers")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|singer| singer.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .filter(|names| !names.is_empty())
            .unwrap_or_else(|| "未知歌手".to_string());
        let album = item
            .get("albums")
            .and_then(Value::as_array)
            .and_then(|list| list.first());
        let album_name = album
            .and_then(|album| album.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("未知专辑");
        let album_id = album
            .and_then(|album| album.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let numeric_id = item
            .get("id")
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToString::to_string)
                    .or_else(|| value.as_u64().map(|id| id.to_string()))
            })
            .unwrap_or_default();
        let mut track =
            Track::new(copyright_id, MusicPlatform::Lx, title, singers.clone()).with_source("mg");
        track.album = album_name.to_string();
        track.album_id = Some(album_id.to_string());
        track.raw = Some(serde_json::json!({
            "id": numeric_id,
            "copyrightId": copyright_id,
            "songmid": copyright_id,
            "name": title,
            "songname": title,
            "singer": singers,
            "singers": item.get("singers").cloned().unwrap_or(Value::Null),
            "albumId": album_id,
            "albumName": album_name,
            "interval": 0,
            "duration": 0,
        }));
        tracks.push(track);
    }
    Ok(tracks)
}

fn parse_kuwo_search(body: &str) -> Result<Vec<Track>> {
    let normalized = body.replace('\'', "\"");
    let value: Value = serde_json::from_str(&normalized)
        .map_err(|error| AppError::provider(format!("解析酷我搜索结果失败：{error}")))?;
    let mut tracks = Vec::new();
    for item in value
        .get("abslist")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(title) = item.get("NAME").and_then(Value::as_str) else {
            continue;
        };
        let musicrid = item
            .get("MUSICRID")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = musicrid.strip_prefix("MUSIC_").unwrap_or(musicrid);
        if id.is_empty() {
            continue;
        }
        let artist = item
            .get("ARTIST")
            .and_then(Value::as_str)
            .unwrap_or("未知歌手");
        let album = item
            .get("ALBUM")
            .and_then(Value::as_str)
            .unwrap_or("未知专辑");
        let duration = item
            .get("DURATION")
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            .unwrap_or(0) as u32;
        let mut track = Track::new(id, MusicPlatform::Lx, title, artist)
            .with_source("kw")
            .with_album(album)
            .with_duration(duration);
        track.raw = Some(serde_json::json!({
            "songmid": id,
            "rid": musicrid,
            "musicrid": musicrid,
            "id": id,
            "name": title,
            "songname": title,
            "artist": artist,
            "singer": artist,
            "albumName": album,
            "album": album,
            "interval": duration,
            "duration": duration,
        }));
        tracks.push(track);
    }
    Ok(tracks)
}

fn parse_kugou_search(body: &str) -> Result<Vec<Track>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| AppError::provider(format!("解析酷狗搜索结果失败：{error}")))?;
    let mut tracks = Vec::new();
    for item in value
        .get("data")
        .and_then(|data| data.get("info"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(hash) = item.get("hash").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = item.get("songname").and_then(Value::as_str) else {
            continue;
        };
        let artist = item
            .get("singername")
            .and_then(Value::as_str)
            .unwrap_or("未知歌手");
        let album = item
            .get("album_name")
            .and_then(Value::as_str)
            .unwrap_or("未知专辑");
        let duration = item.get("duration").and_then(Value::as_u64).unwrap_or(0) as u32;
        let album_id = item
            .get("album_id")
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToString::to_string)
                    .or_else(|| value.as_u64().map(|id| id.to_string()))
            })
            .unwrap_or_default();
        let mut track = Track::new(hash, MusicPlatform::Lx, title, artist)
            .with_source("kg")
            .with_album(album)
            .with_duration(duration);
        track.raw = Some(serde_json::json!({
            "hash": hash,
            "songmid": hash,
            "id": hash,
            "name": title,
            "songname": title,
            "singer": artist,
            "singername": artist,
            "albumName": album,
            "album_name": album,
            "albumId": album_id,
            "album_id": album_id,
            "interval": duration,
            "duration": duration,
        }));
        tracks.push(track);
    }
    Ok(tracks)
}

fn builtin_qq_sample() -> Option<Track> {
    let raw = serde_json::json!({
        "albumdesc": "",
        "albumid": 60671,
        "albummid": "0024bjiL2aocxT",
        "albumname": "十一月的萧邦",
        "interval": 299,
        "name": "发如雪",
        "songid": 718475,
        "songmid": "0027oMO61wWi55",
        "songname": "发如雪",
        "singer": [{"id": 4558, "mid": "0025NhlN2yWrP4", "name": "周杰伦"}],
        "size128": 4789176,
        "size320": 11972641,
        "sizeflac": 36226753,
        "strMediaMid": "002A6j2q1tdUUP",
        "type": 0
    });
    let mut track = Track::new("0027oMO61wWi55", MusicPlatform::QQMusic, "发如雪", "周杰伦")
        .with_album("十一月的萧邦")
        .with_duration(299);
    track.raw = Some(raw);
    Some(track)
}

#[derive(Debug, Clone, PartialEq)]
enum SyncOutcome {
    Imported,
    Updated,
    Unchanged,
    /// Script was stored (new source) but its health test failed.
    ImportedUnhealthy(String),
    /// Script was stored (new version) but its health test failed.
    UpdatedUnhealthy(String),
    Failed(String),
}

/// Sort the one-click matrix with the same rule shown on the sources page:
/// usable first, then highest score, then highest declared quality.
fn sort_matrix_rows(rows: &mut [SourceMatrixRow]) {
    rows.sort_by(|left, right| {
        right
            .usable
            .cmp(&left.usable)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| right.best_quality.cmp(&left.best_quality))
            .then_with(|| left.source_name.cmp(&right.source_name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{app_config::AppConfig, loader::ConfigManager, source_repo::RepoSpec};
    use std::path::Path;

    const SCRIPT: &str = r#"
/**
 * @name 测试音源
 * @version 1.0.0
 * @author tester
 */
const { EVENT_NAMES, on, send } = globalThis.lx;
const qualitys = { '320k': '320', flac: 'flac' };
on(EVENT_NAMES.request, ({ action }) => {
  if (action === 'search') {
    const list = [];
    for (let i = 1; i <= 6; i++) list.push({ songmid: String(i), name: '歌' + i, singer: '手' });
    return { list };
  }
  if (action === 'musicUrl') return { url: 'https://example.com/a.flac', type: 'flac' };
  if (action === 'lyric') return '[00:00]x';
  if (action === 'pic') return 'https://example.com/p.jpg';
  return null;
});
send(EVENT_NAMES.inited, { status: true, sources: { test: {} }, qualitys });
"#;

    fn config(dir: &Path) -> Arc<ConfigManager> {
        let mut config = AppConfig::default();
        config.paths.source_cache_dir = dir.join("sources").to_string_lossy().to_string();
        config.paths.data_dir = dir.to_string_lossy().to_string();
        config.paths.download_root = dir.join("downloads").to_string_lossy().to_string();
        config.paths.temp_dir = dir.join("temp").to_string_lossy().to_string();
        config.paths.database_path = dir.join("music.db").to_string_lossy().to_string();
        config.paths.log_dir = dir.join("logs").to_string_lossy().to_string();
        Arc::new(ConfigManager::new(dir.join("config.toml"), config))
    }

    async fn service() -> (SourceService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::db::Database::connect_memory()
            .await
            .unwrap();
        let repo = crate::storage::lx_source_repo::LxSourceRepo::new(db);
        let transport = Arc::new(
            crate::providers::http::ReqwestTransport::new(
                &crate::config::app_config::NetworkConfig::default(),
            )
            .unwrap(),
        );
        (SourceService::new(config(dir.path()), repo, transport), dir)
    }

    #[tokio::test]
    async fn imports_custom_source_and_tests_it() {
        let (service, _dir) = service().await;
        let source = service
            .import_custom("demo", SCRIPT, Some("演示音源"), true)
            .await
            .unwrap();
        assert_eq!(source.name, "演示音源");
        assert!(source.is_enabled);
        let versions = service.repo.list_versions("demo", 10).await.unwrap();
        assert_eq!(versions.len(), 1);
        assert!(versions[0].is_current);
        assert!(versions[0].passed, "{:?}", versions[0]);
        let runnable = service.runnable_sources().await.unwrap();
        assert_eq!(runnable.len(), 1);
        assert_eq!(runnable[0].source_key, "test");
    }

    #[tokio::test]
    async fn manual_test_runs_against_selected_song_for_url_only_source() {
        let (service, _dir) = service().await;
        service
            .import_custom("demo", SCRIPT, Some("演示音源"), true)
            .await
            .unwrap();
        let track = Track::new("m1", MusicPlatform::Lx, "晴天", "周杰伦")
            .with_source("test")
            .with_album("叶惠美")
            .with_duration(269);
        let report = service
            .manual_test_track("demo", "quick", track, &|_, _| {})
            .await
            .unwrap();
        assert!(report.passed, "{:?}", report.dimensions);
        assert!(report
            .dimensions
            .iter()
            .any(|dimension| dimension.name == "320k 链接" && dimension.passed));
        assert!(report
            .dimensions
            .iter()
            .any(|dimension| dimension.name == "无损链接" && dimension.passed));
    }

    #[tokio::test]
    async fn accepts_the_standard_music_search_action() {
        let script = SCRIPT.replace("action === 'search'", "action === 'musicSearch'");
        let (service, _dir) = service().await;
        service
            .import_custom("demo", &script, Some("演示音源"), true)
            .await
            .unwrap();
        let source = service.repo.get("demo").await.unwrap().unwrap();
        assert!(source.is_enabled);
        let versions = service.repo.list_versions("demo", 10).await.unwrap();
        assert!(versions[0].passed, "{:?}", versions[0]);
    }

    #[tokio::test]
    async fn exposes_each_source_key_with_actions_and_qualities() {
        let script = SCRIPT.replace(
            "sources: { test: {} }",
            "sources: { test: { actions: ['musicSearch', 'musicUrl'], qualitys: { '320k': {}, flac: {} } } }",
        );
        let (service, _dir) = service().await;
        service
            .import_custom("demo", &script, Some("演示音源"), true)
            .await
            .unwrap();
        let runnable = service.runnable_sources().await.unwrap();
        assert_eq!(runnable.len(), 1);
        assert_eq!(runnable[0].source_key, "test");
        assert!(runnable[0].supports_search());
        assert!(runnable[0].supports_music_url());
        assert!(runnable[0].supported_qualities.contains(&Quality::Lossless));
        assert!(runnable[0].supported_qualities.contains(&Quality::High));
    }

    #[tokio::test]
    async fn reloads_a_stale_unavailable_source_when_init_succeeds() {
        let (service, _dir) = service().await;
        service
            .import_custom("demo", SCRIPT, Some("演示音源"), true)
            .await
            .unwrap();
        service
            .repo
            .update_status("demo", SourceStatus::Unavailable, Some(0.0))
            .await
            .unwrap();

        let runnable = service.runnable_sources().await.unwrap();
        assert_eq!(runnable.len(), 1);
        let source = service.repo.get("demo").await.unwrap().unwrap();
        assert_eq!(source.status, SourceStatus::Degraded);
    }

    #[test]
    fn parses_migu_search_payload() {
        let body = r#"{"code":"000000","info":"成功","songResultData":{"result":[{"id":"697066","copyrightId":"60054702010","name":"稻香","singers":[{"id":"112","name":"周杰伦"}],"albums":[{"id":"25578","name":"魔杰座"}]}]}}"#;
        let tracks = parse_migu_search(body).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].platform, MusicPlatform::Lx);
        assert_eq!(tracks[0].source_id.as_deref(), Some("mg"));
        assert_eq!(
            tracks[0].raw.as_ref().unwrap()["copyrightId"].as_str(),
            Some("60054702010")
        );
    }

    #[test]
    fn parses_qq_smartbox_payload() {
        let body = r#"{"data":{"song":{"itemlist":[{"id":"718475","mid":"0027oMO61wWi55","name":"发如雪","singer":"周杰伦"}]}}}"#;
        let tracks = parse_qq_smartbox(body).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].platform, MusicPlatform::QQMusic);
        assert_eq!(
            tracks[0].raw.as_ref().unwrap()["songmid"].as_str(),
            Some("0027oMO61wWi55")
        );
    }

    #[test]
    fn parses_kuwo_search_payload() {
        let body = r#"{'abslist':[{'MUSICRID':'MUSIC_474678847','NAME':'花海','ARTIST':'周杰伦','ALBUM':'魔杰座','DURATION':'210'}]}"#;
        let tracks = parse_kuwo_search(body).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "474678847");
        assert_eq!(tracks[0].source_id.as_deref(), Some("kw"));
        assert_eq!(
            tracks[0].raw.as_ref().unwrap()["songmid"].as_str(),
            Some("474678847")
        );
    }

    #[test]
    fn parses_kugou_search_payload() {
        let body = r#"{"data":{"info":[{"hash":"abc123","songname":"发如雪","singername":"周杰伦","album_name":"十一月的萧邦","duration":299,"album_id":"958909"}]}}"#;
        let tracks = parse_kugou_search(body).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].source_id.as_deref(), Some("kg"));
        assert_eq!(
            tracks[0].raw.as_ref().unwrap()["hash"].as_str(),
            Some("abc123")
        );
    }

    #[test]
    fn repo_spec_parses_builtin_url() {
        assert_eq!(
            RepoSpec::parse("https://github.com/pdone/lx-music-source")
                .unwrap()
                .repo,
            "lx-music-source"
        );
    }

    #[tokio::test]
    async fn rejects_invalid_script_before_writing_any_row() {
        let (service, _dir) = service().await;
        let error = service
            .import_custom("broken", "console.log('not an lx script')", None, true)
            .await
            .unwrap_err();
        assert!(error.user_message().contains("lx") || error.user_message().contains("脚本"));
        assert!(service.repo.get("broken").await.unwrap().is_none());
        assert!(service
            .repo
            .list_versions("broken", 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn reimporting_creates_a_new_version_and_keeps_identity() {
        let (service, _dir) = service().await;
        let first = service
            .import_custom("demo", SCRIPT, Some("演示音源"), true)
            .await
            .unwrap();
        let first_version = service.repo.list_versions("demo", 10).await.unwrap()[0].clone();

        let updated_script = SCRIPT
            .replace("@version 1.0.0", "@version 1.1.0")
            .replace("@name 测试音源", "@name 测试音源 2");
        let second = service
            .import_custom("demo", &updated_script, Some("演示音源 2"), true)
            .await
            .unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.priority, first.priority);
        assert_eq!(second.name, "演示音源 2");
        assert_eq!(second.version, "1.1.0");

        let versions = service.repo.list_versions("demo", 10).await.unwrap();
        assert_eq!(versions.len(), 2);
        let current = versions.iter().find(|version| version.is_current).unwrap();
        assert_eq!(current.version, "1.1.0");
        assert!(versions
            .iter()
            .any(|version| version.id == first_version.id && !version.is_current));
    }

    #[tokio::test]
    async fn disabled_source_is_persisted_but_not_runnable() {
        let (service, _dir) = service().await;
        let source = service
            .import_custom("disabled", SCRIPT, None, false)
            .await
            .unwrap();
        assert!(!source.is_enabled);
        assert!(service.repo.get("disabled").await.unwrap().is_some());
        assert!(service.runnable_sources().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn rollback_without_history_is_reported() {
        let (service, _dir) = service().await;
        let error = service.rollback("missing", None).await.unwrap_err();
        assert!(error.user_message().contains("历史版本"));
    }

    #[tokio::test]
    async fn sync_slot_is_single_flight_and_records_note() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::db::Database::connect_memory()
            .await
            .unwrap();
        let repo = crate::storage::lx_source_repo::LxSourceRepo::new(db);
        let transport = Arc::new(
            crate::providers::http::ReqwestTransport::new(
                &crate::config::app_config::NetworkConfig::default(),
            )
            .unwrap(),
        );
        let service = SourceService::new(config(dir.path()), repo, transport);
        assert!(service.try_begin_sync());
        assert!(!service.try_begin_sync());
        assert!(service.sync_note().unwrap().contains("正在后台同步"));
        service.finish_sync(Some("同步完成".to_string()));
        assert_eq!(service.sync_note().as_deref(), Some("同步完成"));
    }

    #[test]
    fn matrix_rows_put_usable_and_higher_scores_first() {
        let row =
            |name: &str, usable: bool, score: f64, quality: Option<Quality>| SourceMatrixRow {
                source_id: name.to_string(),
                source_name: name.to_string(),
                enabled: true,
                usable,
                best_quality: quality,
                score,
                elapsed_ms: 1,
                error: None,
                cells: Vec::new(),
            };
        let mut rows = vec![
            row("不可用高音质", false, 98.0, Some(Quality::Lossless)),
            row("可用低分", true, 62.0, Some(Quality::High)),
            row("可用高分", true, 91.0, Some(Quality::High)),
            row("不可用低分", false, 10.0, None),
        ];
        sort_matrix_rows(&mut rows);
        let names = rows
            .iter()
            .map(|row| row.source_name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["可用高分", "可用低分", "不可用高音质", "不可用低分"]
        );
    }
}
