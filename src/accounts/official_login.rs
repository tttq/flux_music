//! Drives a real Chromium browser window for QQ Music login methods that have
//! no public server-side flow (WeChat QR and phone login).
//!
//! The browser is launched with a throw-away profile and a local DevTools
//! endpoint. The user completes the official login flow in that window; the
//! server then reads only QQ Music cookies and closes the browser. Nothing is
//! injected into the page and no credentials are typed into this application.

use std::{
    collections::HashMap,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::{
    core::MusicPlatform,
    error::{AppError, Result},
};

const LOGIN_TTL: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficialLoginMethod {
    Wechat,
    Phone,
}

impl OfficialLoginMethod {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wechat" | "wx" => Ok(Self::Wechat),
            "phone" | "mobile" => Ok(Self::Phone),
            other => Err(AppError::bad_request(format!("未知的登录方式：{other}"))),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wechat => "微信扫码",
            Self::Phone => "手机号登录",
        }
    }

    fn url(self) -> &'static str {
        match self {
            // QQ Music's official WeChat QR page. It embeds the official
            // open.weixin.qq.com qrconnect frame and sets y.qq.com cookies
            // after a successful scan.
            Self::Wechat => "https://y.qq.com/wkframe/client/login.html",
            // The official desktop site. It offers QQ / WeChat / phone entry
            // points depending on the current rollout.
            Self::Phone => "https://y.qq.com/",
        }
    }
}

#[derive(Debug, Clone)]
pub enum OfficialLoginState {
    Waiting,
    Confirmed { cookie: String },
    Failed(String),
    Expired,
}

#[derive(Debug, Clone)]
pub struct OfficialLoginSession {
    pub key: String,
    pub method: OfficialLoginMethod,
}

struct SessionEntry {
    method: OfficialLoginMethod,
    created: std::time::Instant,
    state: Arc<Mutex<OfficialLoginState>>,
    child: Arc<Mutex<Option<Child>>>,
    profile_dir: PathBuf,
}

#[derive(Default)]
pub struct OfficialLoginManager {
    sessions: RwLock<HashMap<String, Arc<SessionEntry>>>,
}

impl OfficialLoginManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&self, method: OfficialLoginMethod) -> Result<OfficialLoginSession> {
        let browser = find_browser().ok_or_else(|| {
            AppError::Unsupported(
                "未找到 Edge 或 Chrome。请先安装 Chromium 浏览器，或改用粘贴 Cookie。".to_string(),
            )
        })?;
        let port = free_port()?;
        let profile_dir = std::env::temp_dir().join(format!(
            "flux-music-official-login-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&profile_dir)
            .map_err(|error| AppError::internal(format!("创建登录临时目录失败：{error}")))?;

        let mut command = Command::new(&browser);
        command
            .arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-allow-origins=*")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-mode")
            .arg("--disable-sync")
            .arg("--disable-features=msEdgeSyncConfirmationDialog,EdgeSyncConfirmationDialog,msEdgeFirstRunExperience")
            .arg("--window-size=1000,820")
            .arg(method.url())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().map_err(|error| {
            let _ = std::fs::remove_dir_all(&profile_dir);
            AppError::internal(format!("启动官方登录浏览器失败：{error}"))
        })?;

        let key = Uuid::new_v4().to_string();
        let state = Arc::new(Mutex::new(OfficialLoginState::Waiting));
        let child_slot = Arc::new(Mutex::new(Some(child)));
        let entry = Arc::new(SessionEntry {
            method,
            created: std::time::Instant::now(),
            state: state.clone(),
            child: child_slot.clone(),
            profile_dir: profile_dir.clone(),
        });
        self.sessions.write().insert(key.clone(), entry);

        tokio::spawn(async move {
            run_browser(port, profile_dir, child_slot, state).await;
        });
        Ok(OfficialLoginSession { key, method })
    }

    pub async fn poll(&self, key: &str) -> Result<OfficialLoginState> {
        let entry = self
            .sessions
            .read()
            .get(key)
            .cloned()
            .ok_or_else(|| AppError::NotFound("官方登录会话不存在或已完成".to_string()))?;
        if entry.created.elapsed() > LOGIN_TTL {
            let mut state = entry.state.lock().await;
            *state = OfficialLoginState::Expired;
        }
        let state = entry.state.lock().await.clone();
        Ok(state)
    }

