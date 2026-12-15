//! GitHub Release based version checking and in-place self update.
//!
//! A running instance compares its own [`APP_VERSION`] with the newest
//! published GitHub release.  When the release is newer the Web UI offers a
//! download link and, if automatic updates are enabled in the configuration,
//! the new binary is fetched, verified against `SHA256SUMS`, swapped in and the
//! service restarts by itself.

use std::{
    cmp::Ordering,
    fmt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    },
    time::Duration,
};

use chrono::Local;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{
    app::APP_VERSION,
    config::loader::ConfigManager,
    error::{AppError, Result},
};

/// Repository that publishes the official installers.
pub const DEFAULT_REPOSITORY: &str = "tttq/flux_music";
/// Checksum manifest uploaded with every release.
const CHECKSUM_ASSET: &str = "SHA256SUMS";

/// 单次检查的总预算。超过之后必须结束并显示“检查失败”，
/// 否则设置页会永远停在“检查中”。
///
/// 预算要覆盖所有入口：3 个加速节点 + 官方直连 + API 兜底，
/// 全部超时时约 30 秒。
const CHECK_BUDGET: Duration = Duration::from_secs(35);
/// 单个加速节点的尝试上限，避免一个失联节点吃掉整个预算。
const FEED_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(6);
/// 单个节点下载安装包的上限（约 20 MB，慢速线路也够用）。
const ASSET_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// 内置 GitHub 加速节点前缀：拼在 `https://github.com/...` 前面即可代理。
/// 按顺序尝试，最后一个空前缀表示官方直连兜底。
const ACCELERATORS: &[&str] = &[
    "https://gh-proxy.com/",
    "https://ghfast.top/",
    "https://ghproxy.net/",
];

/// A reachable GitHub endpoint: either an accelerator prefix or the direct
/// `github.com` origin.
#[derive(Debug, Clone)]
struct Endpoint {
    label: String,
    prefix: String,
}

impl Endpoint {
    fn direct() -> Self {
        Self {
            label: "GitHub 直连".to_string(),
            prefix: String::new(),
        }
    }

    fn proxied(prefix: &str) -> Self {
        Self {
            label: prefix.trim_end_matches('/').to_string(),
            prefix: prefix.to_string(),
        }
    }

    fn join(&self, url: &str) -> String {
        if self.prefix.is_empty() {
            url.to_string()
        } else {
            format!("{}{}", self.prefix, url)
        }
    }
}

/// 发布页 Atom feed：只包含已发布版本的 tag，不需要 GitHub API token，
/// 也不会像 API 那样被共享出口 IP 触发频率限制。
static FEED_ENTRY: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<entry>(.*?)</entry>").unwrap());
static FEED_ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"<id>([^<]*)</id>").unwrap());
static FEED_LINK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"<link rel="alternate" type="text/html" href="([^"]+)""#).unwrap());
static FEED_UPDATED: Lazy<Regex> = Lazy::new(|| Regex::new(r"<updated>([^<]*)</updated>").unwrap());
static FEED_CONTENT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?s)<content type="html">(.*?)</content>"#).unwrap());
static HTML_TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());

/// A dotted version number with an optional pre-release suffix.
///
/// Only the parts GitHub releases actually use are modelled: numeric core
/// segments plus an optional `-alpha.1` style suffix.  Build metadata after
/// `+` is ignored for ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    numbers: Vec<u64>,
    pre: Option<String>,
}

impl Version {
    /// Parses `v1.2.3`, `1.2.3`, `1.2.3-rc.1` and similar tags.
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        let text = text
            .strip_prefix('v')
            .or_else(|| text.strip_prefix('V'))
            .unwrap_or(text);
        if text.is_empty() {
            return None;
        }
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string())),
            None => (text, None),
        };
        let core = core.split('+').next().unwrap_or(core);
        let mut numbers = Vec::new();
        for part in core.split('.') {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() {
                return None;
            }
            numbers.push(digits.parse::<u64>().ok()?);
        }
        if numbers.is_empty() {
            return None;
        }
        Some(Self { numbers, pre })
    }

    /// Core segments without the pre-release suffix, for display and tests.
    pub fn core(&self) -> String {
        self.numbers
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let length = self.numbers.len().max(other.numbers.len());
        for index in 0..length {
            let left = self.numbers.get(index).copied().unwrap_or(0);
            let right = other.numbers.get(index).copied().unwrap_or(0);
            match left.cmp(&right) {
                Ordering::Equal => {}
                order => return order,
            }
        }
        match (&self.pre, &other.pre) {
            (None, None) => Ordering::Equal,
            // 1.0.0 is newer than 1.0.0-rc.1.
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(left), Some(right)) => left.cmp(right),
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let core = self.core();
        match &self.pre {
            Some(pre) => write!(formatter, "{core}-{pre}"),
            None => write!(formatter, "{core}"),
        }
    }
}

