//! Application state and dependency assembly.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

/// 启动阶段的最后一条进度，供启动页展示；只用于诊断启动卡住的位置。
static STARTUP_STAGE: StdMutex<Option<String>> = StdMutex::new(None);

pub fn startup_stage() -> String {
    STARTUP_STAGE
        .lock()
        .ok()
        .and_then(|stage| stage.clone())
        .unwrap_or_else(|| "等待初始化".to_string())
}

pub fn set_startup_stage(stage: impl Into<String>) {
    let stage = stage.into();
    tracing::info!(stage = %stage, "启动阶段");
    if let Ok(mut current) = STARTUP_STAGE.lock() {
        *current = Some(stage);
    }
}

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
    core::{MusicPlatform, PlaylistOrigin, Quality, SourceTestMatrix},
    download_engine::{DownloadEngine, EnqueueOptions},
    error::{AppError, Result},
    library::{FnMusicService, MusicIndex, PlaylistFiles},
    playback::{LocalFileCache, PlaybackCache, PlaybackService},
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
    /// 远程挂载音乐库文件的本地分块播放缓存。
    pub local_cache: Arc<LocalFileCache>,
    /// 飞牛音乐封面/歌词的短生命周期缓存，避免列表页逐首读取远程音频文件。
    pub metadata_cache: Arc<crate::fn_music_api::metadata::MetadataCache>,
    /// 官方 App「标准音质」用的服务端 AAC/fMP4 HLS 转码。
    pub transcode: crate::fn_music_api::transcode::TranscodeService,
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
        set_startup_stage("数据库与目录");
        let snapshot = config.snapshot();
        let resolved = config.resolved_paths()?;
        paths::ensure_paths_ready(&resolved)?;
        let updates = Arc::new(UpdateService::new(
            config.clone(),
            resolved.data_dir.clone(),
        )?);

        let db = Database::connect(&resolved.database_path).await?;
        set_startup_stage("数据库迁移");
        tracing::info!("启动阶段：数据库连接完成，开始迁移");
        db.migrate().await?;
        tracing::info!("启动阶段：数据库迁移完成");
        let task_repo = Arc::new(TaskRepo::new(db.clone()));
        let schedule_repo = Arc::new(ScheduleRepo::new(db.clone()));
        let source_repo = Arc::new(LxSourceRepo::new(db.clone()));
        let account_repo = AccountRepo::new(db.clone());
        let settings_repo = SettingsRepo::new(db.clone());

        let music_index = Arc::new(MusicIndex::new(MusicIndexRepo::new(db.clone())));
        set_startup_stage("读取音乐索引");
        let indexed = music_index.load().await?;
        tracing::info!(indexed, "已加载音乐索引");
        // 升级路径的历史索引初始化要在远程挂载目录上逐个 stat 文件，可能
        // 非常慢；放到后台做，避免阻塞 Web 服务启动。
        let needs_seed = settings_repo
            .get(KEY_MUSIC_INDEX_INITIALIZED)
            .await?
            .is_none();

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
        set_startup_stage("构建音源与下载引擎");
        // 音源脚本初始化可能需要逐个执行 JS、探测上游网络，不能让 Web
        // 启动页一直卡住。核心路由先可用，音源在后台加载完成后热更新。
        let source_loader = source_service.clone();
        let source_providers = providers.clone();
        tokio::spawn(async move {
            match source_loader.runnable_sources().await {
                Ok(sources) => {
                    let scripts = sources
                        .iter()
                        .map(|source| source.id.as_str())
                        .collect::<std::collections::HashSet<_>>()
                        .len();
                    tracing::info!(scripts, source_keys = sources.len(), "已加载 LX 音源");
                    source_providers.set_lx_sources(sources);
                }
                Err(error) => tracing::warn!(%error, "加载 LX 音源失败"),
            }
        });

        let client = build_download_client(&snapshot.network)?;
        let local_cache_root = {
            let configured = snapshot.playback_cache.dir.trim();
            if configured.is_empty() {
                resolved.data_dir.join("library-cache")
            } else {
                let path = PathBuf::from(configured);
                if path.is_absolute() {
                    path
                } else {
                    resolved.data_dir.join(path)
                }
            }
        };
        let local_cache = Arc::new(LocalFileCache::new(
            local_cache_root,
            &snapshot.playback_cache,
        ));
        let metadata_cache = Arc::new(crate::fn_music_api::metadata::MetadataCache::new());
        let transcode = crate::fn_music_api::transcode::TranscodeService::new(&resolved.data_dir);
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
        // 默认榜单和空歌单预热都需要访问 QQ 音乐，不能卡住启动；先返回
        // 可用的 Web 服务，再在后台补齐。
        let warm_playlists = playlists.clone();
        tokio::spawn(async move {
            match warm_playlists.ensure_default_charts().await {
                Ok(created) if created > 0 => {
                    tracing::info!(created, "已添加默认 QQ 音乐榜单到本地歌单")
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "初始化默认 QQ 音乐榜单失败"),
            }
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
        // 四个 QQ 默认榜单不只是首页装饰：启动后和每 6 小时刷新一次快照，
        // 并把榜单里的新歌加入下载队列。已经在库里/索引里的歌会被
        // DownloadEngine 跳过，不会把 400 首反复重下。
        let chart_playlists = playlists.clone();
        let chart_engine = engine.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                if let Err(error) = chart_playlists.ensure_default_charts().await {
                    tracing::warn!(%error, "确保默认榜单存在失败");
                }
                for (playlist, refreshed) in chart_playlists.refresh_default_charts().await {
                    if let Err(error) = refreshed {
                        tracing::warn!(playlist = %playlist.name, %error, "默认榜单刷新失败，使用上次快照");
                    }
                    if playlist.tracks.is_empty() {
                        tracing::warn!(playlist = %playlist.name, "默认榜单没有歌曲，跳过本次下载");
                        continue;
                    }
                    match chart_engine
                        .enqueue(
                            &playlist.tracks,
                            EnqueueOptions::new(
                                format!("{} · 自动同步", playlist.name),
                                Quality::Lossless,
                            ),
                        )
                        .await
                    {
                        Ok(tasks) => tracing::info!(
                            playlist = %playlist.name,
                            tracks = playlist.tracks.len(),
                            tasks = tasks.len(),
                            "默认榜单已加入下载队列"
                        ),
                        Err(error) => {
                            tracing::warn!(playlist = %playlist.name, %error, "默认榜单加入下载队列失败")
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
            }
        });
        let playback = PlaybackService::new(&snapshot.network, playback_cache)?;
        set_startup_stage("播放服务");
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
        set_startup_stage("启动 Web 服务");

        if needs_seed {
            // Upgrade path: existing users already have completed task rows but
            // no catalog. Seed once, then never again (so "clear" stays clear).
            let seed_index = music_index.clone();
            let seed_tasks = task_repo.clone();
            let seed_settings = settings_repo.clone();
            tokio::spawn(async move {
                let completed = match seed_tasks
                    .list(&crate::storage::task_repo::TaskQuery {
                        status: Some("completed".to_string()),
                        limit: 20_000,
                        ..Default::default()
                    })
                    .await
                {
                    Ok(completed) => completed,
                    Err(error) => {
                        tracing::warn!(%error, "读取历史完成任务失败");
                        return;
                    }
                };
                match seed_index.seed_from_tasks(&completed).await {
                    Ok(seeded) if seeded > 0 => {
                        tracing::info!(seeded, "已从历史完成任务初始化音乐索引")
                    }
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, "初始化历史音乐索引失败"),
                }
                if let Err(error) = seed_settings.set(KEY_MUSIC_INDEX_INITIALIZED, "1").await {
                    tracing::warn!(%error, "写入音乐索引初始化标记失败");
                }
            });
        }

        // 搜索完全依赖内存音乐索引。升级后如果索引为空（例如只保留了音频
        // 文件、没有历史任务记录），Web 和官方 App 搜索都会返回 0 首。
        // 后台自动扫描一次下载根目录，避免用户必须手动去设置页点重建。
        let auto_index = music_index.clone();
        let auto_root = config
            .resolved_paths()
            .ok()
            .map(|paths| paths.download_root);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(45)).await;
            if !auto_index.is_empty() {
                return;
            }
            let Some(root) = auto_root else {
                return;
            };
            if !root.is_dir() {
                tracing::warn!(root = %root.display(), "下载根目录不存在，跳过自动重建音乐索引");
                return;
            }
            tracing::info!(root = %root.display(), "音乐索引为空，开始后台扫描");
            match auto_index.rebuild(&root).await {
                Ok(report) => tracing::info!(
                    scanned = report.scanned,
                    indexed = report.indexed,
                    "自动重建音乐索引完成"
                ),
                Err(error) => tracing::warn!(%error, "自动重建音乐索引失败"),
            }
        });

        // 旧版本可能已经下载了一批 30 秒试听片段，只是任务状态是 completed。
        // 启动后做一次审计：索引里实际时长 <90 秒、且明显短于任务预期时长的，
        // 删除坏文件并重新入队。只跑一次，不会每 6 小时反复扫全库。
        let audit_index = music_index.clone();
        let audit_tasks = task_repo.clone();
        let audit_engine = engine.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(90)).await;
            let entries = audit_index.all_entries();
            let durations = entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.duration_secs))
                .collect::<HashMap<_, _>>();
            let completed = match audit_tasks
                .list(&crate::storage::task_repo::TaskQuery {
                    status: Some("completed".to_string()),
                    limit: 20_000,
                    ..Default::default()
                })
                .await
            {
                Ok(tasks) => tasks,
                Err(error) => {
                    tracing::warn!(%error, "短歌曲审计读取完成任务失败");
                    return;
                }
            };
            let mut seen = HashSet::new();
            let mut repaired = 0usize;
            for task in completed {
                let Some(path) = task.target_path.as_deref() else {
                    continue;
                };
                let Some(&actual) = durations.get(path) else {
                    continue;
                };
                if !crate::library::index::looks_like_short_preview(
                    task.track.duration_secs,
                    actual,
                ) {
                    continue;
                }
                let key = format!("{}|{:?}", task.track.match_key(), task.quality);
                if !seen.insert(key) {
                    continue;
                }
                if let Some(entry) = audit_index.find_entry_where(|entry| entry.path == path) {
                    if let Err(error) = audit_index.remove_entry(&entry).await {
                        tracing::warn!(path = %path, %error, "短歌曲审计移除索引失败");
                    }
                }
                if let Err(error) = tokio::fs::remove_file(path).await {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(path = %path, %error, "短歌曲审计删除文件失败");
                    }
                }
                if let Err(error) = audit_engine
                    .enqueue(
                        std::slice::from_ref(&task.track),
                        EnqueueOptions::new("短歌曲修复", task.quality),
                    )
                    .await
                {
                    tracing::warn!(path = %path, %error, "短歌曲审计重新入队失败");
                } else {
                    repaired += 1;
                }
            }
            if repaired > 0 {
                tracing::info!(repaired, "已重新入队过短的旧下载文件");
            }
        });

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
            local_cache,
            metadata_cache,
            transcode,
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
