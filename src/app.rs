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
    auth::AuthService,
    config::{app_config::NetworkConfig, loader::ConfigManager, paths},
    core::{MusicPlatform, PlaylistOrigin, SourceTestMatrix},
    download_engine::DownloadEngine,
    error::{AppError, Result},
    library::{FnMusicService, MusicIndex, PlaylistFiles},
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
        account_repo::AccountRepo,
        db::Database,
        lx_source_repo::LxSourceRepo,
        music_index_repo::MusicIndexRepo,
        playlist_repo::PlaylistRepo,
        schedule_repo::ScheduleRepo,
        settings_repo::{SettingsRepo, KEY_MUSIC_INDEX_INITIALIZED},
        task_repo::TaskRepo,
    },
    update::UpdateService,
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ConfigManager>,
    pub auth: Arc<AuthService>,
    pub db: Database,
    pub tasks: Arc<TaskRepo>,
    pub schedules: Arc<ScheduleRepo>,
    pub sources_repo: Arc<LxSourceRepo>,
    pub accounts: Arc<AccountService>,
    pub providers: Arc<ProviderManager>,
    pub playlists: Arc<PlaylistService>,
    pub music_index: Arc<MusicIndex>,
    pub playlist_files: Arc<PlaylistFiles>,
    pub fn_music: Arc<crate::library::FnMusicService>,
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
    /// GitHub Release based version checks and self update.
    pub updates: Arc<UpdateService>,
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
        let updates = Arc::new(UpdateService::new(
            config.clone(),
            resolved.data_dir.clone(),
        )?);

        let db = Database::connect(&resolved.database_path).await?;
        db.migrate().await?;
        let task_repo = Arc::new(TaskRepo::new(db.clone()));
        let schedule_repo = Arc::new(ScheduleRepo::new(db.clone()));
        let source_repo = Arc::new(LxSourceRepo::new(db.clone()));
        let account_repo = AccountRepo::new(db.clone());
        let settings_repo = SettingsRepo::new(db.clone());

        let music_index = Arc::new(MusicIndex::new(MusicIndexRepo::new(db.clone())));
        let indexed = music_index.load().await?;
        tracing::info!(indexed, "已加载音乐索引");
        if settings_repo
            .get(KEY_MUSIC_INDEX_INITIALIZED)
            .await?
            .is_none()
        {
            // Upgrade path: existing users already have completed task rows but
            // no catalog.  Seed once, then never again (so "clear" stays clear).
            let completed = task_repo
                .list(&crate::storage::task_repo::TaskQuery {
                    status: Some("completed".to_string()),
                    limit: 20_000,
                    ..Default::default()
                })
                .await?;
            match music_index.seed_from_tasks(&completed).await {
                Ok(seeded) if seeded > 0 => {
                    tracing::info!(seeded, "已从历史完成任务初始化音乐索引")
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "初始化历史音乐索引失败"),
            }
            settings_repo.set(KEY_MUSIC_INDEX_INITIALIZED, "1").await?;
        }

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
        let playlist_repo = PlaylistRepo::new(db.clone());
        let playlist_files = Arc::new(PlaylistFiles::new(
            config.clone(),
            playlist_repo.clone(),
            music_index.clone(),
        ));
        let engine = Arc::new(
            DownloadEngine::new(
                config.clone(),
                TaskRepo::new(db.clone()),
                providers.clone(),
                client,
                playback_cache.clone(),
                music_index.clone(),
                Some(playlist_files.clone()),
            )
            .await?,
        );

        let playlists = Arc::new(PlaylistService::new(
            playlist_repo.clone(),
            providers.clone(),
            accounts.clone(),
        ));
        let fn_music = Arc::new(FnMusicService::new(
            config.clone(),
            playlist_repo,
            music_index.clone(),
        ));
        match playlists.ensure_default_charts().await {
            Ok(created) if created > 0 => {
                tracing::info!(created, "已添加默认 QQ 音乐榜单到本地歌单")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "初始化默认 QQ 音乐榜单失败"),
        }
        // Fill empty default charts in the background so the playlist grid
        // shows real track counts instead of zeros on first visit.
        let warm_playlists = playlists.clone();
        tokio::spawn(async move {
            if let Ok(rows) = warm_playlists
                .list(PlaylistOrigin::Imported, Some(MusicPlatform::QQMusic), 20)
                .await
            {
                for playlist in rows.into_iter().filter(|item| item.tracks.is_empty()) {
                    if let Err(error) = warm_playlists.detail(&playlist.id).await {
                        tracing::debug!(%error, playlist = %playlist.name, "预热榜单详情失败");
                    }
                }
            }
        });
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

        playlist_files.spawn_worker();
        playlist_files.notify_change();
        fn_music.spawn_worker();

        Ok(Self {
            config,
            auth: Arc::new(AuthService::new()),
            db,
            tasks: task_repo,
            schedules: schedule_repo,
            sources_repo: source_repo,
            accounts,
            providers,
            playlists,
            music_index,
            playlist_files,
            fn_music,
            playback,
            progress,
            engine,
            source_service,
            source_matrix: Arc::new(RwLock::new(None)),
            cron,
            qr,
            official_login,
            updates,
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

pub(crate) fn build_download_client(network: &NetworkConfig) -> Result<Client> {
    // 下载客户端不能沿用接口请求的短超时：reqwest 的 `timeout` 覆盖整个
    // 响应体，一首无损歌曲正常也要几十秒，15 秒上限会把大文件全部判超时，
    // 任务只能在“重试另一个音源”之间空转。这里只限制连接和单次读取，
    // 真正的停滞由下载器自己的无数据计时器负责。
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(45))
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
