//! Application state and dependency assembly.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local};
use parking_lot::RwLock;
use reqwest::Client;

use crate::{
    accounts::{
        crypto::Encryptor, official_login::OfficialLoginManager, qr_login::QrLoginManager,
        service::AccountService,
    },
    config::{app_config::NetworkConfig, loader::ConfigManager, paths},
    core::SourceTestMatrix,
    download_engine::DownloadEngine,
    error::{AppError, Result},
    playback::{PlaybackCache, PlaybackService},
    playlists::PlaylistService,
    progress::ProgressHub,
    providers::{
        http::{HttpTransport, ReqwestTransport},
        manager::{CookieStore, ProviderManager},
        netease::NeteaseProvider,
        qqmusic::QqMusicProvider,
    },
    scheduler::{CronEngine, SourceService, TaskExecutor},
    storage::{
        account_repo::AccountRepo, db::Database, lx_source_repo::LxSourceRepo,
        playlist_repo::PlaylistRepo, schedule_repo::ScheduleRepo, task_repo::TaskRepo,
    },
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ConfigManager>,
    pub db: Database,
    pub tasks: Arc<TaskRepo>,
    pub schedules: Arc<ScheduleRepo>,
    pub sources_repo: Arc<LxSourceRepo>,
    pub accounts: Arc<AccountService>,
    pub providers: Arc<ProviderManager>,
    pub playlists: Arc<PlaylistService>,
    pub playback: PlaybackService,
    pub progress: ProgressHub,
    pub engine: Arc<DownloadEngine>,
    pub source_service: Arc<SourceService>,
    /// Latest one-click source × target test matrix. Kept in memory so the
    /// page can be revisited without rerunning the slow upstream probes.
    pub source_matrix: Arc<RwLock<Option<SourceTestMatrix>>>,
    pub cron: Arc<CronEngine>,
    pub qr: Arc<QrLoginManager>,
    pub official_login: Arc<OfficialLoginManager>,
    pub started_at: Instant,
    pub started_local: DateTime<Local>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("started_local", &self.started_local)
            .finish()
    }
}

impl AppState {
    pub async fn bootstrap(config: Arc<ConfigManager>) -> Result<Self> {
        let snapshot = config.snapshot();
        let resolved = config.resolved_paths()?;
        paths::ensure_paths_ready(&resolved)?;

        let db = Database::connect(&resolved.database_path).await?;
        db.migrate().await?;
        let task_repo = Arc::new(TaskRepo::new(db.clone()));
        let schedule_repo = Arc::new(ScheduleRepo::new(db.clone()));
        let source_repo = Arc::new(LxSourceRepo::new(db.clone()));
        let account_repo = AccountRepo::new(db.clone());

        let transport: Arc<dyn HttpTransport> = Arc::new(ReqwestTransport::new(&snapshot.network)?);
        let encryptor = Encryptor::new(&snapshot.basic.encrypt_key)?;
        let accounts = Arc::new(AccountService::new(account_repo, encryptor));
        let cookie_store: Arc<dyn CookieStore> = accounts.clone();

        let official: Vec<Arc<dyn crate::providers::MusicProvider>> = vec![
            Arc::new(NeteaseProvider::new(transport.clone())),
            Arc::new(QqMusicProvider::new(transport.clone())),
        ];
        let providers = Arc::new(
            ProviderManager::new(
                official,
                Some(cookie_store),
                Duration::from_secs_f64(snapshot.network.min_request_interval.max(0.0)),
            )
            .with_downgrade(snapshot.download.allow_downgrade)
            .with_stream_probe(true),
        );

        let source_service = Arc::new(
            SourceService::new(
                config.clone(),
                LxSourceRepo::new(db.clone()),
                transport.clone(),
            )
            .with_providers(providers.clone()),
        );
        match source_service.runnable_sources().await {
            Ok(sources) => {
                let scripts = sources
                    .iter()
                    .map(|source| source.id.as_str())
                    .collect::<std::collections::HashSet<_>>()
                    .len();
                tracing::info!(scripts, source_keys = sources.len(), "已加载 LX 音源");
                providers.set_lx_sources(sources);
            }
            Err(error) => tracing::warn!(%error, "加载 LX 音源失败"),
        }

        let client = build_download_client(&snapshot.network)?;
        let playback_cache = PlaybackCache::new(resolved.data_dir.join("playback-cache"));
        let engine = Arc::new(
            DownloadEngine::new(
                config.clone(),
                TaskRepo::new(db.clone()),
                providers.clone(),
                client,
                playback_cache.clone(),
            )
            .await?,
        );

        let playlist_repo = PlaylistRepo::new(db.clone());
        let playlists = Arc::new(PlaylistService::new(
            playlist_repo,
            providers.clone(),
            accounts.clone(),
        ));
        match playlists.ensure_default_charts().await {
            Ok(created) if created > 0 => {
                tracing::info!(created, "已添加默认 QQ 音乐榜单到本地歌单")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "初始化默认 QQ 音乐榜单失败"),
        }
        let playback = PlaybackService::new(&snapshot.network, playback_cache)?;
        let progress = ProgressHub::new();
        let qr = Arc::new(QrLoginManager::new(transport));
        let official_login = Arc::new(OfficialLoginManager::new());

        let executor = Arc::new(TaskExecutor::new(
            config.clone(),
            providers.clone(),
            engine.clone(),
            source_service.clone(),
        ));
        let cron = Arc::new(CronEngine::new(schedule_repo.clone(), executor).await?);

        Ok(Self {
            config,
            db,
            tasks: task_repo,
            schedules: schedule_repo,
            sources_repo: source_repo,
            accounts,
            providers,
            playlists,
            playback,
            progress,
            engine,
            source_service,
            source_matrix: Arc::new(RwLock::new(None)),
            cron,
            qr,
            official_login,
            started_at: Instant::now(),
            started_local: Local::now(),
        })
    }

    pub fn uptime_display(&self) -> String {
        let seconds = self.started_at.elapsed().as_secs();
        if seconds < 60 {
            format!("{seconds} 秒")
        } else if seconds < 3600 {
            format!("{} 分钟", seconds / 60)
        } else if seconds < 86_400 {
            format!("{} 小时 {} 分钟", seconds / 3600, (seconds % 3600) / 60)
        } else {
            format!("{} 天 {} 小时", seconds / 86_400, (seconds % 86_400) / 3600)
        }
    }

    pub fn download_root_display(&self) -> String {
        self.config
            .resolved_paths()
            .map(|paths| paths.download_root.to_string_lossy().to_string())
            .unwrap_or_else(|_| "未配置".to_string())
    }

    pub async fn refresh_lx_sources(&self) {
        match self.source_service.runnable_sources().await {
            Ok(sources) => {
                let scripts = sources
                    .iter()
                    .map(|source| source.id.as_str())
                    .collect::<std::collections::HashSet<_>>()
                    .len();
                tracing::info!(scripts, source_keys = sources.len(), "LX 音源已热更新");
                self.providers.set_lx_sources(sources);
            }
            Err(error) => tracing::warn!(%error, "热更新 LX 音源失败"),
        }
    }
}

fn build_download_client(network: &NetworkConfig) -> Result<Client> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(network.request_timeout.max(1)))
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
    builder
        .build()
        .map_err(|error| AppError::internal(format!("初始化下载客户端失败：{error}")))
}