/// Where an update check currently stands.  Rendered in the settings page and
/// the global banner, so the variants stay coarse on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStage {
    /// Nothing checked yet, or the platform cannot self update.
    Idle,
    Checking,
    UpToDate,
    /// A newer release exists and an asset for this platform is available.
    Available,
    Downloading,
    Installing,
    Failed,
    /// Running on fnOS/Docker or an unknown CPU, where the binary is managed
    /// by the platform instead of the process itself.
    Unsupported,
}

impl UpdateStage {
    /// Stable identifier for the JSON API.
    pub fn key(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::UpToDate => "up_to_date",
            Self::Available => "available",
            Self::Downloading => "downloading",
            Self::Installing => "installing",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "未检查",
            Self::Checking => "检查中",
            Self::UpToDate => "已是最新",
            Self::Available => "有新版本",
            Self::Downloading => "下载中",
            Self::Installing => "安装中",
            Self::Failed => "检查失败",
            Self::Unsupported => "不支持在线更新",
        }
    }
}

/// Snapshot handed to the UI.  Cheap to clone, never holds the network client.
#[derive(Debug, Clone)]
pub struct UpdateStatus {
    pub stage: UpdateStage,
    pub current: String,
    pub latest: Option<String>,
    pub notes: String,
    pub html_url: Option<String>,
    pub checked_at: Option<String>,
    pub message: String,
    pub supported: bool,
}

impl UpdateStatus {
    fn initial(supported: bool) -> Self {
        Self {
            stage: if supported {
                UpdateStage::Idle
            } else {
                UpdateStage::Unsupported
            },
            current: APP_VERSION.to_string(),
            latest: None,
            notes: String::new(),
            html_url: None,
            checked_at: None,
            message: if supported {
                "尚未检查更新".to_string()
            } else {
                "当前部署方式不支持在线自动更新，请下载安装包手动升级".to_string()
            },
            supported,
        }
    }

    /// True when the banner should invite the user to update.
    pub fn has_update(&self) -> bool {
        matches!(
            self.stage,
            UpdateStage::Available | UpdateStage::Downloading | UpdateStage::Installing
        )
    }

    /// True when pressing "立即更新" can succeed.
    pub fn can_install(&self) -> bool {
        self.stage == UpdateStage::Available && self.supported
    }
}

#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub notes: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub asset: Option<ReleaseAsset>,
    pub checksum_url: Option<String>,
}

/// Detached GitHub payload; only the fields Flux Music uses are decoded.
#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// 解析 `releases.atom`，取第一条带版本号的 entry。
///
/// feed 里没有资产列表，因此安装包地址由 `tag + asset_name()` 拼出来；
/// 说明文字是转义过的 HTML，这里还原成纯文本供设置页直接展示。
fn parse_feed_release(repo: &str, xml: &str) -> Option<Release> {
    for entry in FEED_ENTRY.captures_iter(xml) {
        let body = entry.get(1).map(|value| value.as_str()).unwrap_or_default();
        let Some(id) = FEED_ID.captures(body).and_then(|c| c.get(1)) else {
            continue;
        };
        let tag = id
            .as_str()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let Some(version) = Version::parse(&tag) else {
            continue;
        };
        let html_url = FEED_LINK
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|value| value.as_str().to_string())
            .unwrap_or_default();
        let published_at = FEED_UPDATED
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|value| value.as_str().to_string());
        let notes = FEED_CONTENT
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|value| html_to_text(value.as_str()))
            .unwrap_or_default();
        let asset = asset_name().map(|name| ReleaseAsset {
            url: format!("https://github.com/{repo}/releases/download/{tag}/{name}"),
            name,
            size: 0,
        });
        let checksum_url = Some(format!(
            "https://github.com/{repo}/releases/download/{tag}/{CHECKSUM_ASSET}"
        ));
        return Some(Release {
            tag,
            version,
            notes,
            html_url,
            published_at,
            asset,
            checksum_url,
        });
    }
    None
}

/// 把 feed 里的 HTML 片段变成可直接放进 `<pre>` 的纯文本。
///
/// feed 里的正文整体被实体转义（`&lt;p&gt;`），所以要先还原实体，再换行、
/// 去标签，否则会原样留下 HTML 源码。
fn html_to_text(html: &str) -> String {
    let unescaped = html
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    let with_breaks = unescaped
        .replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n")
        .replace("</p>", "\n")
        .replace("</li>", "\n")
        .replace("</h1>", "\n")
        .replace("</h2>", "\n")
        .replace("</h3>", "\n");
    let stripped = HTML_TAG.replace_all(&with_breaks, "");
    stripped
        .lines()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 保证 `busy` 一定复位，避免异常路径把更新检查永久锁死。
struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, AtomicOrdering::SeqCst);
    }
}

