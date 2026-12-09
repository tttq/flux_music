//! Provider selection, account rotation and multi-source fallback.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures_util::{
    future::BoxFuture,
    stream::{FuturesUnordered, StreamExt},
};
use parking_lot::{Mutex, RwLock};

use crate::{
    core::{
        track::normalize_for_match, AccountProfile, LyricInfo, MusicPlatform, Playlist,
        PlaylistSummary, Quality, StreamInfo, Track,
    },
    error::{AppError, Result},
    lx_runtime::LxMusicSource,
    providers::MusicProvider,
};

#[derive(Debug, Clone)]
pub struct AccountCookie {
    pub id: String,
    pub cookie: String,
    pub label: String,
}

/// 单个 LX 脚本的连续失败状态。批量下载时，一个已失效的脚本如果每次都
/// 陪着走到 6 秒超时，会让每首歌多等好几秒；冷却后直接跳过它。
#[derive(Debug, Default)]
struct SourceHealth {
    failures: u32,
    cooldown_until: Option<Instant>,
}

/// 单次取链的超时预算。脚本沙箱每次调用都会重新执行整个脚本，失效脚本
/// 只能靠超时兜底，预算必须明显小于一首歌的合理等待时间。
const LX_PROBE_TIMEOUT: Duration = Duration::from_secs(6);
/// 整个 track 的 LX 解析预算，超时后交给官方接口，避免为了一个失效脚本
/// 把一首歌卡上几分钟。
const LX_RESOLVE_BUDGET: Duration = Duration::from_secs(20);
const LX_PLAYBACK_BUDGET: Duration = Duration::from_secs(25);
/// 直接按平台 id 取链的阶段上限，剩下的预算留给搜索兜底。
const LX_DIRECT_PHASE: Duration = Duration::from_secs(10);
const LX_SEARCH_TIMEOUT: Duration = Duration::from_secs(8);
/// 搜索兜底时最多再试几个候选，候选之间的 ID 往往高度重复。
const LX_MAX_FALLBACK_CANDIDATES: usize = 3;
const LX_SOURCE_FAILURE_LIMIT: u32 = 2;
const LX_SOURCE_COOLDOWN: Duration = Duration::from_secs(300);

/// Supplies decrypted cookies and records successful usage.
#[async_trait]
pub trait CookieStore: Send + Sync {
    async fn acquire(&self, platform: MusicPlatform) -> Option<AccountCookie>;
    async fn report_success(&self, account_id: &str);
    /// Whether the selected account currently has a paid VIP membership.
    /// Ordinary accounts must not take priority over lossless LX sources.
    async fn is_vip(&self, _platform: MusicPlatform) -> bool {
        false
    }
}

pub struct ProviderManager {
    official: HashMap<MusicPlatform, Arc<dyn MusicProvider>>,
    lx_sources: RwLock<Vec<Arc<LxMusicSource>>>,
    cookies: Option<Arc<dyn CookieStore>>,
    min_interval: Duration,
    last_request: Mutex<Option<Instant>>,
    /// LX 脚本近期连续超时/报错的冷却状态，按脚本 id 记录。
    source_health: Mutex<HashMap<String, SourceHealth>>,
    /// When true a failed target quality may fall back exactly one step.
    allow_downgrade: bool,
    /// Probe a resolved URL with a tiny range request before returning it.
    /// LX sources frequently return stale or throttled URLs; without this the
    /// browser hangs on a dead stream instead of trying the next source.
    probe_streams: bool,
}

impl std::fmt::Debug for ProviderManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderManager")
            .field("official", &self.official.keys().collect::<Vec<_>>())
            .field("lx_sources", &self.lx_sources.read().len())
            .finish()
    }
}

impl ProviderManager {
    pub fn new(
        official: Vec<Arc<dyn MusicProvider>>,
        cookies: Option<Arc<dyn CookieStore>>,
        min_interval: Duration,
    ) -> Self {
        let official = official
            .into_iter()
            .map(|provider| (provider.platform(), provider))
            .collect();
        Self {
            official,
            lx_sources: RwLock::new(Vec::new()),
            cookies,
            min_interval,
            last_request: Mutex::new(None),
            source_health: Mutex::new(HashMap::new()),
            allow_downgrade: true,
            probe_streams: false,
        }
    }

    pub fn with_stream_probe(mut self, probe: bool) -> Self {
        self.probe_streams = probe;
        self
    }

    /// Controls the one-step quality fallback used when no source has the
    /// requested quality. Callers that require an exact quality pass `false`.
    pub fn with_downgrade(mut self, allow: bool) -> Self {
        self.allow_downgrade = allow;
        self
    }

    pub fn set_lx_sources(&self, sources: Vec<Arc<LxMusicSource>>) {
        // 脚本热更新后旧的失败记录不再可靠，重新给每个脚本一次机会。
        self.source_health.lock().clear();
        *self.lx_sources.write() = sources;
    }

    pub fn lx_sources(&self) -> Vec<Arc<LxMusicSource>> {
        self.lx_sources.read().clone()
    }

    /// 一个脚本连续失败后进入冷却，冷却期内不再参与取链和搜索。
    fn source_ready(&self, id: &str) -> bool {
        let now = Instant::now();
        let mut health = self.source_health.lock();
        if let Some(state) = health.get(id) {
            if let Some(until) = state.cooldown_until {
                if until > now {
                    return false;
                }
                // 冷却结束，重新计数。
                health.remove(id);
            }
        }
        true
    }

    fn note_source_result(&self, id: &str, ok: bool) {
        let mut health = self.source_health.lock();
        if ok {
            health.remove(id);
            return;
        }
        let state = health.entry(id.to_string()).or_default();
        state.failures = state.failures.saturating_add(1);
        if state.failures >= LX_SOURCE_FAILURE_LIMIT {
            state.cooldown_until = Some(Instant::now() + LX_SOURCE_COOLDOWN);
        }
    }

    /// 只有“超时”才算脚本不健康：脚本明确返回“没有这首歌”属于正常结果，
    /// 不能因此把它冷却，否则一个冷门歌单就能把可用音源全关掉。
    fn note_source_error(&self, id: &str, error: &AppError) {
        self.note_source_result(id, !error.user_message().contains("超时"));
    }

    fn has_ready_lx_source(&self) -> bool {
        self.lx_sources()
            .iter()
            .any(|source| source.supports_music_url() && self.source_ready(&source.id))
    }

    pub fn official_provider(&self, platform: MusicPlatform) -> Option<Arc<dyn MusicProvider>> {
        self.official.get(&platform).cloned()
    }

    async fn throttle(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let wait = {
            let last = self.last_request.lock();
            last.map(|last| self.min_interval.saturating_sub(last.elapsed()))
        };
        if let Some(wait) = wait {
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        *self.last_request.lock() = Some(Instant::now());
    }

    async fn acquire(&self, platform: MusicPlatform) -> Option<AccountCookie> {
        match &self.cookies {
            Some(store) => store.acquire(platform).await,
            None => None,
        }
    }

    async fn report_success(&self, lease: &Option<AccountCookie>) {
        if let (Some(store), Some(lease)) = (&self.cookies, lease) {
            store.report_success(&lease.id).await;
        }
    }

    /// Searches the requested platform, then another official platform, then
    /// every enabled LX source, in that order.
    pub async fn search(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<Vec<Track>> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("搜索关键词不能为空"));
        }
        let mut errors = Vec::new();

