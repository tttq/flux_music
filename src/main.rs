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
        loader::{self, CliOverrides, ConfigManager},
        paths,
    },
    error::{AppError, Result},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

const BACKGROUND_CHILD_ENV: &str = "FLUX_MUSIC_BACKGROUND_CHILD";

/// 端口先监听、应用后初始化的过渡页。fnOS 桌面点击图标后会立刻打开
/// iframe，如果等数据库和音源初始化完才 bind，窗口会先显示“拒绝连接”。
/// 这个页面每 2 秒自刷新一次，初始化完成后自动进入登录页。
const STARTING_PAGE: &str = r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta http-equiv="refresh" content="2">
<title>Flux Music 正在启动</title>
<style>
:root { color-scheme: light; }
* { box-sizing: border-box; }
body {
  margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center;
  background: #f1f4ef; color: #23302a; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
}
.card { text-align: center; padding: 40px 28px; }
.mark {
  width: 64px; height: 64px; margin: 0 auto 18px; border-radius: 20px;
  display: flex; align-items: center; justify-content: center;
  background: #2f6b4f; color: #fff; font-size: 30px;
  animation: pulse 1.6s ease-in-out infinite;
}
@keyframes pulse { 0%, 100% { opacity: .55; } 50% { opacity: 1; } }
h1 { margin: 0 0 10px; font-size: 20px; font-weight: 650; }
p { margin: 0; font-size: 14px; line-height: 1.7; color: #5c6a62; }
.stage { margin-top: 10px; font-size: 13px; color: #2f6b4f; }
.refresh {
  display: inline-block; margin-top: 18px; padding: 9px 18px; border-radius: 10px;
  background: #2f6b4f; color: #fff; text-decoration: none; font-size: 14px;
}
</style>
</head>
<body>
<div class="card">
  <div class="mark">♫</div>
  <h1>Flux Music 正在启动</h1>
  <p>正在初始化数据库与音源，页面会自动刷新。<br>首次启动或升级后可能需要十几秒，请稍候。</p>
  <p class="stage">当前阶段：<!--STAGE--></p>
  <a class="refresh" href="/">立即刷新</a>
</div>
</body>
</html>"#;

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
    /// Also listen on this Unix socket (fnOS `/music` compatibility endpoint)
    #[arg(long, env = "FLUX_MUSIC_COMPAT_SOCKET")]
    compat_socket: Option<PathBuf>,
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

    // 先绑定端口，再初始化数据库/音源。fnOS 桌面在点击图标后会立刻打开
    // iframe，如果等到初始化完成才监听，窗口会先出现“拒绝连接”。
    // 初始化期间统一返回自动刷新的启动页，就绪后再交给真正的路由。
    let address = snapshot.basic.bind_address.clone();
    let listener = TcpListener::bind(&address).await.map_err(AppError::Io)?;
    tracing::info!(address = %address, "HTTP 端口已监听，正在初始化：http://{address}");

    let mut startup = tokio::spawn(initialize(manager.clone()));
    let state = loop {
        tokio::select! {
            result = &mut startup => {
                let state = result
                    .map_err(|error| AppError::internal(format!("初始化任务异常结束：{error}")))??;
                break state;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve_starting_page(stream));
                    }
                    Err(error) => tracing::warn!(%error, "启动阶段接受连接失败"),
                }
            }
        }
    };

    let router = music_dl::ui::router((*state).clone());
    tracing::info!(address = %address, "Web 服务已启动：http://{address}");
    println!("Flux Music 已启动：http://{address}");
    println!("配置文件：{}", manager.config_path().display());
    println!("音乐库：{}", resolved.download_root.display());

    // fnOS 内置「飞牛音乐」的 nginx location 指向
    // /var/run/trim_music.socket。官方应用卸载后这个 location 仍在，
    // 但 socket 已不存在，所以 /music 一直 502。这里复用同一个 socket
    // 路径，让 nginx 无需改配置就能把官方 App 的 /music 请求转给 Flux。
    #[cfg(unix)]
    if state.config.snapshot().fn_music_server.enabled {
        if let Some(path) = compat_socket_path(&cli) {
            spawn_compat_socket(path, (*state).clone());
        }
    }

    topcoat::serve(listener, router)
        .await
        .map_err(AppError::Io)?;
    if background_child {
        let _ = std::fs::remove_file(&pid_path);
    }
    Ok(())
}

/// fnOS 的官方飞牛音乐把 `/music` 反代到 `/var/run/trim_music.socket`。
/// 卸载官方应用不会删除这条 nginx location，因此 Flux 直接接管这个 socket。
#[cfg(unix)]
fn compat_socket_path(cli: &Cli) -> Option<PathBuf> {
    cli.compat_socket.clone().or_else(|| {
        music_dl::config::fnos::is_running_on_fnos()
            .then(|| PathBuf::from("/var/run/trim_music.socket"))
    })
}