/// 检查任务专用守卫：请求被浏览器/反向代理中断时 future 会被直接丢弃，
/// 这时 `fail()` 不会执行，状态会永远停在“检查中”。Drop 里把未完成的
/// 检查改成“检查失败”，用户下次进入设置页能看到可重试的提示。
struct CheckGuard<'a> {
    busy: &'a AtomicBool,
    status: &'a RwLock<UpdateStatus>,
}

impl Drop for CheckGuard<'_> {
    fn drop(&mut self) {
        {
            let mut status = self.status.write();
            if status.stage == UpdateStage::Checking {
                status.stage = UpdateStage::Failed;
                status.message = "更新检查被中断，请重试".to_string();
                status.checked_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
            }
        }
        self.busy.store(false, AtomicOrdering::SeqCst);
    }
}

/// Service that owns the check state, the background poller and the installer.
pub struct UpdateService {
    config: Arc<ConfigManager>,
    data_dir: PathBuf,
    client: reqwest::Client,
    status: RwLock<UpdateStatus>,
    release: RwLock<Option<Release>>,
    busy: AtomicBool,
    supported: bool,
}

impl std::fmt::Debug for UpdateService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UpdateService")
            .field("supported", &self.supported)
            .field("status", &self.status.read().stage)
            .finish()
    }
}

impl UpdateService {
    pub fn new(config: Arc<ConfigManager>, data_dir: PathBuf) -> Result<Self> {
        let network = config.snapshot().network;
        // 不设置整体超时：安装包有 20 MB 左右，15 秒总超时会让自动更新
        // 永远下载不完。元数据请求由调用处的 tokio timeout 限制，下载则
        // 只看“多久没收到数据”。
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(40))
            .user_agent(format!("flux-music/{APP_VERSION}"))
            .redirect(reqwest::redirect::Policy::limited(8));
        if !network.proxy.trim().is_empty() {
            let proxy = reqwest::Proxy::all(network.proxy.trim())
                .map_err(|error| AppError::config(format!("代理地址无效：{error}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|error| AppError::internal(format!("初始化更新客户端失败：{error}")))?;
        let supported = self_update_supported();
        Ok(Self {
            config,
            data_dir,
            client,
            status: RwLock::new(UpdateStatus::initial(supported)),
            release: RwLock::new(None),
            busy: AtomicBool::new(false),
            supported,
        })
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.read().clone()
    }

    pub fn supported(&self) -> bool {
        self.supported
    }

    /// 依次尝试的 GitHub 入口：默认先走加速节点，最后官方直连。
    /// 配置里填了前缀就只用自己的前缀；填 `direct` 可关闭加速。
    fn endpoints(&self) -> Vec<Endpoint> {
        let configured = self.config.snapshot().update.accelerator;
        let trimmed = configured.trim();
        let mut list = Vec::new();
        if trimmed.is_empty() {
            list.extend(ACCELERATORS.iter().map(|prefix| Endpoint::proxied(prefix)));
        } else if !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "direct" | "github" | "off" | "-"
        ) {
            let base = if trimmed.ends_with('/') {
                trimmed.to_string()
            } else {
                format!("{trimmed}/")
            };
            list.push(Endpoint::proxied(&base));
        }
        list.push(Endpoint::direct());
        list
    }

    /// Checks the newest GitHub release and updates the cached status.
    pub async fn check(&self) -> Result<UpdateStatus> {
        if self.busy.swap(true, AtomicOrdering::SeqCst) {
            return Err(AppError::bad_request("已有更新任务正在进行，请稍候"));
        }
        // 无论成功、失败、panic 还是请求中途被取消，都要复位 busy；
        // 被取消时还要把“检查中”改为失败，避免设置页永久卡住。
        let _guard = CheckGuard {
            busy: &self.busy,
            status: &self.status,
        };
        self.set_stage(UpdateStage::Checking, "正在检查最新版本…");
        let result = tokio::time::timeout(CHECK_BUDGET, self.fetch_latest()).await;
        match result {
            Ok(Ok(status)) => Ok(status),
            Ok(Err(error)) => {
                self.fail(error.user_message());
                Err(error)
            }
            Err(_) => {
                let message = format!(
                    "检查超时（{} 秒内没有完成），请检查网络或代理设置后重试",
                    CHECK_BUDGET.as_secs()
                );
                self.fail(message.clone());
                Err(AppError::integration(message))
            }
        }
    }

    /// Downloads and installs the checked release, then restarts the process.
    pub async fn install(&self) -> Result<()> {
        if !self.supported {
            return Err(AppError::unsupported(
                "当前部署方式不支持在线自动更新，请下载安装包手动升级",
            ));
        }
        if self.busy.swap(true, AtomicOrdering::SeqCst) {
            return Err(AppError::bad_request("已有更新任务正在进行，请稍候"));
        }
        let _guard = BusyGuard(&self.busy);
        let release = self.release.read().clone();
        let Some(release) = release else {
            return Err(AppError::bad_request("请先检查更新，确认有新版本后再安装"));
        };
        if release.asset.is_none() {
            return Err(AppError::unsupported(
                "该版本没有发布当前平台的安装包，请到发布页手动下载",
            ));
        }
        match self.download_and_apply(&release).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.fail(error.user_message());
                Err(error)
            }
        }
    }