    pub fn consume(&self, key: &str) {
        if let Some(entry) = self.sessions.write().remove(key) {
            let child = entry.child.clone();
            let profile_dir = entry.profile_dir.clone();
            tokio::spawn(async move {
                let mut slot = child.lock().await;
                if let Some(mut child) = slot.take() {
                    kill_browser(&mut child);
                }
                drop(slot);
                let _ = std::fs::remove_dir_all(profile_dir);
            });
        }
    }

    pub fn prune(&self) {
        self.sessions
            .write()
            .retain(|_, entry| entry.created.elapsed() < LOGIN_TTL * 2);
    }

    pub fn method(&self, key: &str) -> Option<OfficialLoginMethod> {
        self.sessions.read().get(key).map(|entry| entry.method)
    }
}

async fn run_browser(
    port: u16,
    profile_dir: PathBuf,
    child: Arc<Mutex<Option<Child>>>,
    state: Arc<Mutex<OfficialLoginState>>,
) {
    let deadline = std::time::Instant::now() + LOGIN_TTL;
    let mut consecutive_errors = 0usize;
    let result = loop {
        if std::time::Instant::now() >= deadline {
            break OfficialLoginState::Expired;
        }
        match read_cookies(port).await {
            Ok(cookies) => {
                consecutive_errors = 0;
                if let Some(cookie) = qq_cookie_header(&cookies) {
                    break OfficialLoginState::Confirmed { cookie };
                }
            }
            Err(error) => {
                consecutive_errors += 1;
                if consecutive_errors >= 10 {
                    break OfficialLoginState::Failed(error.user_message());
                }
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    *state.lock().await = result;

    let mut slot = child.lock().await;
    if let Some(mut child) = slot.take() {
        kill_browser(&mut child);
    }
    drop(slot);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let _ = std::fs::remove_dir_all(&profile_dir);
}

async fn read_cookies(port: u16) -> Result<Vec<BrowserCookie>> {
    let ws_url = page_websocket(port).await?;
    let (mut socket, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|error| AppError::provider(format!("连接官方登录浏览器失败：{error}")))?;
    socket
        .send(Message::Text(
            json!({"id": 1, "method": "Storage.getCookies", "params": {}})
                .to_string()
                .into(),
        ))
        .await
        .map_err(|error| AppError::provider(format!("读取登录 Cookie 失败：{error}")))?;
    let response = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = socket.next().await {
            let message = message
                .map_err(|error| AppError::provider(format!("读取登录 Cookie 失败：{error}")))?;
            let Message::Text(text) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(text.as_str())
                .map_err(|error| AppError::provider(format!("解析 Cookie 响应失败：{error}")))?;
            if value.get("id").and_then(Value::as_i64) == Some(1) {
                return Ok(value);
            }
        }
        Err(AppError::provider("登录浏览器已关闭"))
    })
    .await
    .map_err(|_| AppError::provider("读取登录 Cookie 超时"))??;
    let cookies = response
        .get("result")
        .and_then(|result| result.get("cookies"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let _ = socket.close(None).await;
    cookies
        .into_iter()
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|error| AppError::provider(format!("解析 Cookie 失败：{error}")))
        })
        .collect()
}

async fn page_websocket(port: u16) -> Result<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|error| AppError::internal(format!("初始化本地浏览器客户端失败：{error}")))?;
    let url = format!("http://127.0.0.1:{port}/json/list");
    let value: Value = client
        .get(&url)
        .send()
        .await
        .map_err(|error| AppError::provider(format!("官方登录浏览器尚未就绪：{error}")))?
        .json()
        .await
        .map_err(|error| AppError::provider(format!("读取浏览器页面列表失败：{error}")))?;
    value
        .as_array()
        .and_then(|pages| {
            pages
                .iter()
                .find(|page| {
                    page.get("type").and_then(Value::as_str) == Some("page")
                        && page
                            .get("url")
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.contains("y.qq.com"))
                })
                .or_else(|| {
                    pages
                        .iter()
                        .find(|page| page.get("type").and_then(Value::as_str) == Some("page"))
                })
        })
        .and_then(|page| page.get("webSocketDebuggerUrl"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| AppError::provider("官方登录浏览器没有可用页面"))
}