#[cfg(unix)]
fn spawn_compat_socket(path: PathBuf, state: AppState) {
    use std::{fs, io::ErrorKind, os::unix::fs::PermissionsExt};

    if let Some(parent) = path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            tracing::warn!(socket = %path.display(), %error, "创建 fnOS /music socket 目录失败");
            return;
        }
    }

    // 上一次进程退出后可能留下一个没有监听者的 socket 文件。先尝试
    // connect：能连上说明官方应用或旧进程仍在用，绝对不能删；连不上
    // 才是残留文件，清理后重新 bind。
    if path.exists() || fs::symlink_metadata(&path).is_ok() {
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            tracing::warn!(
                socket = %path.display(),
                "fnOS /music socket 已被其他进程占用，Flux 不接管该入口"
            );
            return;
        }
        if let Err(error) = fs::remove_file(&path) {
            tracing::warn!(
                socket = %path.display(),
                %error,
                "清理残留的 fnOS /music socket 失败；请确认 FPK 使用 run-as: root"
            );
            return;
        }
    }

    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            tracing::warn!(
                socket = %path.display(),
                %error,
                "fnOS /music socket 仍被占用，Flux 未接管该入口"
            );
            return;
        }
        Err(error) => {
            tracing::warn!(
                socket = %path.display(),
                %error,
                "创建 fnOS /music socket 失败；请确认 FPK 使用 run-as: root，且 /var/run 可写"
            );
            return;
        }
    };

    // nginx worker 通常不是 root，socket 必须允许同机其他用户连接。
    if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o666)) {
        tracing::warn!(socket = %path.display(), %error, "设置 fnOS /music socket 权限失败");
    }

    let socket_path = path.clone();
    tokio::spawn(async move {
        tracing::info!(
            socket = %socket_path.display(),
            "fnOS /music 兼容入口已监听，官方飞牛音乐 App 可通过 5666/music 连接"
        );
        if let Err(error) = topcoat::serve(listener, music_dl::ui::router(state)).await {
            tracing::warn!(socket = %socket_path.display(), %error, "fnOS /music 兼容入口停止");
        }
    });
}

/// 完成数据库迁移、音源加载、任务恢复与定时任务启动。调用方已经先占住了
/// HTTP 端口，因此这些步骤再慢也不会让桌面入口显示连接被拒绝。
async fn initialize(manager: Arc<ConfigManager>) -> Result<Arc<AppState>> {
    let state = Arc::new(AppState::bootstrap(manager).await?);
    music_dl::app::set_startup_stage("恢复后台任务");
    tracing::info!("启动阶段：核心服务初始化完成，开始恢复后台任务");
    // 恢复下载任务、加载定时任务都可能访问网络或远程目录，不能挡住
    // Web 首屏；服务先就绪，这些工作在后台继续。
    let resume_state = state.clone();
    tokio::spawn(async move {
        match resume_state.engine.resume_pending().await {
            Ok(resumed) if resumed > 0 => {
                tracing::info!(count = resumed, "已恢复未完成的下载任务")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "恢复未完成下载任务失败"),
        }
    });
    state.cron.start();
    let cron_state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = cron_state.cron.reload().await {
            tracing::warn!(%error, "加载定时任务失败");
        }
    });
    state.updates.spawn_background();
    Ok(state)
}

/// 初始化阶段的最小 HTTP 应答：不解析业务路由，只回一个会自动刷新的
/// 503 页面，让浏览器（尤其是 fnOS 桌面 iframe）保持连接并自行重试。
async fn serve_starting_page(mut stream: tokio::net::TcpStream) {
    let mut head = [0u8; 512];
    let _ = tokio::time::timeout(Duration::from_millis(300), stream.read(&mut head)).await;
    let stage = music_dl::app::startup_stage()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let body = STARTING_PAGE.replace("<!--STAGE-->", &stage);
    let body = body.as_bytes();
    let header = format!(
        "HTTP/1.1 503 Service Unavailable\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Retry-After: 2\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.shutdown().await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn starting_page_is_served_before_routes_are_ready() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定测试端口");
        let addr = listener.local_addr().expect("读取测试端口");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("接受测试连接");
            serve_starting_page(stream).await;
        });

        let mut client = tokio::net::TcpStream::connect(addr)
            .await
            .expect("连接测试端口");
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
            .await
            .expect("发送请求");
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.expect("读取响应");
        let text = String::from_utf8_lossy(&response);

        assert!(
            text.starts_with("HTTP/1.1 503 Service Unavailable"),
            "{text}"
        );
        assert!(
            text.contains("Content-Type: text/html; charset=utf-8"),
            "{text}"
        );
        assert!(text.contains("Flux Music 正在启动"), "{text}");
        server.await.expect("启动页任务结束");
    }
}
