//! Executable bootstrap: configuration, logging, state, cron and HTTP server.

use std::{path::PathBuf, sync::Arc};

use clap::Parser;
use music_dl::{
    app::AppState,
    config::{
        app_config::AppConfig,
        loader::{self, CliOverrides},
        paths,
    },
    error::{AppError, Result},
};
use tokio::net::TcpListener;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[derive(Debug, Parser)]
#[command(
    name = "music-downloader",
    version,
    about = "Flux Music 音乐批量下载系统"
)]
struct Cli {
    /// Path to config.toml
    #[arg(long, env = "MUSIC_DL_CONFIG")]
    config: Option<PathBuf>,
    /// Override the music download root
    #[arg(long)]
    download_root: Option<String>,
    /// Override the SQLite database file
    #[arg(long)]
    database_path: Option<String>,
    /// Override the application data directory
    #[arg(long)]
    data_dir: Option<String>,
    /// Override the HTTP listen address, e.g. 0.0.0.0:3080
    #[arg(long)]
    bind_address: Option<String>,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("无法创建 Tokio 运行时：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("启动失败：{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let overrides = CliOverrides {
        config: cli.config.clone(),
        download_root: cli.download_root,
        database_path: cli.database_path,
        data_dir: cli.data_dir,
        bind_address: cli.bind_address,
    };
    let loaded = loader::load(&overrides)?;
    let manager = loaded.manager;
    if loaded.used_defaults {
        let path = manager.config_path().to_path_buf();
        loader::ensure_config_file(&path, &manager.snapshot())?;
        eprintln!("未找到配置文件，已生成默认配置：{}", path.display());
    }
    let snapshot = manager.snapshot();
    let resolved = manager.resolved_paths()?;
    paths::ensure_paths_ready(&resolved)?;

    let _log_guard = init_logging(&snapshot, &resolved.log_dir)?;

    tracing::info!(
        version = music_dl::app::APP_VERSION,
        config = %manager.config_path().display(),
        download_root = %resolved.download_root.display(),
        database = %resolved.database_path.display(),
        "Flux Music 启动中"
    );

    let state = Arc::new(AppState::bootstrap(manager.clone()).await?);
    let resumed = state.engine.resume_pending().await?;
    if resumed > 0 {
        tracing::info!(count = resumed, "已恢复未完成的下载任务");
    }
    state.cron.start();
    if let Err(error) = state.cron.reload().await {
        tracing::warn!(%error, "加载定时任务失败");
    }

    let router = music_dl::ui::router((*state).clone());
    let address = state.config.snapshot().basic.bind_address;
    let listener = TcpListener::bind(&address).await.map_err(AppError::Io)?;
    tracing::info!(address = %address, "Web 服务已启动：http://{address}");
    println!("Flux Music 已启动：http://{address}");
    println!("配置文件：{}", manager.config_path().display());
    println!("音乐库：{}", resolved.download_root.display());

    topcoat::serve(listener, router)
        .await
        .map_err(AppError::Io)?;
    Ok(())
}

fn init_logging(
    config: &AppConfig,
    log_dir: &std::path::Path,
) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let file_appender = tracing_appender::rolling::daily(log_dir, "music-downloader.log");
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
    let filter = EnvFilter::try_new(&config.basic.log_level)
        .or_else(|_| EnvFilter::try_new("info"))
        .map_err(|error| AppError::config(format!("日志过滤器无效：{error}")))?;
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_ansi(false)
                .with_target(true),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_target(false),
        )
        .try_init()
        .map_err(|error| AppError::internal(format!("初始化日志失败：{error}")))?;
    Ok(guard)
}