        // An explicit LX search should actually query LX scripts first. The
        // previous order returned NetEase results for `platform=LX`, making
        // every LX source look as if it had no search capability.
        if platform == MusicPlatform::Lx {
            match self.search_lx(keyword, page, limit).await {
                Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
                Ok(_) => {}
                Err(error) => errors.push(format!("LX 音源：{}", error.user_message())),
            }
        }

        if platform != MusicPlatform::Lx {
            if let Some(provider) = self.official_provider(platform) {
                let lease = self.acquire(platform).await;
                self.throttle().await;
                match provider
                    .search(
                        keyword,
                        page,
                        limit,
                        lease.as_ref().map(|item| item.cookie.as_str()),
                    )
                    .await
                {
                    Ok(tracks) if !tracks.is_empty() => {
                        self.report_success(&lease).await;
                        return Ok(tracks);
                    }
                    Ok(_) => errors.push(format!("{} 未搜索到结果", provider.name())),
                    Err(error) => {
                        errors.push(format!("{}：{}", provider.name(), error.user_message()))
                    }
                }
            }
        }

        for provider in self.official.values() {
            if provider.platform() == platform {
                continue;
            }
            self.throttle().await;
            match provider.search(keyword, page, limit, None).await {
                Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
                Ok(_) => {}
                Err(error) => errors.push(format!("{}：{}", provider.name(), error.user_message())),
            }
        }