    /// Starts the background poller.  A single loop keeps the cadence simple:
    /// check, optionally install, then sleep for the configured interval.
    pub fn spawn_background(self: &Arc<Self>) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                let update = service.config.snapshot().update;
                if update.auto_check {
                    match service.check().await {
                        Ok(status) => {
                            if status.can_install() && update.auto_update {
                                tracing::info!(
                                    latest = status.latest.as_deref().unwrap_or_default(),
                                    "检测到新版本，开始后台自动更新"
                                );
                                if let Err(error) = service.install().await {
                                    tracing::warn!(%error, "后台自动更新失败");
                                }
                            }
                        }
                        Err(error) => tracing::warn!(%error, "检查更新失败"),
                    }
                }
                let hours = update.check_interval_hours.clamp(1, 168);
                tokio::time::sleep(Duration::from_secs(hours * 3600)).await;
            }
        });
    }

    /// 先读 Atom feed（加速节点优先），再退回 GitHub API 直连。
    async fn fetch_latest(&self) -> Result<UpdateStatus> {
        let configured = self.config.snapshot().update.github_repo;
        let repo = if configured.trim().is_empty() {
            DEFAULT_REPOSITORY.to_string()
        } else {
            configured.trim().to_string()
        };
        let mut errors = Vec::new();
        match self.fetch_feed(&repo).await {
            Ok(release) => return self.apply_release(release),
            Err(error) => errors.push(format!("发布页：{}", error.user_message())),
        }
        match self.fetch_api(&repo).await {
            Ok(release) => return self.apply_release(release),
            Err(error) => errors.push(format!("GitHub API：{}", error.user_message())),
        }
        Err(AppError::integration(format!(
            "检查更新失败：{}",
            errors.join("；")
        )))
    }

    /// Reads `releases.atom` through every configured endpoint.  The feed only
    /// carries tags and notes, so asset URLs are rebuilt from the tag.
    async fn fetch_feed(&self, repo: &str) -> Result<Release> {
        let url = format!("https://github.com/{repo}/releases.atom");
        let mut errors = Vec::new();
        for endpoint in self.endpoints() {
            self.set_stage(
                UpdateStage::Checking,
                format!("正在通过{}检查最新版本…", endpoint.label),
            );
            let attempt = tokio::time::timeout(
                FEED_ATTEMPT_TIMEOUT,
                self.fetch_feed_once(&endpoint, &url, repo),
            )
            .await;
            match attempt {
                Ok(Ok(release)) => {
                    tracing::info!(endpoint = %endpoint.label, tag = %release.tag, "发布页检查成功");
                    return Ok(release);
                }
                Ok(Err(error)) => {
                    errors.push(format!("{}：{}", endpoint.label, error.user_message()))
                }
                Err(_) => errors.push(format!("{}：超时", endpoint.label)),
            }
            tracing::debug!(endpoint = %endpoint.label, "加速节点不可用，尝试下一个入口");
        }
        Err(AppError::integration(errors.join("；")))
    }

    async fn fetch_feed_once(&self, endpoint: &Endpoint, url: &str, repo: &str) -> Result<Release> {
        let response = self
            .client
            .get(endpoint.join(url))
            .header(reqwest::header::ACCEPT, "application/atom+xml")
            .send()
            .await
            .map_err(|error| {
                tracing::debug!(endpoint = %endpoint.label, %error, "发布页请求失败");
                AppError::integration("连接失败")
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::integration(format!("HTTP {}", status.as_u16())));
        }
        let body = response.text().await.map_err(|error| {
            tracing::debug!(endpoint = %endpoint.label, %error, "读取发布页失败");
            AppError::integration("读取响应失败")
        })?;
        parse_feed_release(repo, &body).ok_or_else(|| AppError::integration("发布页内容无法解析"))
    }

    /// Last resort: the GitHub REST API.  Kept because some networks can reach
    /// `api.github.com` while `github.com` pages are blocked.
    async fn fetch_api(&self, repo: &str) -> Result<Release> {
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        self.set_stage(
            UpdateStage::Checking,
            "加速渠道不可用，正在直连 GitHub API…",
        );
        let response = tokio::time::timeout(
            FEED_ATTEMPT_TIMEOUT,
            self.client
                .get(&url)
                .header("Accept", "application/vnd.github+json")
                .send(),
        )
        .await
        .map_err(|_| AppError::integration("超时"))?
        .map_err(|error| {
            tracing::debug!(%error, "GitHub API 请求失败");
            AppError::integration("连接失败")
        })?;
        let code = response.status();
        if code == reqwest::StatusCode::FORBIDDEN {
            return Err(AppError::integration(
                "GitHub 拒绝了请求（可能触发了频率限制），请稍后再试",
            ));
        }
        if !code.is_success() {
            return Err(AppError::integration(format!(
                "GitHub 返回 HTTP {}",
                code.as_u16()
            )));
        }
        let payload: GithubRelease = response
            .json()
            .await
            .map_err(|error| AppError::integration(format!("解析 GitHub 版本信息失败：{error}")))?;
        let Some(latest) = Version::parse(&payload.tag_name) else {
            return Err(AppError::internal(format!(
                "无法解析发布版本号：{}",
                payload.tag_name
            )));
        };
        let wanted = asset_name();
        let asset = wanted.as_ref().and_then(|name| {
            payload
                .assets
                .iter()
                .find(|asset| &asset.name == name)
                .map(|asset| ReleaseAsset {
                    name: asset.name.clone(),
                    url: asset.browser_download_url.clone(),
                    size: asset.size,
                })
        });
        let checksum_url = payload
            .assets
            .iter()
            .find(|asset| asset.name == CHECKSUM_ASSET)
            .map(|asset| asset.browser_download_url.clone());
        Ok(Release {
            tag: payload.tag_name.clone(),
            version: latest,
            notes: payload.body.unwrap_or_default(),
            html_url: payload.html_url.clone().unwrap_or_default(),
            published_at: payload.published_at.clone(),
            asset,
            checksum_url,
        })
    }

    fn apply_release(&self, release: Release) -> Result<UpdateStatus> {
        let latest = release.version.clone();
        let current = Version::parse(APP_VERSION)
            .ok_or_else(|| AppError::internal(format!("无法解析当前版本号：{APP_VERSION}")))?;
        if latest <= current {
            *self.release.write() = None;
            return Ok(self.commit_status(
                UpdateStage::UpToDate,
                Some(&release),
                format!("当前已是最新版本 v{current}"),
            ));
        }
        let message = if !self.supported {
            format!("发现新版本 v{latest}，当前部署方式请手动升级")
        } else if release.asset.is_some() {
            format!("发现新版本 v{latest}，可立即下载安装")
        } else {
            format!("发现新版本 v{latest}，但发布中没有当前平台的安装包")
        };
        let stage = if self.supported && release.asset.is_some() {
            UpdateStage::Available
        } else {
            UpdateStage::Unsupported
        };
        *self.release.write() = Some(release.clone());
        Ok(self.commit_status(stage, Some(&release), message))
    }

    fn commit_status(
        &self,
        stage: UpdateStage,
        release: Option<&Release>,
        message: String,
    ) -> UpdateStatus {
        let mut status = self.status.write();
        status.stage = stage;
        status.current = APP_VERSION.to_string();
        status.checked_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        status.message = message;
        if let Some(release) = release {
            status.latest = Some(release.version.to_string());
            status.notes = release.notes.clone();
            status.html_url = Some(release.html_url.clone()).filter(|url| !url.is_empty());
        }
        status.clone()
    }

    fn set_stage(&self, stage: UpdateStage, message: impl Into<String>) {
        let mut status = self.status.write();
        status.stage = stage;
        status.message = message.into();
    }

    fn fail(&self, message: String) {
        let mut status = self.status.write();
        status.stage = UpdateStage::Failed;
        status.message = message;
        status.checked_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
    }

    async fn download_and_apply(&self, release: &Release) -> Result<()> {
        let asset = release
            .asset
            .as_ref()
            .ok_or_else(|| AppError::unsupported("该版本没有当前平台的安装包"))?;
        let directory = self.data_dir.join("updates");
        std::fs::create_dir_all(&directory)?;
        let file_name = if cfg!(windows) {
            "flux_music.new.exe"
        } else {
            "flux_music.new"
        };
        let staged = directory.join(file_name);
        tracing::info!(asset = %asset.name, url = %asset.url, "开始下载新版本");
        let mut errors = Vec::new();
        let mut via = None;
        for endpoint in self.endpoints() {
            self.set_stage(
                UpdateStage::Downloading,
                format!("正在通过{}下载 {}…", endpoint.label, asset.name),
            );
            let attempt = tokio::time::timeout(
                ASSET_ATTEMPT_TIMEOUT,
                self.stream_asset(&endpoint, asset, &staged),
            )
            .await;
            match attempt {
                Ok(Ok(())) => {
                    via = Some(endpoint.label.clone());
                    break;
                }
                Ok(Err(error)) => {
                    errors.push(format!("{}：{}", endpoint.label, error.user_message()));
                }
                Err(_) => errors.push(format!("{}：超时", endpoint.label)),
            }
            let _ = std::fs::remove_file(&staged);
        }
        let Some(via) = via else {
            return Err(AppError::integration(format!(
                "下载安装包失败：{}",
                errors.join("；")
            )));
        };
        tracing::info!(%via, file = %staged.display(), "安装包下载完成，开始校验");
        if let Some(expected) = self.expected_checksum(release, &asset.name).await? {
            let bytes = std::fs::read(&staged)?;
            let actual = sha256_hex(&bytes);
            if actual != expected {
                let _ = std::fs::remove_file(&staged);
                return Err(AppError::integration(
                    "安装包校验失败，SHA256 与发布清单不一致，已取消更新",
                ));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        tracing::info!(file = %staged.display(), "新版本已下载完成，准备替换并重启");
        self.set_stage(UpdateStage::Installing, "新版本已下载完成，正在替换并重启…");
        self.restart_with(&staged)?;
        Ok(())
    }

    /// 从指定入口流式下载安装包，边写盘边更新“已下载/总大小”提示。
    async fn stream_asset(
        &self,
        endpoint: &Endpoint,
        asset: &ReleaseAsset,
        staged: &Path,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;

        let target = endpoint.join(&asset.url);
        let mut response = self
            .client
            .get(&target)
            .send()
            .await
            .map_err(|error| AppError::integration(format!("下载安装包失败：{error}")))?;
        if !response.status().is_success() {
            return Err(AppError::integration(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }
        let total = response.content_length().unwrap_or(asset.size);
        let mut file = tokio::fs::File::create(staged).await?;
        let mut downloaded: u64 = 0;
        let mut last_report = std::time::Instant::now();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| AppError::integration(format!("读取安装包失败：{error}")))?
        {
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            if last_report.elapsed() >= Duration::from_millis(500) {
                self.set_stage(
                    UpdateStage::Downloading,
                    format!(
                        "正在通过{}下载 {}（{} / {}）…",
                        endpoint.label,
                        asset.name,
                        human_size(downloaded),
                        human_size(total)
                    ),
                );
                last_report = std::time::Instant::now();
            }
        }
        file.flush().await?;
        drop(file);
        if downloaded < 1024 {
            return Err(AppError::integration("安装包内容异常（文件过小）"));
        }
        if total > 0 && downloaded != total {
            return Err(AppError::integration(format!(
                "安装包不完整（{} / {}）",
                human_size(downloaded),
                human_size(total)
            )));
        }
        Ok(())
    }

    async fn expected_checksum(&self, release: &Release, name: &str) -> Result<Option<String>> {
        let Some(url) = release.checksum_url.as_deref() else {
            tracing::warn!("发布中没有 SHA256SUMS，跳过安装包校验");
            return Ok(None);
        };
        for endpoint in self.endpoints() {
            let target = endpoint.join(url);
            let attempt = tokio::time::timeout(FEED_ATTEMPT_TIMEOUT, async {
                let response = self.client.get(&target).send().await?;
                if !response.status().is_success() {
                    return Ok::<Option<String>, reqwest::Error>(None);
                }
                let text = response.text().await?;
                Ok(checksum_for(&text, name))
            })
            .await;
            match attempt {
                Ok(Ok(Some(sum))) => return Ok(Some(sum)),
                Ok(Ok(None)) => continue,
                Ok(Err(error)) => {
                    tracing::warn!(%error, endpoint = %endpoint.label, "读取 SHA256SUMS 失败")
                }
                Err(_) => tracing::warn!(endpoint = %endpoint.label, "读取 SHA256SUMS 超时"),
            }
        }
        tracing::warn!("无法获取 SHA256SUMS，跳过安装包校验");
        Ok(None)
    }

    /// Writes the new binary next to the running executable and schedules a
    /// detached restart.  The caller exits the process shortly afterwards so
    /// the port is released before the replacement starts.
    fn restart_with(&self, staged: &Path) -> Result<()> {
        let executable = std::env::current_exe()
            .map_err(|error| AppError::internal(format!("无法定位当前可执行文件：{error}")))?;
        let arguments: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let log_path = self.data_dir.join("updates").join("restart.log");
        platform::schedule_restart(&executable, staged, &arguments, &log_path)?;
        tracing::info!(executable = %executable.display(), "已安排重启以完成更新");
        self.set_stage(UpdateStage::Installing, "服务正在重启以完成更新…");
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            std::process::exit(0);
        });
        Ok(())
    }
}