fn kill_browser(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| AppError::internal(format!("分配登录端口失败：{error}")))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| AppError::internal(format!("读取登录端口失败：{error}")))
}

fn find_browser() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FLUX_BROWSER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        vec![
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/bin/google-chrome"),
            PathBuf::from("/usr/bin/chromium"),
            PathBuf::from("/usr/bin/chromium-browser"),
            PathBuf::from("/usr/bin/microsoft-edge"),
        ]
    };
    candidates.into_iter().find(|path| path.is_file())
}

#[derive(Debug, Clone, Deserialize)]
struct BrowserCookie {
    name: String,
    value: String,
    #[serde(default)]
    domain: String,
}

const ALLOWED_COOKIES: &[&str] = &[
    "uin",
    "p_uin",
    "qqmusic_uin",
    "wxuin",
    "qm_keyst",
    "qqmusic_key",
    "skey",
    "p_skey",
    "wxopenid",
    "wxunionid",
    "wxrefresh_token",
    "wxnickname",
    "wxheadimgurl",
    "login_type",
    "euin",
    "psrf_qqunionid",
    "psrf_qqopenid",
    "psrf_musickey_createtime",
    "psrf_access_token_expiresAt",
    "psrf_qqrefresh_token",
    "music_ignore_pskey",
    "ts_uid",
    "yqq_stat",
];

fn qq_cookie_header(cookies: &[BrowserCookie]) -> Option<String> {
    let mut values = HashMap::<String, String>::new();
    for cookie in cookies {
        if !cookie.domain.trim_start_matches('.').ends_with("qq.com") {
            continue;
        }
        if !ALLOWED_COOKIES.contains(&cookie.name.as_str()) || cookie.value.is_empty() {
            continue;
        }
        values.insert(cookie.name.clone(), cookie.value.clone());
    }
    let has_key = values
        .get("qm_keyst")
        .or_else(|| values.get("qqmusic_key"))
        .is_some_and(|value| !value.is_empty());
    let has_user = ["uin", "p_uin", "qqmusic_uin", "wxuin"]
        .iter()
        .any(|name| values.get(*name).is_some_and(|value| !value.is_empty()));
    if !has_key || !has_user {
        return None;
    }
    let mut names = values.keys().cloned().collect::<Vec<_>>();
    names.sort_by_key(|name| match name.as_str() {
        "uin" | "wxuin" | "p_uin" | "qqmusic_uin" => 0,
        "qm_keyst" | "qqmusic_key" => 1,
        _ => 2,
    });
    Some(
        names
            .into_iter()
            .map(|name| format!("{name}={}", values[&name]))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// The browser login is used for QQ Music only; this keeps call sites explicit.
pub fn platform() -> MusicPlatform {
    MusicPlatform::QQMusic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_cookie_header_only_when_logged_in() {
        let cookies = vec![
            BrowserCookie {
                name: "uin".into(),
                value: "o123456".into(),
                domain: ".qq.com".into(),
            },
            BrowserCookie {
                name: "qm_keyst".into(),
                value: "secret".into(),
                domain: ".qq.com".into(),
            },
            BrowserCookie {
                name: "unrelated".into(),
                value: "x".into(),
                domain: ".example.com".into(),
            },
        ];
        let header = qq_cookie_header(&cookies).unwrap();
        assert!(header.starts_with("uin=o123456"));
        assert!(header.contains("qm_keyst=secret"));
        assert!(!header.contains("unrelated"));

        assert!(qq_cookie_header(&cookies[..1]).is_none());
    }

    #[test]
    fn rejects_unknown_method() {
        assert!(OfficialLoginMethod::parse("qq").is_err());
        assert_eq!(
            OfficialLoginMethod::parse("wechat").unwrap(),
            OfficialLoginMethod::Wechat
        );
    }
}