        if platform != MusicPlatform::Lx {
            match self.search_lx(keyword, page, limit).await {
                Ok(tracks) if !tracks.is_empty() => Ok(tracks),
                Ok(_) => Err(AppError::provider(if errors.is_empty() {
                    "所有音源均未搜索到结果".to_string()
                } else {
                    format!("{}；LX 音源也无结果", errors.join("；"))
                })),
                Err(error) => {
                    errors.push(format!("LX 音源：{}", error.user_message()));
                    Err(AppError::provider(errors.join("；")))
                }
            }
        } else {
            Err(AppError::provider(if errors.is_empty() {
                "所有音源均未搜索到结果".to_string()
            } else {
                errors.join("；")
            }))
        }
    }

    /// 搜索联想里的高置信度原曲。只查指定平台，失败时返回空列表，不阻塞
    /// 普通搜索兜底。
    pub async fn search_top(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        limit: u32,
    ) -> Result<Vec<Track>> {
        let keyword = keyword.trim();
        if keyword.is_empty() || platform == MusicPlatform::Lx {
            return Ok(Vec::new());
        }
        let Some(provider) = self.official_provider(platform) else {
            return Ok(Vec::new());
        };
        let lease = self.acquire(platform).await;
        self.throttle().await;
        match provider
            .search_top(
                keyword,
                limit,
                lease.as_ref().map(|item| item.cookie.as_str()),
            )
            .await
        {
            Ok(tracks) => {
                if !tracks.is_empty() {
                    self.report_success(&lease).await;
                }
                Ok(tracks)
            }
            Err(error) => {
                tracing::warn!(
                    platform = platform.key(),
                    %error,
                    keyword,
                    "搜索联想原曲失败"
                );
                Ok(Vec::new())
            }
        }
    }

    /// Searches public playlists by name. Used by the search page's playlist
    /// mode; LX sources do not expose a public playlist directory.
    pub async fn search_playlists(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<Vec<PlaylistSummary>> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("歌单搜索关键词不能为空"));
        }
        if platform == MusicPlatform::Lx {
            return Err(AppError::Unsupported(
                "LX 音源不支持按歌单名搜索，请选择 QQ 音乐或网易云音乐".to_string(),
            ));
        }
        let mut errors = Vec::new();
        if let Some(provider) = self.official_provider(platform) {
            let lease = self.acquire(platform).await;
            self.throttle().await;
            match provider
                .search_playlists(
                    keyword,
                    page,
                    limit,
                    lease.as_ref().map(|item| item.cookie.as_str()),
                )
                .await
            {
                Ok(playlists) if !playlists.is_empty() => {
                    self.report_success(&lease).await;
                    return Ok(playlists);
                }
                Ok(_) => errors.push(format!("{} 未搜索到歌单", provider.name())),
                Err(error) => errors.push(format!("{}：{}", provider.name(), error.user_message())),
            }
        }
        for provider in self.official.values() {
            if provider.platform() == platform {
                continue;
            }
            self.throttle().await;
            match provider.search_playlists(keyword, page, limit, None).await {
                Ok(playlists) if !playlists.is_empty() => return Ok(playlists),
                Ok(_) => {}
                Err(error) => errors.push(format!("{}：{}", provider.name(), error.user_message())),
            }
        }
        Err(AppError::provider(if errors.is_empty() {
            "未搜索到歌单".to_string()
        } else {
            errors.join("；")
        }))
    }

    /// Searches exactly one platform without cross-platform fallback. Used by
    /// source diagnostics so a sample song always matches the LX source key.
    pub async fn search_platform(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<Vec<Track>> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::bad_request("搜索关键词不能为空"));
        }
        if platform == MusicPlatform::Lx {
            return self.search_lx(keyword, page, limit).await;
        }
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持搜索", platform.label())))?;
        let lease = self.acquire(platform).await;
        self.throttle().await;
        let tracks = provider
            .search(
                keyword,
                page,
                limit,
                lease.as_ref().map(|item| item.cookie.as_str()),
            )
            .await?;
        if !tracks.is_empty() {
            self.report_success(&lease).await;
        }
        Ok(tracks)
    }

    async fn search_lx(&self, keyword: &str, page: u32, limit: u32) -> Result<Vec<Track>> {
        let sources = self.lx_sources();
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let mut errors = Vec::new();
        for source in sources {
            if !source.supports_search() || !self.source_ready(&source.id) {
                continue;
            }
            match source.search(keyword, page, limit).await {
                Ok(tracks) if !tracks.is_empty() => return Ok(tracks),
                Ok(_) => {}
                Err(error) => errors.push(format!("{}：{}", source.name, error.user_message())),
            }
        }
        if errors.is_empty() {
            Ok(Vec::new())
        } else {
            Err(AppError::provider(errors.join("；")))
        }
    }

    /// Search every capable LX source in parallel and keep all candidates.
    /// Used when the original platform entry cannot be resolved directly.
    async fn search_lx_candidates(&self, keyword: &str, page: u32, limit: u32) -> Vec<Track> {
        let sources = self.lx_sources();
        let keyword = keyword.to_string();
        let mut searches = Vec::new();
        for source in sources {
            if !source.supports_search() || !self.source_ready(&source.id) {
                continue;
            }
            let keyword = keyword.clone();
            searches.push(async move {
                let id = source.id.clone();
                let name = source.name.clone();
                let result = match tokio::time::timeout(
                    LX_SEARCH_TIMEOUT,
                    source.search(&keyword, page, limit),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(AppError::provider("搜索超时")),
                };
                (id, name, result)
            });
        }
        let mut tracks = Vec::new();
        // Sources are independent sandboxes; searching them concurrently cuts
        // the per-song lookup from N × timeout to roughly one timeout.
        for (id, name, result) in futures_util::future::join_all(searches).await {
            match result {
                Ok(mut found) => {
                    self.note_source_result(&id, true);
                    tracks.append(&mut found);
                }
                Err(error) => {
                    self.note_source_error(&id, &error);
                    tracing::debug!(source = %name, %error, "LX 搜索候选失败");
                }
            }
        }
        tracks.sort_by(|left, right| {
            right
                .best_quality()
                .cmp(&left.best_quality())
                .then_with(|| left.title.cmp(&right.title))
        });
        tracks
    }

    fn lx_sources_for(
        &self,
        track: &Track,
        excluded_sources: &HashSet<String>,
    ) -> Vec<Arc<LxMusicSource>> {
        let sources = self.lx_sources();
        let mut preferred = Vec::new();
        let mut rest = Vec::new();
        let aliases = lx_source_keys(track.platform);
        for source in sources {
            if !source.supports_music_url() {
                continue;
            }
            if excluded_sources.iter().any(|value| {
                let value = value.strip_prefix("lx:").unwrap_or(value);
                value.eq_ignore_ascii_case(&source.source_key)
                    || value.eq_ignore_ascii_case(&source.id)
            }) {
                continue;
            }
            let key_matches = track
                .source_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&source.source_key));
            let platform_matches = aliases
                .iter()
                .any(|key| key.eq_ignore_ascii_case(&source.source_key));
            if key_matches || platform_matches {
                preferred.push(source);
            } else {
                rest.push(source);
            }
        }
        preferred.sort_by_key(|source| std::cmp::Reverse(source_quality(source)));
        rest.sort_by_key(|source| std::cmp::Reverse(source_quality(source)));
        preferred.extend(rest);
        // A single script usually exposes several source keys (wy, tx, kg…).
        // For one track only the key matching its platform is meaningful; the
        // other keys would run the same script again and mostly just add
        // timeouts. Keep the first (preferred) key per script.
        let mut seen_scripts = HashSet::new();
        preferred.retain(|source| seen_scripts.insert(source.id.clone()));
        preferred
    }

    fn resolved_stream(mut stream: StreamInfo, requested: Quality) -> Option<StreamInfo> {
        let actual = stream.detected_quality(requested);
        if let Some(actual) = actual {
            stream.quality = actual;
            if actual < requested {
                return None;
            }
        }
        Some(stream)
    }

    /// One LX source probe. Running a script needs a QuickJS runtime, so the
    /// caller keeps only a small window of these futures in flight instead of
    /// starting one runtime per source key (which can be dozens).
    fn lx_probe(
        source: Arc<LxMusicSource>,
        track: Track,
        candidate: Quality,
        label: String,
    ) -> BoxFuture<'static, (String, String, Result<StreamInfo>)> {
        Box::pin(async move {
            let id = source.id.clone();
            let result = match tokio::time::timeout(
                LX_PROBE_TIMEOUT,
                source.get_music_url(&track, candidate),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(AppError::provider("取链超时")),
            };
            (id, label, result)
        })
    }

    async fn resolve_lx_track(
        &self,
        track: &Track,
        quality: Quality,
        allow_deep_fallback: bool,
        excluded_sources: &HashSet<String>,
        deadline: Option<Instant>,
    ) -> Result<StreamInfo> {
        let sources: Vec<Arc<LxMusicSource>> = self
            .lx_sources_for(track, excluded_sources)
            .into_iter()
            .filter(|source| self.source_ready(&source.id))
            .collect();
        if sources.is_empty() {
            return Err(AppError::provider(
                "LX 音源暂不可用（连续超时，已临时跳过）",
            ));
        }
        let mut errors = Vec::new();
        // Try every source at the highest requested quality first. Only when
        // no source can provide it do we downgrade, so we never settle for a
        // lower bitrate from the first source while another source has FLAC.
        //
        // Sources are independent sandboxes, so probing a small window of
        // them concurrently turns a worst case of N × timeout into a few
        // timeouts. The first source that returns the requested quality wins
        // immediately; if it fails, the next source starts without waiting
        // for the rest of the window.
        const MAX_PARALLEL_SOURCE_PROBES: usize = 6;
        for candidate in quality_chain_mode(quality, self.allow_downgrade, allow_deep_fallback) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                errors.push("解析超时".to_string());
                break;
            }
            let mut eligible = sources
                .iter()
                .filter(|source| {
                    source.supported_qualities.is_empty()
                        || source.supported_qualities.contains(&candidate)
                })
                .cloned();
            let mut pending: FuturesUnordered<
                BoxFuture<'static, (String, String, Result<StreamInfo>)>,
            > = FuturesUnordered::new();
            for source in eligible.by_ref().take(MAX_PARALLEL_SOURCE_PROBES) {
                let label = format!("{} {}", source.source_key, candidate.label());
                pending.push(Self::lx_probe(source, track.clone(), candidate, label));
            }

            loop {
                let next = match deadline {
                    Some(deadline) => {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        match tokio::time::timeout(remaining, pending.next()).await {
                            Ok(next) => next,
                            Err(_) => {
                                errors.push(format!("{}：解析超时", candidate.label()));
                                return Err(AppError::provider(format!(
                                    "LX 音源解析超时：{}",
                                    errors.join("；")
                                )));
                            }
                        }
                    }
                    None => pending.next().await,
                };
                let Some((id, label, result)) = next else {
                    break;
                };
                match result {
                    Ok(stream) => match Self::resolved_stream(stream, candidate) {
                        Some(stream) => {
                            if !self.probe_streams || self.probe_stream(&stream).await {
                                self.note_source_result(&id, true);
                                return Ok(stream);
                            }
                            // 脚本能出链，只是这个地址访问不了，不算脚本失效。
                            errors.push(format!("{label}：地址不可访问"));
                        }
                        None => {
                            // 脚本能出链，只是没有目标音质，说明脚本本身健康。
                            self.note_source_result(&id, true);
                            errors.push(format!("{label}：实际音质低于目标"));
                        }
                    },
                    Err(error) => {
                        self.note_source_error(&id, &error);
                        errors.push(format!("{label}：{}", error.user_message()));
                    }
                }
                if let Some(source) = eligible.next() {
                    let label = format!("{} {}", source.source_key, candidate.label());
                    pending.push(Self::lx_probe(source, track.clone(), candidate, label));
                }
            }
        }
        Err(AppError::provider(format!(
            "所有 LX 音源均未返回播放地址：{}",
            errors.join("；")
        )))
    }

    async fn resolve_lx_fallback(
        &self,
        track: &Track,
        quality: Quality,
        allow_deep_fallback: bool,
        excluded_sources: &HashSet<String>,
        budget: Duration,
    ) -> Result<StreamInfo> {
        let deadline = Instant::now() + budget;
        // 直接按平台 id 取链通常一步到位；给它一个独立的时间片，避免搜索
        // 兜底完全没有机会执行。
        let direct_deadline = deadline.min(Instant::now() + LX_DIRECT_PHASE);
        if let Ok(stream) = self
            .resolve_lx_track(
                track,
                quality,
                allow_deep_fallback,
                excluded_sources,
                Some(direct_deadline),
            )
            .await
        {
            return Ok(stream);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(AppError::provider("LX 音源解析超时"));
        }

        let keyword = format!("{} {}", track.title, track.artist);
        let mut candidates =
            match tokio::time::timeout(remaining, self.search_lx_candidates(&keyword, 1, 10)).await
            {
                Ok(candidates) => candidates,
                Err(_) => return Err(AppError::provider("LX 音源搜索超时")),
            };
        // Some LX search implementations reject the combined "title artist"
        // shape; retry with the title alone only when the first lookup found
        // nothing, so a normal exact search is not duplicated.
        if candidates.is_empty() && !track.title.trim().is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                if let Ok(found) = tokio::time::timeout(
                    remaining,
                    self.search_lx_candidates(track.title.trim(), 1, 10),
                )
                .await
                {
                    candidates = found;
                }
            }
        }
        let match_key = track.match_key();
        let mut ordered = candidates
            .iter()
            .filter(|item| item.match_key() == match_key)
            .cloned()
            .collect::<Vec<_>>();
        ordered.extend(
            candidates
                .into_iter()
                .filter(|item| item.match_key() != match_key),
        );
        let mut errors = Vec::new();
        // 搜索结果里同一首歌经常重复出现，只再试前几个候选，避免每个候选
        // 都把整组脚本重新跑一遍。
        for candidate in ordered.into_iter().take(LX_MAX_FALLBACK_CANDIDATES) {
            if Instant::now() >= deadline {
                errors.push("候选解析超时".to_string());
                break;
            }
            match self
                .resolve_lx_track(
                    &candidate,
                    quality,
                    allow_deep_fallback,
                    excluded_sources,
                    Some(deadline),
                )
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(error) => errors.push(format!("{}：{}", candidate.title, error.user_message())),
            }
        }
        Err(AppError::provider(if errors.is_empty() {
            "LX 音源没有找到可用的播放地址".to_string()
        } else {
            errors.join("；")
        }))
    }

    fn find_lx_source(&self, track: &Track) -> Option<Arc<LxMusicSource>> {
        let sources = self.lx_sources();
        if let Some(source_id) = &track.source_id {
            if let Some(source) = sources
                .iter()
                .find(|source| source.source_key.eq_ignore_ascii_case(source_id))
            {
                return Some(source.clone());
            }
        }
        self.lx_sources_for(track, &HashSet::new())
            .into_iter()
            .next()
    }

    async fn resolve_official(
        &self,
        provider: &Arc<dyn MusicProvider>,
        track: &Track,
        quality: Quality,
        lease: Option<&AccountCookie>,
        allow_deep_fallback: bool,
    ) -> Result<StreamInfo> {
        let cookie = lease.map(|item| item.cookie.as_str());
        let mut last_error = None;
        for candidate in quality_chain_mode(quality, self.allow_downgrade, allow_deep_fallback) {
            self.throttle().await;
            match provider.get_music_url(track, candidate, cookie).await {
                Ok(stream) => {
                    let stream = match Self::resolved_stream(stream, candidate) {
                        Some(stream) => stream,
                        None => {
                            last_error = Some(AppError::provider(format!(
                                "{} 返回的实际音质低于目标",
                                candidate.label()
                            )));
                            continue;
                        }
                    };
                    if !self.probe_streams || self.probe_stream(&stream).await {
                        return Ok(stream);
                    }
                    last_error = Some(AppError::provider(format!(
                        "{} 返回的播放地址不可访问",
                        candidate.label()
                    )));
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| AppError::provider("官方音源未返回播放地址")))
    }

    /// A tiny range request proves that an upstream URL is actually reachable
    /// before the browser is pointed at it. Stale LX URLs can otherwise make
    /// playback hang indefinitely.
    async fn probe_stream(&self, stream: &StreamInfo) -> bool {
        static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        let client = CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default()
        });
        let mut request = client
            .get(&stream.url)
            .header(reqwest::header::RANGE, "bytes=0-0");
        for (name, value) in &stream.headers {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(response) => response.status().is_success() || response.status().as_u16() == 416,
            Err(_) => false,
        }
    }

    pub async fn get_music_url(&self, track: &Track, quality: Quality) -> Result<StreamInfo> {
        self.get_music_url_mode(track, quality, false, &HashSet::new())
            .await
    }

    /// Download retries use this variant so a source that already produced a
    /// stalled stream is skipped instead of being selected again.
    pub async fn get_music_url_excluding(
        &self,
        track: &Track,
        quality: Quality,
        excluded_sources: &HashSet<String>,
    ) -> Result<StreamInfo> {
        self.get_music_url_mode(track, quality, false, excluded_sources)
            .await
    }

    /// Number of distinct download sources (official + one key per LX script)
    /// available for a track. The scheduler uses it as the upper bound when a
    /// 10-minute download timeout forces a fresh resolution.
    pub fn download_source_limit(&self, track: &Track) -> usize {
        self.lx_sources_for(track, &HashSet::new()).len() + 2
    }

    /// Playback may fall through every quality when the requested one is not
    /// available. Downloads deliberately keep the one-step downgrade policy.
    ///
    /// Playback source order is: local library (handled before this method),
    /// QQ Music VIP, NetEase Cloud VIP, LX source fallback, then the track's
    /// own official endpoint as an emergency fallback.
    pub async fn get_music_url_playback(
        &self,
        track: &Track,
        quality: Quality,
    ) -> Result<StreamInfo> {
        let mut errors = Vec::new();

        for platform in [MusicPlatform::QQMusic, MusicPlatform::Netease] {
            let Some(lease) = self.acquire(platform).await else {
                continue;
            };
            let vip = match self.cookies.as_ref() {
                Some(cookies) => cookies.is_vip(platform).await,
                None => false,
            };
            if !vip {
                continue;
            }
            let Some(provider) = self.official_provider(platform) else {
                continue;
            };
            let candidate = if track.platform == platform {
                track.clone()
            } else {
                match self.find_matching_platform_track(platform, track).await {
                    Ok(Some(candidate)) => candidate,
                    Ok(None) => {
                        errors.push(format!("{} VIP：未找到同一首歌", platform.label()));
                        continue;
                    }
                    Err(error) => {
                        errors.push(format!(
                            "{} VIP 搜索：{}",
                            platform.label(),
                            error.user_message()
                        ));
                        continue;
                    }
                }
            };
            match self
                .resolve_official(&provider, &candidate, quality, Some(&lease), true)
                .await
            {
                Ok(stream) => {
                    self.report_success(&Some(lease)).await;
                    return Ok(stream);
                }
                Err(error) => errors.push(format!(
                    "{} VIP：{}",
                    platform.label(),
                    error.user_message()
                )),
            }
        }

        if self.has_ready_lx_source() {
            match self
                .resolve_lx_fallback(track, quality, true, &HashSet::new(), LX_PLAYBACK_BUDGET)
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(error) => errors.push(format!("LX 音源：{}", error.user_message())),
            }
        } else {
            errors.push("LX 音源暂不可用（连续超时，已临时跳过）".to_string());
        }

        // If neither VIP account could play the song, keep the previous
        // anonymous/non-VIP endpoint as a last resort after LX.
        if track.platform != MusicPlatform::Lx {
            if let Some(provider) = self.official_provider(track.platform) {
                let lease = self.acquire(track.platform).await;
                match self
                    .resolve_official(&provider, track, quality, lease.as_ref(), true)
                    .await
                {
                    Ok(stream) => {
                        if let Some(lease) = lease.as_ref() {
                            self.report_success(&Some(lease.clone())).await;
                        }
                        return Ok(stream);
                    }
                    Err(error) => errors.push(format!("官方接口：{}", error.user_message())),
                }
            }
        }

        // The track's own platform can be VIP-only or geo-restricted. Try the
        // other official platform anonymously before giving up; this keeps
        // most playlist/search playback working without a paid account.
        let cross_platform = match track.platform {
            MusicPlatform::QQMusic => Some(MusicPlatform::Netease),
            MusicPlatform::Netease => Some(MusicPlatform::QQMusic),
            _ => None,
        };
        if let Some(platform) = cross_platform {
            if let Some(provider) = self.official_provider(platform) {
                match self.find_matching_platform_track(platform, track).await {
                    Ok(Some(candidate)) => {
                        let lease = self.acquire(platform).await;
                        match self
                            .resolve_official(&provider, &candidate, quality, lease.as_ref(), true)
                            .await
                        {
                            Ok(stream) => {
                                if let Some(lease) = lease.as_ref() {
                                    self.report_success(&Some(lease.clone())).await;
                                }
                                return Ok(stream);
                            }
                            Err(error) => errors.push(format!(
                                "{} 跨平台：{}",
                                platform.label(),
                                error.user_message()
                            )),
                        }
                    }
                    Ok(None) => errors.push(format!("{} 跨平台：未找到同一首歌", platform.label())),
                    Err(error) => errors.push(format!(
                        "{} 跨平台搜索：{}",
                        platform.label(),
                        error.user_message()
                    )),
                }
            }
        }

        Err(AppError::provider(if errors.is_empty() {
            "没有可用的音源".to_string()
        } else {
            format!("无法获取播放地址：{}", errors.join("；"))
        }))
    }

    /// Finds the same song on another platform for the cross-platform VIP
    /// attempts. Only a normalized title/artist match is accepted, so a
    /// different song with a similar search result can never be played.
    async fn find_matching_platform_track(
        &self,
        platform: MusicPlatform,
        track: &Track,
    ) -> Result<Option<Track>> {
        let keyword = format!("{} {}", track.title, track.artist);
        let mut candidates = self.search_platform(platform, &keyword, 1, 10).await?;
        if !candidates
            .iter()
            .any(|candidate| same_song(candidate, track))
            && !track.title.trim().is_empty()
        {
            candidates = self
                .search_platform(platform, track.title.trim(), 1, 10)
                .await?;
        }
        Ok(candidates
            .into_iter()
            .find(|candidate| same_song(candidate, track)))
    }

    async fn get_music_url_mode(
        &self,
        track: &Track,
        quality: Quality,
        allow_deep_fallback: bool,
        excluded_sources: &HashSet<String>,
    ) -> Result<StreamInfo> {
        if track.platform == MusicPlatform::Lx {
            let deadline = Instant::now() + LX_RESOLVE_BUDGET;
            return self
                .resolve_lx_track(
                    track,
                    quality,
                    allow_deep_fallback,
                    excluded_sources,
                    Some(deadline),
                )
                .await;
        }

        let provider = self.official_provider(track.platform);
        let lease = self.acquire(track.platform).await;
        let vip = match (lease.as_ref(), self.cookies.as_ref()) {
            (Some(_), Some(cookies)) => cookies.is_vip(track.platform).await,
            _ => false,
        };
        let mut errors = Vec::new();

        // Only a paid VIP account outranks lossless LX sources. A normal
        // logged-in account still uses its cookie as a fallback, but LX is
        // attempted first so playback is not limited to the account's tier.
        if vip && !official_source_excluded(track.platform, excluded_sources) {
            if let (Some(provider), Some(lease)) = (provider.as_ref(), lease.as_ref()) {
                match self
                    .resolve_official(provider, track, quality, Some(lease), allow_deep_fallback)
                    .await
                {
                    Ok(stream) => {
                        self.report_success(&Some(lease.clone())).await;
                        return Ok(stream);
                    }
                    Err(error) => {
                        errors.push(format!("官方 VIP 音源：{}", error.user_message()));
                    }
                }
            }
        }

        if self.has_ready_lx_source() {
            match self
                .resolve_lx_fallback(
                    track,
                    quality,
                    allow_deep_fallback,
                    excluded_sources,
                    LX_RESOLVE_BUDGET,
                )
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(error) => errors.push(format!("LX 音源：{}", error.user_message())),
            }
        } else {
            errors.push("LX 音源暂不可用（连续超时，已临时跳过）".to_string());
        }

        // Non-VIP accounts and anonymous playback fall back to the official
        // endpoint. VIP was already attempted above, so avoid a second try.
        if !vip && !official_source_excluded(track.platform, excluded_sources) {
            if let Some(provider) = provider {
                match self
                    .resolve_official(
                        &provider,
                        track,
                        quality,
                        lease.as_ref(),
                        allow_deep_fallback,
                    )
                    .await
                {
                    Ok(stream) => {
                        if let Some(lease) = lease.as_ref() {
                            self.report_success(&Some(lease.clone())).await;
                        }
                        return Ok(stream);
                    }
                    Err(error) => errors.push(format!("官方接口：{}", error.user_message())),
                }
            }
        }

        Err(AppError::provider(if errors.is_empty() {
            "没有可用的音源".to_string()
        } else {
            format!("无法获取播放地址：{}", errors.join("；"))
        }))
    }

    pub async fn get_lyric(&self, track: &Track) -> Result<LyricInfo> {
        if track.platform == MusicPlatform::Lx {
            let source = self
                .find_lx_source(track)
                .ok_or_else(|| AppError::provider("没有可用的 LX 音源"))?;
            return source.get_lyric(track).await;
        }
        if let Some(provider) = self.official_provider(track.platform) {
            let lease = self.acquire(track.platform).await;
            match provider
                .get_lyric(track, lease.as_ref().map(|item| item.cookie.as_str()))
                .await
            {
                Ok(lyric) if !lyric.text.trim().is_empty() => return Ok(lyric),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        let keyword = format!("{} {}", track.title, track.artist);
        if let Ok(tracks) = self.search_lx(&keyword, 1, 5).await {
            if let Some(found) = tracks.first() {
                if let Some(source) = self.find_lx_source(found) {
                    return source.get_lyric(found).await;
                }
            }
        }
        Err(AppError::provider("无法获取歌词"))
    }

    pub async fn get_pic(&self, track: &Track) -> Result<Option<String>> {
        if let Some(cover) = &track.cover_url {
            return Ok(Some(cover.clone()));
        }
        if track.platform == MusicPlatform::Lx {
            let source = self
                .find_lx_source(track)
                .ok_or_else(|| AppError::provider("没有可用的 LX 音源"))?;
            return source.get_pic(track).await;
        }
        if let Some(provider) = self.official_provider(track.platform) {
            let lease = self.acquire(track.platform).await;
            if let Ok(Some(pic)) = provider
                .get_pic(track, lease.as_ref().map(|item| item.cookie.as_str()))
                .await
            {
                return Ok(Some(pic));
            }
        }
        Ok(None)
    }

    pub async fn playlist_detail(&self, platform: MusicPlatform, id: &str) -> Result<Playlist> {
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持歌单读取", platform.label())))?;
        let lease = self.acquire(platform).await;
        self.throttle().await;
        provider
            .playlist_detail(id, lease.as_ref().map(|item| item.cookie.as_str()))
            .await
    }

    /// Reads a platform profile directly from a cookie before the account is
    /// persisted.
    pub async fn profile_for_cookie(
        &self,
        platform: MusicPlatform,
        cookie: &str,
    ) -> Result<AccountProfile> {
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持账号资料", platform.label())))?;
        self.throttle().await;
        provider.account_profile(Some(cookie)).await
    }

    pub async fn account_profile(&self, platform: MusicPlatform) -> Result<AccountProfile> {
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持账号资料", platform.label())))?;
        let lease = self.acquire(platform).await;
        self.throttle().await;
        let profile = provider
            .account_profile(lease.as_ref().map(|item| item.cookie.as_str()))
            .await?;
        self.report_success(&lease).await;
        Ok(profile)
    }

    pub async fn account_playlists(&self, platform: MusicPlatform) -> Result<Vec<PlaylistSummary>> {
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持账号歌单", platform.label())))?;
        let lease = self.acquire(platform).await;
        self.throttle().await;
        let lists = provider
            .account_playlists(lease.as_ref().map(|item| item.cookie.as_str()))
            .await?;
        self.report_success(&lease).await;
        Ok(lists)
    }

    pub async fn tracks_by_ids(
        &self,
        platform: MusicPlatform,
        ids: &[String],
    ) -> Result<Vec<Track>> {
        let provider = self
            .official_provider(platform)
            .ok_or_else(|| AppError::Unsupported(format!("{} 不支持批量歌曲", platform.label())))?;
        let lease = self.acquire(platform).await;
        self.throttle().await;
        let tracks = provider
            .tracks_by_ids(ids, lease.as_ref().map(|item| item.cookie.as_str()))
            .await?;
        self.report_success(&lease).await;
        Ok(tracks)
    }

    /// Platform daily recommendation; falls back to a chart playlist for
    /// NetEase when the personalised endpoint is unavailable.
    pub async fn daily_recommend(&self, platform: MusicPlatform) -> Result<Vec<Track>> {
        if let Some(provider) = self.official_provider(platform) {
            let lease = self.acquire(platform).await;
            self.throttle().await;
            match provider
                .daily_recommend(lease.as_ref().map(|item| item.cookie.as_str()))
                .await
            {
                Ok(tracks) if !tracks.is_empty() => {
                    self.report_success(&lease).await;
                    return Ok(tracks);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "每日推荐接口失败，尝试榜单回退");
                }
            }
            if platform == MusicPlatform::Netease {
                let playlist = self.playlist_detail(platform, "3778678").await?;
                return Ok(playlist.tracks);
            }
        }
        let keyword = "每日推荐";
        self.search(platform, keyword, 1, 100).await
    }

    pub async fn chart_tracks(
        &self,
        platform: MusicPlatform,
        chart_name: &str,
    ) -> Result<Vec<Track>> {
        let chart_name = chart_name.trim();
        if platform == MusicPlatform::Netease {
            let id = match chart_name {
                "新歌榜" => Some("3779629"),
                "飙升榜" => Some("19723756"),
                "原创榜" => Some("2884035"),
                "热歌榜" | "" => Some("3778678"),
                other => NETEASE_CHARTS
                    .iter()
                    .find(|(name, _)| *name == other)
                    .map(|(_, id)| *id),
            };
            if let Some(id) = id {
                return Ok(self.playlist_detail(platform, id).await?.tracks);
            }
        }
        if platform == MusicPlatform::QQMusic {
            // QQ 榜单不是普通歌单：热歌 26 / 新歌 27 / 飙升 62 / 流行指数 4。
            // 以前这里直接回退到搜索“热歌榜”三个字，下载到的当然不是榜单歌曲。
            let name = chart_name
                .strip_prefix("QQ 音乐")
                .or_else(|| chart_name.strip_prefix("QQ音乐"))
                .unwrap_or(chart_name)
                .trim();
            let id = match name {
                "热歌榜" | "热歌" | "" => Some("26"),
                "新歌榜" | "新歌" => Some("27"),
                "飙升榜" | "飙升" => Some("62"),
                "流行指数榜" | "流行榜" | "流行指数" => Some("4"),
                "26" | "27" | "62" | "4" => Some(name),
                _ => None,
            };
            if let Some(id) = id {
                return Ok(self.playlist_detail(platform, id).await?.tracks);
            }
        }
        self.search(platform, chart_name, 1, 100).await
    }
}