/// True when this process is allowed to replace its own binary.
pub fn self_update_supported() -> bool {
    if running_in_container() {
        return false;
    }
    if asset_name().is_none() {
        return false;
    }
    if crate::config::fnos::is_running_on_fnos() {
        // The fnOS app center does not expose an upgrade API that preserves
        // `var/`, so update the binary inside the package and let the package's
        // own `cmd/main restart` recreate the PID file. Only do this when the
        // package layout is actually present.
        return fnos_update_root().is_some();
    }
    true
}

/// Package root (`.../flux-music`) that owns `cmd/main`, either from the
/// app-center environment or from the running executable's location.
fn fnos_update_root() -> Option<std::path::PathBuf> {
    if let Some(root) = crate::config::fnos::package_root() {
        if root.join("cmd").join("main").is_file() {
            return Some(root);
        }
    }
    let executable = std::env::current_exe().ok()?;
    let root = executable.parent()?.parent()?.to_path_buf();
    root.join("cmd").join("main").is_file().then_some(root)
}

fn running_in_container() -> bool {
    Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
        || std::env::var_os("FLUX_MUSIC_IN_CONTAINER").is_some()
}

/// Name of the raw executable uploaded with each release, for example
/// `flux_music-linux-x86_64` or `flux_music-windows-x86_64.exe`.
pub fn asset_name() -> Option<String> {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        return None;
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        return None;
    };
    let suffix = if cfg!(target_os = "windows") {
        ".exe"
    } else {
        ""
    };
    Some(format!("flux_music-{os}-{arch}{suffix}"))
}

