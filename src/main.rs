//! Executable bootstrap: configuration, logging, state, cron and HTTP server.

use std::{
    net::TcpStream,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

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

const BACKGROUND_CHILD_ENV: &str = "FLUX_MUSIC_BACKGROUND_CHILD";

#[derive(Debug, Clone, Parser)]
#[command(name = "flux_music", version, about = "Flux Music 音乐批量下载系统")]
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
    /// Detach and keep downloading after the terminal/desktop is closed
    #[arg(long)]
    background: bool,
    /// Stop the detached background process recorded in the data directory
    #[arg(long, conflicts_with = "background")]
    stop: bool,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.stop {
        return stop_background(&cli);
    }
    if cli.background && std::env::var_os(BACKGROUND_CHILD_ENV).is_none() {
        return launch_background(&cli);
    }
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

fn overrides(cli: &Cli) -> CliOverrides {
    CliOverrides {
        config: cli.config.clone(),
        download_root: cli.download_root.clone(),
        database_path: cli.database_path.clone(),
        data_dir: cli.data_dir.clone(),
        bind_address: cli.bind_address.clone(),
    }
}

fn launch_background(cli: &Cli) -> std::process::ExitCode {
    let loaded = match loader::load(&overrides(cli)) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("无法读取配置：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let manager = loaded.manager;
    let snapshot = manager.snapshot();
    let resolved = match manager.resolved_paths() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("无法解析运行目录：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let address = snapshot.basic.bind_address.clone();
    if port_is_open(&address) {
        println!("Flux Music 已在运行：http://{address}");
        return std::process::ExitCode::SUCCESS;
    }

    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("无法定位 flux_music 可执行文件：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let mut command = Command::new(executable);
    for argument in std::env::args_os().skip(1) {
        command.arg(argument);
    }
    let startup_log = resolved.log_dir.join("background-start.log");
    let startup_log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&startup_log)
        .ok();
    command
        .env(BACKGROUND_CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if let Some(file) = startup_log_file
        .as_ref()
        .and_then(|file| file.try_clone().ok())
    {
        command.stderr(Stdio::from(file));
    } else {
        command.stderr(Stdio::null());
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = match spawn_background(&mut command) {
        Ok(child) => child,
        Err(error) => {
            eprintln!("启动后台进程失败：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    std::thread::sleep(Duration::from_millis(1200));
    match child.try_wait() {
        Ok(Some(status)) => {
            eprintln!(
                "后台进程立即退出（{status}），请查看日志：{}",
                resolved.log_dir.display()
            );
            std::process::ExitCode::FAILURE
        }
        Ok(None) => {
            println!(
                "Flux Music 已转入后台运行，PID {}：http://{address}",
                child.id()
            );
            println!("日志目录：{}", resolved.log_dir.display());
            println!("停止后台：flux_music --config <配置文件> --stop");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("检查后台进程状态失败：{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn spawn_background(command: &mut Command) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_FLAGS: u32 = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;

    command.creation_flags(CREATE_BREAKAWAY_FROM_JOB | DETACHED_FLAGS);
    match command.spawn() {
        Ok(child) => Ok(child),
        // Some terminals put the launcher in a job object that forbids
        // breakaway. Retry without it so the process still survives the
        // launcher, even if the terminal later closes its job.
        Err(error) if error.raw_os_error() == Some(5) => {
            command.creation_flags(DETACHED_FLAGS);
            command.spawn()
        }
        Err(error) => Err(error),
    }
}

#[cfg(not(windows))]
fn spawn_background(command: &mut Command) -> std::io::Result<std::process::Child> {
    command.spawn()
}

fn stop_background(cli: &Cli) -> std::process::ExitCode {
    let loaded = match loader::load(&overrides(cli)) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("无法读取配置：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let manager = loaded.manager;
    let resolved = match manager.resolved_paths() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("无法解析运行目录：{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let pid_path = resolved.data_dir.join("flux_music.pid");
    let pid = match std::fs::read_to_string(&pid_path) {
        Ok(value) => value.trim().to_string(),
        Err(_) => {
            println!("没有找到后台进程记录：{}", pid_path.display());
            return std::process::ExitCode::SUCCESS;
        }
    };
    if pid.is_empty() {
        let _ = std::fs::remove_file(&pid_path);
        println!("后台进程记录为空，已清理。");
        return std::process::ExitCode::SUCCESS;
    }

    #[cfg(windows)]
    let status = Command::new("taskkill")
        .arg("/PID")
        .arg(&pid)
        .arg("/T")
        .arg("/F")
        .status();
    #[cfg(unix)]
    let status = Command::new("kill").arg("-TERM").arg(&pid).status();

    match status {
        Ok(status) if status.success() => {
            let _ = std::fs::remove_file(&pid_path);
            println!("已停止后台进程 {pid}");
            std::process::ExitCode::SUCCESS
        }
        Ok(status) => {
            let _ = std::fs::remove_file(&pid_path);
            eprintln!("停止后台进程 {pid} 失败（{status}），记录已清理。");
            std::process::ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("无法执行停止命令：{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn port_is_open(address: &str) -> bool {
    use std::net::ToSocketAddrs;
    let probe = if let Some(port) = address.strip_prefix("0.0.0.0:") {
        format!("127.0.0.1:{port}")
    } else if let Some(port) = address.strip_prefix("[::]:") {
        format!("[::1]:{port}")
    } else if let Some(port) = address.strip_prefix("*:") {
        format!("127.0.0.1:{port}")
    } else {
        address.to_string()
    };
    let Ok(mut addresses) = probe.to_socket_addrs() else {
        return false;
    };
    addresses
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok())
}

async fn run(cli: Cli) -> Result<()> {
    let overrides = overrides(&cli);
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
    let background_child = std::env::var_os(BACKGROUND_CHILD_ENV).is_some();
    let pid_path = resolved.data_dir.join("flux_music.pid");
    if background_child {
        std::fs::write(&pid_path, std::process::id().to_string())
            .map_err(|error| AppError::config(format!("写入后台进程号失败：{error}")))?;
    }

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
    state.updates.spawn_background();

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
    if background_child {
        let _ = std::fs::remove_file(&pid_path);
    }
    Ok(())
}

fn init_logging(
    config: &AppConfig,
    log_dir: &std::path::Path,
) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let file_appender = tracing_appender::rolling::daily(log_dir, "flux_music.log");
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