const NETEASE_CHARTS: &[(&str, &str)] = &[
    ("热歌榜", "3778678"),
    ("新歌榜", "3779629"),
    ("飙升榜", "19723756"),
    ("原创榜", "2884035"),
];

fn source_quality(source: &LxMusicSource) -> Quality {
    source
        .supported_qualities
        .iter()
        .copied()
        .max()
        .unwrap_or(Quality::Standard)
}

/// Conservative cross-platform song match: title must be identical after
/// normalization, artists must overlap, and durations must not be wildly
/// different. This prevents a VIP account on another platform from playing a
/// karaoke/live/cover version that merely ranked first in search.
fn same_song(left: &Track, right: &Track) -> bool {
    let left_title = normalize_for_match(&left.title);
    let right_title = normalize_for_match(&right.title);
    if left_title.is_empty() || left_title != right_title {
        return false;
    }
    let left_artist = normalize_for_match(&left.artist);
    let right_artist = normalize_for_match(&right.artist);
    let artist_matches = !left_artist.is_empty()
        && !right_artist.is_empty()
        && (left_artist == right_artist
            || left_artist.contains(&right_artist)
            || right_artist.contains(&left_artist));
    if !artist_matches {
        return false;
    }
    if left.duration_secs > 0
        && right.duration_secs > 0
        && left.duration_secs.abs_diff(right.duration_secs) > 25
    {
        return false;
    }
    true
}