/// Extracts the checksum recorded for `asset_name` from a `sha256sum` file.
fn checksum_for(manifest: &str, asset_name: &str) -> Option<String> {
    for line in manifest.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(file) = parts.next() else {
            continue;
        };
        let file = file.trim_start_matches('*').trim_start_matches("./");
        if file == asset_name && hash.len() == 64 {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn human_size(bytes: u64) -> String {
    if bytes == 0 {
        "未知大小".to_string()
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes / 1024)
    }
}

#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

mod platform {
    use std::path::Path;

    use crate::error::{AppError, Result};

    /// Copies the staged binary over the running executable and launches a
    /// detached helper that restarts the service.
    #[cfg(unix)]
    pub fn schedule_restart(
        executable: &Path,
        staged: &Path,
        arguments: &[String],
        log_path: &Path,
    ) -> Result<()> {
        use std::{
            os::unix::fs::PermissionsExt,
            process::{Command, Stdio},
        };

        let directory = executable
            .parent()
            .ok_or_else(|| AppError::internal("无法定位可执行文件所在目录"))?;
        let pending = directory.join(".flux_music.update");
        std::fs::copy(staged, &pending)?;
        std::fs::set_permissions(&pending, std::fs::Permissions::from_mode(0o755))?;
        // Renaming over a running executable is allowed on Unix; the old
        // process keeps its own inode until it exits.
        std::fs::rename(&pending, executable)?;

        // On fnOS the process is supervised by the package's `cmd/main`, which
        // owns the PID file. Re-exec the binary directly would leave a stale
        // PID behind, so ask the package script to restart the service instead.
        if crate::config::fnos::is_running_on_fnos() {
            if let Some(root) = super::fnos_update_root() {
                let script = root.join("cmd").join("main");
                if script.is_file() {
                    let command_line = format!(
                        "sleep 2; exec {} restart >> {} 2>&1",
                        super::shell_quote(&script.to_string_lossy()),
                        super::shell_quote(&log_path.to_string_lossy())
                    );
                    Command::new("sh")
                        .arg("-c")
                        .arg(command_line)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|error| {
                            AppError::internal(format!("启动 fnOS 重启脚本失败：{error}"))
                        })?;
                    return Ok(());
                }
            }
        }

        let mut command_line = format!(
            "sleep 2; exec {}",
            super::shell_quote(&executable.to_string_lossy())
        );
        for argument in arguments {
            command_line.push(' ');
            command_line.push_str(&super::shell_quote(argument));
        }
        command_line.push_str(&format!(
            " >> {} 2>&1",
            super::shell_quote(&log_path.to_string_lossy())
        ));
        Command::new("sh")
            .arg("-c")
            .arg(command_line)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| AppError::internal(format!("启动重启脚本失败：{error}")))?;
        Ok(())
    }

    /// Windows refuses to replace a running executable, so a small batch file
    /// waits for this process to exit, swaps the binaries and starts the new
    /// one with the original arguments.
    #[cfg(windows)]
    pub fn schedule_restart(
        executable: &Path,
        staged: &Path,
        arguments: &[String],
        log_path: &Path,
    ) -> Result<()> {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };

        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let directory = executable
            .parent()
            .ok_or_else(|| AppError::internal("无法定位可执行文件目录"))?;
        let pending = directory.join("flux_music.update.exe");
        std::fs::copy(staged, &pending)?;
        let script = log_path
            .parent()
            .unwrap_or(directory)
            .join("flux_music_restart.cmd");
        let mut invocation = format!("start \"Flux Music\" \"{}\"", executable.display());
        for argument in arguments {
            invocation.push(' ');
            invocation.push('"');
            invocation.push_str(&argument.replace('"', ""));
            invocation.push('"');
        }
        let body = format!(
            "@echo off\r\n\
             setlocal\r\n\
             set tries=0\r\n\
             :wait\r\n\
             timeout /t 2 /nobreak >nul\r\n\
             move /y \"{executable}\" \"{executable}.old\" >nul 2>nul\r\n\
             if not errorlevel 1 goto ready\r\n\
             set /a tries+=1\r\n\
             if %tries% lss 20 goto wait\r\n\
             exit /b 1\r\n\
             :ready\r\n\
             move /y \"{pending}\" \"{executable}\" >nul\r\n\
             {invocation}\r\n\
             timeout /t 1 /nobreak >nul\r\n\
             del \"%~f0\" >nul 2>nul\r\n",
            executable = executable.display(),
            pending = pending.display(),
            invocation = invocation
        );
        std::fs::write(&script, body)?;
        Command::new("cmd")
            .arg("/C")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| AppError::internal(format!("启动更新脚本失败：{error}")))?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    pub fn schedule_restart(
        _executable: &Path,
        _staged: &Path,
        _arguments: &[String],
        _log_path: &Path,
    ) -> Result<()> {
        Err(AppError::unsupported("当前系统不支持在线自动更新"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_versions() {
        let current = Version::parse("1.0.0").expect("parse current");
        let newer = Version::parse("v1.2.3").expect("parse newer");
        assert!(newer > current);
        assert_eq!(Version::parse("1.0").expect("short").core(), "1.0");
        assert!(
            Version::parse("1.0.0").expect("stable")
                > Version::parse("1.0.0-rc.1").expect("pre-release")
        );
        assert!(Version::parse("not-a-version").is_none());
        assert!(Version::parse("v").is_none());
    }

    #[test]
    fn reads_checksums_for_the_requested_asset() {
        let linux = "a".repeat(64);
        let windows = "b".repeat(64);
        let manifest = format!(
            "{linux}  ./flux_music-linux-x86_64\n{windows} *flux_music-windows-x86_64.exe\n"
        );
        assert_eq!(
            checksum_for(&manifest, "flux_music-linux-x86_64"),
            Some(linux)
        );
        assert_eq!(
            checksum_for(&manifest, "flux_music-windows-x86_64.exe"),
            Some(windows)
        );
        assert_eq!(checksum_for(&manifest, "other"), None);
    }

    #[test]
    fn asset_name_matches_the_release_matrix() {
        let name = asset_name().expect("supported platform");
        assert!(name.starts_with("flux_music-"));
        if cfg!(windows) {
            assert!(name.ends_with(".exe"));
        }
    }

    #[test]
    fn sha256_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_atom_feed_release() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <updated>2026-12-07T13:07:19Z</updated>
  <entry>
    <id>tag:github.com,2008:Repository/1484173422/v1.0.3</id>
    <updated>2026-12-07T13:17:49Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/tttq/flux_music/releases/tag/v1.0.3"/>
    <title>Flux Music 1.0.3</title>
    <content type="html">&lt;p&gt;新增&amp;按钮&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1484173422/v1.0.2</id>
    <link rel="alternate" type="text/html" href="https://github.com/tttq/flux_music/releases/tag/v1.0.2"/>
    <content type="html">&lt;p&gt;old&lt;/p&gt;</content>
  </entry>
</feed>"#;
        let release = parse_feed_release("tttq/flux_music", feed).expect("release");
        assert_eq!(release.tag, "v1.0.3");
        assert_eq!(release.version.core(), "1.0.3");
        assert_eq!(
            release.html_url,
            "https://github.com/tttq/flux_music/releases/tag/v1.0.3"
        );
        assert_eq!(release.notes, "新增&按钮");
        assert_eq!(
            release.published_at.as_deref(),
            Some("2026-12-07T13:17:49Z")
        );
        let asset = release.asset.expect("asset url built from tag");
        assert!(asset.name.starts_with("flux_music-"));
        assert_eq!(
            asset.url,
            format!(
                "https://github.com/tttq/flux_music/releases/download/v1.0.3/{}",
                asset.name
            )
        );
        assert_eq!(
            release.checksum_url.as_deref(),
            Some("https://github.com/tttq/flux_music/releases/download/v1.0.3/SHA256SUMS")
        );
    }

    #[test]
    fn html_notes_become_plain_text() {
        let html = "<p>第一行<br />第二行</p><ul><li>条目 &quot;一&quot;</li></ul>";
        let text = html_to_text(html);
        assert_eq!(text, "第一行\n第二行\n条目 \"一\"");
        assert!(!text.contains('<'));
    }

    #[test]
    fn accelerator_prefixes_are_pure_concatenation() {
        let endpoint = Endpoint::proxied("https://gh-proxy.com/");
        assert_eq!(
            endpoint.join("https://github.com/a/b/releases.atom"),
            "https://gh-proxy.com/https://github.com/a/b/releases.atom"
        );
        assert_eq!(
            Endpoint::direct().join("https://github.com/a"),
            "https://github.com/a"
        );
    }
}