fn official_source_excluded(platform: MusicPlatform, excluded_sources: &HashSet<String>) -> bool {
    let official = match platform {
        MusicPlatform::Netease => "netease",
        MusicPlatform::QQMusic => "qq",
        MusicPlatform::Lx => return false,
    };
    excluded_sources.iter().any(|value| {
        value.eq_ignore_ascii_case(official)
            || value.eq_ignore_ascii_case(&format!("official:{official}"))
    })
}

fn lx_source_keys(platform: MusicPlatform) -> &'static [&'static str] {
    match platform {
        MusicPlatform::Netease => &["wy", "wyy", "netease", "163"],
        MusicPlatform::QQMusic => &["tx", "qq", "qqmusic"],
        MusicPlatform::Lx => &[],
    }
}

fn quality_chain(quality: Quality, allow_downgrade: bool) -> Vec<Quality> {
    let mut chain = vec![quality];
    if allow_downgrade {
        if let Some(next) = quality.one_step_down() {
            chain.push(next);
        }
    }
    chain
}

fn quality_chain_mode(
    quality: Quality,
    allow_downgrade: bool,
    allow_deep_fallback: bool,
) -> Vec<Quality> {
    if !allow_deep_fallback {
        return quality_chain(quality, allow_downgrade);
    }
    let mut chain = vec![quality];
    let mut current = quality;
    while let Some(next) = current.one_step_down() {
        chain.push(next);
        current = next;
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lx_runtime::{LxRuntime, ScriptRuntimeInfo};
    use crate::providers::http::Headers;
    use serde_json::Value;

    #[derive(Debug)]
    struct MockProvider {
        platform: MusicPlatform,
        search_error: bool,
        fail_lossless: bool,
    }

    #[async_trait]
    impl MusicProvider for MockProvider {
        fn name(&self) -> &str {
            "mock"
        }

        fn platform(&self) -> MusicPlatform {
            self.platform
        }

        async fn search(
            &self,
            _keyword: &str,
            _page: u32,
            _limit: u32,
            _cookie: Option<&str>,
        ) -> Result<Vec<Track>> {
            if self.search_error {
                Err(AppError::provider("boom"))
            } else {
                Ok(vec![Track::new("1", self.platform, "晴天", "周杰伦")])
            }
        }

        async fn get_music_url(
            &self,
            _track: &Track,
            quality: Quality,
            _cookie: Option<&str>,
        ) -> Result<StreamInfo> {
            if self.fail_lossless && quality >= Quality::Lossless {
                return Err(AppError::provider("vip required"));
            }
            Ok(StreamInfo::new(
                "https://example.com/a.mp3".to_string(),
                quality,
                "mock",
            ))
        }

        async fn get_lyric(&self, _track: &Track, _cookie: Option<&str>) -> Result<LyricInfo> {
            Ok(LyricInfo {
                text: "[00:00]mock".to_string(),
                translated: None,
            })
        }

        async fn get_pic(&self, _track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
            Ok(Some("https://example.com/p.jpg".to_string()))
        }

        async fn playlist_detail(&self, _id: &str, _cookie: Option<&str>) -> Result<Playlist> {
            Err(AppError::provider("not used"))
        }
    }

    #[derive(Debug)]
    struct PriorityProvider {
        platform: MusicPlatform,
        source: &'static str,
    }

    #[async_trait]
    impl MusicProvider for PriorityProvider {
        fn name(&self) -> &str {
            self.source
        }

        fn platform(&self) -> MusicPlatform {
            self.platform
        }

        async fn search(
            &self,
            _keyword: &str,
            _page: u32,
            _limit: u32,
            _cookie: Option<&str>,
        ) -> Result<Vec<Track>> {
            Ok(vec![
                Track::new("same", self.platform, "晴天", "周杰伦").with_duration(269)
            ])
        }

        async fn get_music_url(
            &self,
            _track: &Track,
            quality: Quality,
            _cookie: Option<&str>,
        ) -> Result<StreamInfo> {
            Ok(StreamInfo::new(
                format!("https://example.com/{}.flac", self.source),
                quality,
                self.source,
            ))
        }

        async fn get_lyric(&self, _track: &Track, _cookie: Option<&str>) -> Result<LyricInfo> {
            Ok(LyricInfo::default())
        }

        async fn get_pic(&self, _track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
            Ok(None)
        }

        async fn playlist_detail(&self, _id: &str, _cookie: Option<&str>) -> Result<Playlist> {
            Err(AppError::provider("not used"))
        }
    }

    #[tokio::test]
    async fn playback_tries_qq_vip_before_netease_vip() {
        let manager = ProviderManager::new(
            vec![
                Arc::new(PriorityProvider {
                    platform: MusicPlatform::QQMusic,
                    source: "qq-vip",
                }),
                Arc::new(PriorityProvider {
                    platform: MusicPlatform::Netease,
                    source: "netease-vip",
                }),
            ],
            Some(Arc::new(StaticStore { vip: true })),
            Duration::ZERO,
        );
        let track = Track::new("n", MusicPlatform::Netease, "晴天", "周杰伦").with_duration(269);
        let stream = manager
            .get_music_url_playback(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.source, "qq-vip");
    }

    #[tokio::test]
    async fn search_falls_back_to_other_platform() {
        let manager = ProviderManager::new(
            vec![
                Arc::new(MockProvider {
                    platform: MusicPlatform::Netease,
                    search_error: true,
                    fail_lossless: false,
                }),
                Arc::new(MockProvider {
                    platform: MusicPlatform::QQMusic,
                    search_error: false,
                    fail_lossless: false,
                }),
            ],
            None,
            Duration::ZERO,
        );
        let tracks = manager
            .search(MusicPlatform::Netease, "晴天", 1, 10)
            .await
            .unwrap();
        assert_eq!(tracks[0].platform, MusicPlatform::QQMusic);
    }

    #[tokio::test]
    async fn url_request_downgrades_quality() {
        let manager = ProviderManager::new(
            vec![Arc::new(MockProvider {
                platform: MusicPlatform::Netease,
                search_error: false,
                fail_lossless: true,
            })],
            None,
            Duration::ZERO,
        );
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.quality, Quality::High);
    }

    fn lx_source(id: &str, key: &str, url: Option<&str>) -> Arc<LxMusicSource> {
        let script = format!(
            r#"
            const {{ EVENT_NAMES, on }} = globalThis.lx;
            on(EVENT_NAMES.request, ({{ action }}) => {{
                if (action === 'musicUrl') {{
                    return {};
                }}
                return null;
            }});
            "#,
            url.map(|url| format!("{{ url: '{url}', type: 'flac' }}"))
                .unwrap_or_else(|| "null".to_string())
        );
        let runtime = LxRuntime::with_timeout(
            &crate::config::app_config::NetworkConfig::default(),
            Duration::from_secs(2),
        )
        .unwrap();
        Arc::new(
            LxMusicSource::new(
                id,
                id,
                script,
                ScriptRuntimeInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    ..Default::default()
                },
                Arc::new(runtime),
                key,
                Quality::all().to_vec(),
            )
            .with_actions(vec!["musicUrl".to_string()]),
        )
    }

    fn slow_lx_source(id: &str, key: &str, delay_ms: u64) -> Arc<LxMusicSource> {
        let script = format!(
            r#"
            const {{ EVENT_NAMES, on }} = globalThis.lx;
            on(EVENT_NAMES.request, ({{ action }}) => {{
                if (action === 'musicUrl') {{
                    const start = Date.now();
                    while (Date.now() - start < {delay_ms}) {{}}
                }}
                return null;
            }});
            "#
        );
        let runtime = LxRuntime::with_timeout(
            &crate::config::app_config::NetworkConfig::default(),
            Duration::from_secs(4),
        )
        .unwrap();
        Arc::new(
            LxMusicSource::new(
                id,
                id,
                script,
                ScriptRuntimeInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    ..Default::default()
                },
                Arc::new(runtime),
                key,
                Quality::all().to_vec(),
            )
            .with_actions(vec!["musicUrl".to_string()]),
        )
    }

    fn lx_search_source(key: &str, found_id: &str, url: &str) -> Arc<LxMusicSource> {
        let script = format!(
            r#"
            const {{ EVENT_NAMES, on, send }} = globalThis.lx;
            on(EVENT_NAMES.request, ({{ action, info }}) => {{
                if (action === 'musicSearch' || action === 'search') {{
                    return {{ songs: [{{
                        id: '{found_id}',
                        name: '晴天',
                        singer: '周杰伦',
                        albumName: '叶惠美',
                        interval: 269
                    }}] }};
                }}
                if (action === 'musicUrl') {{
                    if (String(info.musicInfo.id) === '{found_id}') {{
                        return {{ url: '{url}', type: 'flac' }};
                    }}
                    return null;
                }}
                return null;
            }});
            send(EVENT_NAMES.inited, {{
                status: true,
                sources: {{ {key}: {{ actions: ['musicSearch', 'musicUrl'] }} }},
                qualitys: {{ '320k': '320k', flac: 'flac' }}
            }});
            "#
        );
        let runtime = LxRuntime::with_timeout(
            &crate::config::app_config::NetworkConfig::default(),
            Duration::from_secs(2),
        )
        .unwrap();
        Arc::new(
            LxMusicSource::new(
                "search-source",
                "search-source",
                script,
                ScriptRuntimeInfo {
                    id: "search-source".to_string(),
                    name: "search-source".to_string(),
                    ..Default::default()
                },
                Arc::new(runtime),
                key,
                Quality::all().to_vec(),
            )
            .with_actions(vec!["musicSearch".to_string(), "musicUrl".to_string()]),
        )
    }

    #[tokio::test]
    async fn lx_resolution_falls_back_to_next_source() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![
            lx_source("bad", "wy", None),
            lx_source("good", "wy", Some("https://example.com/good.flac")),
        ]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.url, "https://example.com/good.flac");
        assert_eq!(stream.source, "wy");
    }

    #[tokio::test]
    async fn lx_sources_are_probed_in_parallel() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![
            slow_lx_source("slow", "wy", 1_200),
            lx_source("fast", "wy", Some("https://example.com/fast.flac")),
        ]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let started = Instant::now();
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.url, "https://example.com/fast.flac");
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "并行解析等待了 {:?}，说明仍在按音源串行探测",
            started.elapsed()
        );
    }

    #[test]
    fn lx_resolution_keeps_one_key_per_script() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![
            lx_source("same-script", "wy", None),
            lx_source("same-script", "tx", None),
            lx_source("other-script", "wy", None),
        ]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let sources = manager.lx_sources_for(&track, &HashSet::new());
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].source_key, "wy");
        assert_eq!(sources[1].source_key, "wy");
    }

    #[test]
    fn official_and_lx_exclusions_do_not_cross_disable() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![lx_source("qq-script", "qq", None)]);
        let track = Track::new("1", MusicPlatform::QQMusic, "晴天", "周杰伦");

        let official_only = HashSet::from(["official:qq".to_string()]);
        assert_eq!(manager.lx_sources_for(&track, &official_only).len(), 1);
        assert!(official_source_excluded(
            MusicPlatform::QQMusic,
            &official_only
        ));

        let lx_only = HashSet::from(["lx:qq".to_string()]);
        assert!(manager.lx_sources_for(&track, &lx_only).is_empty());
        assert!(!official_source_excluded(MusicPlatform::QQMusic, &lx_only));
    }

    #[test]
    fn failed_source_cools_down_and_recovers_after_reload() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        assert!(manager.source_ready("dead"));
        manager.note_source_result("dead", false);
        assert!(manager.source_ready("dead"), "单次超时还不应跳过");
        manager.note_source_result("dead", false);
        assert!(!manager.source_ready("dead"), "连续超时应进入冷却");
        manager.set_lx_sources(vec![]);
        assert!(manager.source_ready("dead"), "音源热更新后应重置冷却");
    }

    #[test]
    fn finds_lx_source_by_source_key_not_database_id() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![lx_source("script-id", "wy", None)]);
        let mut track = Track::new("1", MusicPlatform::Lx, "晴天", "周杰伦");
        track.source_id = Some("wy".to_string());
        let source = manager.find_lx_source(&track).unwrap();
        assert_eq!(source.id, "script-id");
        assert_eq!(source.source_key, "wy");
    }

    #[tokio::test]
    async fn without_account_lx_source_is_preferred() {
        let manager = ProviderManager::new(
            vec![Arc::new(MockProvider {
                platform: MusicPlatform::Netease,
                search_error: false,
                fail_lossless: false,
            })],
            None,
            Duration::ZERO,
        );
        manager.set_lx_sources(vec![lx_source(
            "good",
            "wy",
            Some("https://example.com/lx.flac"),
        )]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.source, "wy");
    }

    #[tokio::test]
    async fn without_account_searches_lx_when_direct_url_fails() {
        let manager = ProviderManager::new(vec![], None, Duration::ZERO);
        manager.set_lx_sources(vec![lx_search_source(
            "wy",
            "2",
            "https://example.com/found.flac",
        )]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.url, "https://example.com/found.flac");
        assert_eq!(stream.source, "wy");
    }

    #[tokio::test]
    async fn configured_vip_account_is_used_before_lx_source() {
        let manager = ProviderManager::new(
            vec![Arc::new(MockProvider {
                platform: MusicPlatform::Netease,
                search_error: false,
                fail_lossless: false,
            })],
            Some(Arc::new(StaticStore { vip: true })),
            Duration::ZERO,
        );
        manager.set_lx_sources(vec![lx_source(
            "good",
            "wy",
            Some("https://example.com/lx.flac"),
        )]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.source, "mock");
    }

    #[tokio::test]
    async fn normal_account_still_prefers_lx_source() {
        let manager = ProviderManager::new(
            vec![Arc::new(MockProvider {
                platform: MusicPlatform::Netease,
                search_error: false,
                fail_lossless: false,
            })],
            Some(Arc::new(StaticStore { vip: false })),
            Duration::ZERO,
        );
        manager.set_lx_sources(vec![lx_source(
            "good",
            "wy",
            Some("https://example.com/lx.flac"),
        )]);
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        let stream = manager
            .get_music_url(&track, Quality::Lossless)
            .await
            .unwrap();
        assert_eq!(stream.source, "wy");
    }

    #[derive(Debug, Default)]
    struct StaticStore {
        vip: bool,
    }

    #[async_trait]
    impl CookieStore for StaticStore {
        async fn acquire(&self, platform: MusicPlatform) -> Option<AccountCookie> {
            Some(AccountCookie {
                id: "account".to_string(),
                cookie: format!("{}_COOKIE=1", platform.key()),
                label: "test".to_string(),
            })
        }
        async fn report_success(&self, _account_id: &str) {}
        async fn is_vip(&self, _platform: MusicPlatform) -> bool {
            self.vip
        }
    }

    #[derive(Debug, Default)]
    struct NoopStore;

    #[async_trait]
    impl CookieStore for NoopStore {
        async fn acquire(&self, _platform: MusicPlatform) -> Option<AccountCookie> {
            None
        }
        async fn report_success(&self, _account_id: &str) {}
    }

    #[test]
    fn quality_chain_is_ordered() {
        let chain = quality_chain(Quality::Lossless, true);
        assert_eq!(
            chain,
            vec![Quality::Lossless, Quality::High],
            "only one downgrade step is allowed"
        );
    }

    #[test]
    fn cross_platform_match_rejects_different_versions() {
        let original = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦").with_duration(269);
        let same = Track::new("2", MusicPlatform::QQMusic, "晴天", "周杰伦").with_duration(270);
        let live =
            Track::new("3", MusicPlatform::QQMusic, "晴天 (Live)", "周杰伦").with_duration(269);
        let other_song =
            Track::new("4", MusicPlatform::QQMusic, "晴天", "其他歌手").with_duration(269);
        assert!(same_song(&original, &same));
        assert!(!same_song(&original, &live));
        assert!(!same_song(&original, &other_song));
    }

    #[test]
    fn playback_chain_can_reach_standard_but_download_chain_cannot() {
        assert_eq!(
            quality_chain_mode(Quality::Lossless, true, true),
            vec![Quality::Lossless, Quality::High, Quality::Standard]
        );
        assert_eq!(
            quality_chain_mode(Quality::Lossless, true, false),
            vec![Quality::Lossless, Quality::High]
        );
    }

    #[test]
    fn infers_quality_from_url_and_bitrate() {
        let mut mp3 = StreamInfo::new("https://example.com/a.mp3", Quality::Lossless, "test");
        mp3.bitrate_kbps = Some(128);
        assert_eq!(
            mp3.detected_quality(Quality::Lossless),
            Some(Quality::Standard)
        );

        let mut high = StreamInfo::new("https://example.com/a.mp3", Quality::High, "test");
        high.bitrate_kbps = Some(320);
        assert_eq!(high.detected_quality(Quality::High), Some(Quality::High));

        let flac = StreamInfo::new("https://example.com/a.flac", Quality::Lossless, "test");
        assert_eq!(
            flac.detected_quality(Quality::Lossless),
            Some(Quality::Lossless)
        );
    }

    #[test]
    fn downloaded_stream_below_requested_quality_is_rejected() {
        let stream = StreamInfo::new("https://example.com/a.mp3", Quality::Lossless, "test");
        assert!(ProviderManager::resolved_stream(stream, Quality::Lossless).is_none());
    }

    #[allow(dead_code)]
    fn headers() -> Headers {
        Vec::new()
    }

    #[allow(dead_code)]
    fn json() -> Value {
        Value::Null
    }

    #[allow(dead_code)]
    fn noop_store() -> Arc<dyn CookieStore> {
        Arc::new(NoopStore)
    }
}
