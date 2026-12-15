//! Login sessions for NetEase Cloud Music and QQ Music.
//!
//! NetEase exposes a pollable QR key. QQ Music uses the public QQ Connect
//! desktop flow: fetch a PNG QR plus `qrsig`, poll `ptqrlogin`, exchange the
//! callback for `p_skey`, authorize with QQ Connect, and finally call QQ
//! Music's `QQConnectLogin.LoginServer/QQLogin` endpoint. That final response
//! sets `uin` and `qm_keyst`, which is the same cookie pair the web player uses.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine;
use chrono::Local;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::{
    core::{MusicPlatform, QrLoginSession, QrLoginState},
    error::{AppError, Result},
    providers::http::{
        default_headers, with_cookie, Headers, HttpTransport, RawRequest, RawResponse,
    },
};

const NETEASE_REFERER: &str = "https://music.163.com/";
const QQ_APPID: &str = "716027609";
const QQ_THIRD_AID: &str = "100497308";
const QQ_U1: &str = "https://graph.qq.com/oauth2.0/login_jump";
const QQ_REFERER: &str = "https://y.qq.com/";
const QQ_AUTH_REFERER: &str = "https://graph.qq.com/";
const WECHAT_APPID: &str = "wx48db31d50e334801";
const WECHAT_REDIRECT: &str =
    "https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https://y.qq.com/";
const WECHAT_HREF: &str = "//y.gtimg.cn/mediastyle/music_v13/popup_wechat.css";
const SESSION_TTL: Duration = Duration::from_secs(300);

static PTUI_CB: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"ptuiCB\('([^']*)','([^']*)','([^']*)','([^']*)','([^']*)'").unwrap());
static WECHAT_QR_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:https://open\.weixin\.qq\.com)?/connect/qrcode/[A-Za-z0-9_-]+").unwrap()
});
static WECHAT_STATUS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:wx|ex)_errcode\s*=\s*(\d+).*?(?:wx|ex)_code\s*=\s*'([^']*)'").unwrap()
});

struct SessionEntry {
    session: QrLoginSession,
    created: Instant,
    kind: SessionKind,
}

#[derive(Clone)]
enum SessionKind {
    Netease,
    Qq(Arc<AsyncMutex<QqLoginState>>),
    Wechat(Arc<AsyncMutex<WechatLoginState>>),
}

struct QqLoginState {
    qrsig: String,
    ptqrtoken: String,
    o1v_id: String,
    cookies: CookieJar,
    completed: Option<(String, String)>,
}

struct WechatLoginState {
    uuid: String,
    cookies: CookieJar,
    completed: Option<(String, String)>,
}

/// A small domain-agnostic cookie jar. QQ's login hops across
/// `ptlogin2.qq.com`, `graph.qq.com` and `y.qq.com`, but all values that matter
/// are ultimately sent to `y.qq.com`, so names are enough here.
#[derive(Debug, Clone, Default)]
struct CookieJar {
    values: HashMap<String, String>,
}

impl CookieJar {
    fn absorb(&mut self, response: &RawResponse) {
        for header in response.header_values("set-cookie") {
            self.absorb_one(header);
        }
    }

    fn absorb_one(&mut self, header: &str) {
        let first = header.split(';').next().unwrap_or("").trim();
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let lower = header.to_ascii_lowercase();
        let expired = lower.contains("max-age=0")
            || lower.contains("expires=thu, 01 jan 1970")
            || lower.contains("expires=thu, 01-jan-1970");
        if expired {
            self.values.remove(name);
        } else {
            self.values
                .insert(name.to_string(), value.trim().to_string());
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn header(&self) -> String {
        let mut pairs = self
            .values
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>();
        // Stable output makes logs and account hints deterministic.
        pairs.sort();
        pairs.join("; ")
    }
}

pub struct QrLoginManager {
    transport: Arc<dyn HttpTransport>,
    sessions: parking_lot::RwLock<HashMap<String, SessionEntry>>,
}

impl std::fmt::Debug for QrLoginManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QrLoginManager")
            .field("sessions", &self.sessions.read().len())
            .finish()
    }
}

impl QrLoginManager {
    pub fn new(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            sessions: parking_lot::RwLock::new(HashMap::new()),
        }
    }

    fn netease_headers() -> Headers {
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), NETEASE_REFERER.to_string()));
        headers
    }

    fn qq_headers(referer: &str, cookie: Option<&str>) -> Headers {
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), referer.to_string()));
        headers.push(("Origin".to_string(), "https://y.qq.com".to_string()));
        with_cookie(&mut headers, cookie);
        headers
    }

    pub async fn create(&self, platform: MusicPlatform) -> Result<QrLoginSession> {
        match platform {
            MusicPlatform::Netease => self.create_netease().await,
            MusicPlatform::QQMusic => self.create_qq().await,
            MusicPlatform::Lx => Err(AppError::bad_request("LX 音源不需要登录")),
        }
    }

    /// QQ 音乐的微信扫码走 open.weixin.qq.com 的 qrconnect。网页版
    /// `wkframe/client/login.html` 只适合 QQ 音乐桌面客户端内嵌页，普通浏览器
    /// 没有 `window.external`，扫码后无法完成登录，因此这里直接实现服务端流程。
    pub async fn create_wechat(&self) -> Result<QrLoginSession> {
        let url = format!(
            "https://open.weixin.qq.com/connect/qrconnect?appid={WECHAT_APPID}&scope=snsapi_login&redirect_uri={}&href={}",
            crate::providers::encode_query(WECHAT_REDIRECT),
            crate::providers::encode_query(WECHAT_HREF)
        );
        let mut headers = default_headers();
        headers.push(("Referer".to_string(), "https://y.qq.com/".to_string()));
        let response = self
            .transport
            .send_raw(RawRequest::get(url, headers))
            .await?;
        if response.status != 200 {
            return Err(AppError::provider(format!(
                "微信二维码请求失败，HTTP {}",
                response.status
            )));
        }
        let html = response.text();
        let qr_url = WECHAT_QR_URL
            .find(&html)
            .map(|matched| matched.as_str().to_string())
            .ok_or_else(|| AppError::provider("微信未返回二维码地址"))?;
        let qr_url = if qr_url.starts_with("http://") || qr_url.starts_with("https://") {
            qr_url
        } else {
            format!("https://open.weixin.qq.com{qr_url}")
        };
        let uuid = qr_url
            .rsplit('/')
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| AppError::provider("微信二维码地址缺少 uuid"))?
            .to_string();

        let mut image_headers = default_headers();
        image_headers.push((
            "Referer".to_string(),
            "https://open.weixin.qq.com/".to_string(),
        ));
        let image = self
            .transport
            .send_raw(RawRequest::get(qr_url, image_headers))
            .await?;
        if image.status != 200 || image.body.is_empty() {
            return Err(AppError::provider(format!(
                "微信二维码图片请求失败，HTTP {}",
                image.status
            )));
        }
        let content_type = image
            .header_values("content-type")
            .next()
            .unwrap_or("image/png")
            .split(';')
            .next()
            .unwrap_or("image/png")
            .trim()
            .to_string();
        let base64 = base64::engine::general_purpose::STANDARD.encode(&image.body);
        let key = Uuid::new_v4().to_string();
        let session = QrLoginSession {
            platform: MusicPlatform::QQMusic,
            key: key.clone(),
            url: String::new(),
            image_data_url: Some(format!("data:{content_type};base64,{base64}")),
            created_at: Local::now(),
        };
        self.sessions.write().insert(
            key,
            SessionEntry {
                session: session.clone(),
                created: Instant::now(),
                kind: SessionKind::Wechat(Arc::new(AsyncMutex::new(WechatLoginState {
                    uuid,
                    cookies: CookieJar::default(),
                    completed: None,
                }))),
            },
        );
        Ok(session)
    }

    async fn create_netease(&self) -> Result<QrLoginSession> {
        let value = self
            .transport
            .post_form_json(
                "https://music.163.com/api/login/qrcode/unikey",
                &[("type".to_string(), "1".to_string())],
                &Self::netease_headers(),
            )
            .await?;
        if let Some(code) = value.get("code").and_then(Value::as_i64) {
            if code != 200 {
                return Err(AppError::provider(format!(
                    "网易云二维码创建失败，code={code}"
                )));
            }
        }
        let key = value
            .get("unikey")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| AppError::provider("网易云未返回 unikey"))?
            .to_string();
        let session = QrLoginSession {
            platform: MusicPlatform::Netease,
            url: format!("https://music.163.com/login?codekey={key}"),
            image_data_url: None,
            key: key.clone(),
            created_at: Local::now(),
        };
        self.sessions.write().insert(
            key,
            SessionEntry {
                session: session.clone(),
                created: Instant::now(),
                kind: SessionKind::Netease,
            },
        );
        Ok(session)
    }

    async fn create_qq(&self) -> Result<QrLoginSession> {
        let url = format!(
            "https://ssl.ptlogin2.qq.com/ptqrshow?appid={QQ_APPID}&e=2&l=M&s=3&d=72&v=4&t={}&daid=383&pt_3rd_aid={QQ_THIRD_AID}&u1={}",
            Uuid::new_v4().as_u128(),
            crate::providers::encode_query(QQ_U1)
        );
        let mut headers = Self::qq_headers(QQ_REFERER, None);
        headers.push((
            "Accept".to_string(),
            "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8".to_string(),
        ));
        let response = self
            .transport
            .send_raw(RawRequest::get(url, headers))
            .await?;
        if response.status != 200 {
            return Err(AppError::provider(format!(
                "QQ 音乐二维码请求失败，HTTP {}",
                response.status
            )));
        }
        if response.body.len() < 8 || &response.body[..4] != b"\x89PNG" {
            return Err(AppError::provider("QQ 音乐未返回 PNG 二维码"));
        }
        let qrsig = response
            .header_values("set-cookie")
            .find_map(|header| cookie_value(header, "qrsig"))
            .ok_or_else(|| AppError::provider("QQ 音乐未返回 qrsig"))?;
        let ptqrtoken = hash33(&qrsig).to_string();
        let image = base64::engine::general_purpose::STANDARD.encode(&response.body);
        let key = Uuid::new_v4().to_string();
        let session = QrLoginSession {
            platform: MusicPlatform::QQMusic,
            key: key.clone(),
            url: String::new(),
            image_data_url: Some(format!("data:image/png;base64,{image}")),
            created_at: Local::now(),
        };
        self.sessions.write().insert(
            key,
            SessionEntry {
                session: session.clone(),
                created: Instant::now(),
                kind: SessionKind::Qq(Arc::new(AsyncMutex::new(QqLoginState {
                    qrsig,
                    ptqrtoken,
                    o1v_id: Uuid::new_v4().simple().to_string(),
                    cookies: CookieJar::default(),
                    completed: None,
                }))),
            },
        );
        Ok(session)
    }

    pub async fn poll(&self, key: &str) -> Result<QrLoginState> {
        let entry = self.sessions.read().get(key).map(|entry| {
            (
                entry.session.clone(),
                entry.created.elapsed(),
                entry.kind.clone(),
            )
        });
        let Some((_session, elapsed, kind)) = entry else {
            return Err(AppError::NotFound("二维码会话不存在或已过期".to_string()));
        };
        if elapsed > SESSION_TTL {
            return Ok(QrLoginState::Expired);
        }
        match kind {
            SessionKind::Netease => self.poll_netease(key).await,
            SessionKind::Qq(state) => {
                let mut state = state.lock().await;
                self.poll_qq(&mut state).await
            }
            SessionKind::Wechat(state) => {
                let mut state = state.lock().await;
                self.poll_wechat(&mut state).await
            }
        }
    }

    async fn poll_netease(&self, key: &str) -> Result<QrLoginState> {
        let url = format!(
            "https://music.163.com/api/login/qrcode/client/login?key={}&type=1&_={}",
            crate::providers::encode_query(key),
            chrono::Utc::now().timestamp_millis()
        );
        let value = self
            .transport
            .get_json(&url, &Self::netease_headers())
            .await?;
        let code = value.get("code").and_then(Value::as_i64).unwrap_or(801);
        let state = match code {
            800 => QrLoginState::Expired,
            801 => QrLoginState::Waiting,
            802 => QrLoginState::Scanned,
            803 => {
                let cookie = value
                    .get("cookie")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if cookie.is_empty() {
                    return Err(AppError::provider("扫码成功但未返回 Cookie"));
                }
                QrLoginState::Confirmed {
                    cookie,
                    nickname: value
                        .get("nickname")
                        .and_then(Value::as_str)
                        .unwrap_or("网易云用户")
                        .to_string(),
                }
            }
            other => {
                return Err(AppError::provider(format!("未知的扫码状态：{other}")));
            }
        };
        Ok(state)
    }

    async fn poll_wechat(&self, state: &mut WechatLoginState) -> Result<QrLoginState> {
        if let Some((cookie, nickname)) = &state.completed {
            return Ok(QrLoginState::Confirmed {
                cookie: cookie.clone(),
                nickname: nickname.clone(),
            });
        }
        let url = format!(
            "https://long.open.weixin.qq.com/connect/l/qrconnect?uuid={}&_={}",
            crate::providers::encode_query(&state.uuid),
            chrono::Utc::now().timestamp_millis()
        );
        let mut headers = default_headers();
        headers.push((
            "Referer".to_string(),
            "https://open.weixin.qq.com/".to_string(),
        ));
        with_cookie(&mut headers, Some(&state.cookies.header()));
        let response = match tokio::time::timeout(
            Duration::from_secs(12),
            self.transport.send_raw(RawRequest::get(url, headers)),
        )
        .await
        {
            Ok(response) => response?,
            Err(_) => return Ok(QrLoginState::Waiting),
        };
        state.cookies.absorb(&response);
        let body = response.text();
        if body.trim().is_empty() {
            return Ok(QrLoginState::Waiting);
        }
        let Some(caps) = WECHAT_STATUS.captures(&body) else {
            return Err(AppError::provider(format!(
                "微信登录轮询返回异常：{}",
                crate::providers::http::truncate(&body, 120)
            )));
        };
        let errcode = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let code = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        match errcode {
            "408" => Ok(QrLoginState::Waiting),
            "404" => Ok(QrLoginState::Scanned),
            "405" if !code.is_empty() => self.login_wechat(state, code).await,
            "403" | "402" => Err(AppError::provider("微信登录已取消，请重新扫码")),
            other => Err(AppError::provider(format!("微信登录失败（{other}）"))),
        }
    }

    async fn login_wechat(&self, state: &mut WechatLoginState, code: &str) -> Result<QrLoginState> {
        let body = serde_json::to_vec(&json!({
            "comm": {
                "g_tk": get_gtk(""),
                "tmeAppID": "qqmusic",
                "tmeLoginType": "1",
                "platform": "yqq",
                "ct": 24,
                "cv": 0
            },
            "req": {
                "module": "music.login.LoginServer",
                "method": "Login",
                "param": {"strAppid": WECHAT_APPID, "code": code}
            }
        }))?;
        let mut headers = default_headers();
        let referer = format!(
            "https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https%3A%2F%2Fy.qq.com%2F&code={}&state=",
            crate::providers::encode_query(code)
        );
        headers.push(("Referer".to_string(), referer));
        headers.push(("Origin".to_string(), "https://y.qq.com".to_string()));
        headers.push((
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ));
        with_cookie(&mut headers, Some(&state.cookies.header()));
        let login = self
            .transport
            .send_raw(RawRequest::post_body(
                "https://u.y.qq.com/cgi-bin/musicu.fcg",
                body,
                headers,
            ))
            .await?;
        state.cookies.absorb(&login);
        let value: Value = serde_json::from_slice(&login.body).unwrap_or(Value::Null);
        let has_key = state
            .cookies
            .get("qm_keyst")
            .or_else(|| state.cookies.get("qqmusic_key"))
            .is_some_and(|value| !value.is_empty());
        let has_user = ["uin", "p_uin", "qqmusic_uin", "wxuin"].iter().any(|name| {
            state
                .cookies
                .get(name)
                .is_some_and(|value| !value.is_empty())
        });
        if !has_key || !has_user {
            let message = value
                .get("req")
                .and_then(|req| req.get("data"))
                .and_then(|data| data.get("msg"))
                .or_else(|| value.get("msg"))
                .and_then(Value::as_str)
                .unwrap_or("QQ 音乐未返回登录 Cookie");
            return Err(AppError::provider(format!("微信登录失败：{message}")));
        }
        let cookie = state.cookies.header();
        state.completed = Some((cookie.clone(), "QQ 音乐账号".to_string()));
        Ok(QrLoginState::Confirmed {
            cookie,
            nickname: "QQ 音乐账号".to_string(),
        })
    }

    async fn poll_qq(&self, state: &mut QqLoginState) -> Result<QrLoginState> {
        if let Some((cookie, nickname)) = &state.completed {
            return Ok(QrLoginState::Confirmed {
                cookie: cookie.clone(),
                nickname: nickname.clone(),
            });
        }

        let mut headers =
            Self::qq_headers(QQ_AUTH_REFERER, Some(&format!("qrsig={}", state.qrsig)));
        headers.push((
            "Accept".to_string(),
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
        ));
        let poll_url = format!(
            "https://ssl.ptlogin2.qq.com/ptqrlogin?u1={}&ptqrtoken={}&ptredirect=0&h=1&t=1&g=1&from_ui=1&ptlang=2052&action=0-0-{}&js_ver=23111510&js_type=1&login_sig=&pt_uistyle=40&aid={QQ_APPID}&daid=383&pt_3rd_aid={QQ_THIRD_AID}&o1vId={}&has_onekey=1&pt_js_version=v1.48.1",
            crate::providers::encode_query(QQ_U1),
            state.ptqrtoken,
            chrono::Utc::now().timestamp_millis(),
            state.o1v_id
        );
        let response = self
            .transport
            .send_raw(RawRequest::get(poll_url, headers))
            .await?;
        state.cookies.absorb(&response);
        let body = response.text();
        let Some(caps) = PTUI_CB.captures(&body) else {
            return Err(AppError::provider(format!(
                "QQ 登录轮询返回异常：{}",
                crate::providers::http::truncate(&body, 120)
            )));
        };
        let code = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let message = caps.get(5).map(|m| m.as_str()).unwrap_or("");
        if let Some(state) = qq_state_from_code(code, message)? {
            return Ok(state);
        }

        let callback = decode_qq_url(caps.get(3).map(|m| m.as_str()).unwrap_or(""));
        if callback.is_empty()
            || !(callback.starts_with("https://") || callback.starts_with("http://"))
        {
            return Err(AppError::provider("QQ 登录成功但未返回回调地址"));
        }
        let callback_response = self
            .transport
            .send_raw(
                RawRequest::get(
                    callback,
                    Self::qq_headers(QQ_AUTH_REFERER, Some(&state.cookies.header())),
                )
                .without_redirects(),
            )
            .await?;
        state.cookies.absorb(&callback_response);

        let p_skey = state
            .cookies
            .get("p_skey")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| AppError::provider("QQ 登录未返回 p_skey"))?
            .to_string();
        let gtk = get_gtk(&p_skey);
        let auth_time = Local::now()
            .format("%a %b %d %Y %H:%M:%S GMT%z (China Standard Time)")
            .to_string();
        let form = vec![
            ("response_type".to_string(), "code".to_string()),
            ("client_id".to_string(), QQ_THIRD_AID.to_string()),
            (
                "redirect_uri".to_string(),
                "https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https://y.qq.com/"
                    .to_string(),
            ),
            (
                "scope".to_string(),
                "get_user_info,get_app_friends".to_string(),
            ),
            ("state".to_string(), "state".to_string()),
            ("switch".to_string(), String::new()),
            ("from_ptlogin".to_string(), "1".to_string()),
            ("src".to_string(), "1".to_string()),
            ("update_auth".to_string(), "1".to_string()),
            ("openapi".to_string(), "1010_1030".to_string()),
            ("g_tk".to_string(), gtk.to_string()),
            ("auth_time".to_string(), auth_time),
            ("ui".to_string(), Uuid::new_v4().to_string().to_uppercase()),
        ];
        let authorize = self
            .transport
            .send_raw(
                RawRequest::post_form(
                    "https://graph.qq.com/oauth2.0/authorize",
                    form,
                    Self::qq_headers(QQ_AUTH_REFERER, Some(&state.cookies.header())),
                )
                .without_redirects(),
            )
            .await?;
        state.cookies.absorb(&authorize);
        let location = authorize
            .header_values("location")
            .next()
            .map(ToString::to_string)
            .or_else(|| {
                authorize
                    .text()
                    .split(['\'', '"', ' '])
                    .find(|part| part.contains("code="))
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        let code = code_from_location(&location)
            .ok_or_else(|| AppError::provider("QQ 授权未返回 code"))?;

        let body = serde_json::to_vec(&json!({
            "comm": {"g_tk": gtk, "platform": "yqq", "ct": 24, "cv": 0},
            "req": {
                "module": "QQConnectLogin.LoginServer",
                "method": "QQLogin",
                "param": {"code": code}
            }
        }))?;
        let mut headers = Self::qq_headers(QQ_REFERER, Some(&state.cookies.header()));
        headers.push((
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ));
        let login = self
            .transport
            .send_raw(RawRequest::post_body(
                "https://u.y.qq.com/cgi-bin/musicu.fcg",
                body,
                headers,
            ))
            .await?;
        state.cookies.absorb(&login);
        let value: Value = serde_json::from_slice(&login.body).unwrap_or(Value::Null);
        let api_code = value
            .get("req")
            .and_then(|req| req.get("code"))
            .or_else(|| value.get("code"))
            .and_then(Value::as_i64);
        let has_key = state
            .cookies
            .get("qm_keyst")
            .or_else(|| state.cookies.get("qqmusic_key"))
            .is_some_and(|value| !value.is_empty());
        if !has_key || (api_code.is_some() && api_code != Some(0)) {
            let message = value
                .get("req")
                .and_then(|req| req.get("data"))
                .and_then(|data| data.get("msg"))
                .or_else(|| value.get("msg"))
                .and_then(Value::as_str)
                .unwrap_or("未返回 qm_keyst");
            return Err(AppError::provider(format!("QQ 音乐登录失败：{message}")));
        }
        let cookie = state.cookies.header();
        state.completed = Some((cookie.clone(), "QQ 音乐账号".to_string()));
        Ok(QrLoginState::Confirmed {
            cookie,
            nickname: "QQ 音乐账号".to_string(),
        })
    }

    pub fn get(&self, key: &str) -> Option<QrLoginSession> {
        self.sessions
            .read()
            .get(key)
            .map(|entry| entry.session.clone())
    }

    /// 过期后重新生成二维码时使用的平台键；微信会话要回到微信入口。
    pub fn platform_key(&self, key: &str) -> Option<&'static str> {
        self.sessions
            .read()
            .get(key)
            .map(|entry| match &entry.kind {
                SessionKind::Wechat(_) => "wechat",
                _ => entry.session.platform.key(),
            })
    }

    pub fn prune(&self) {
        self.sessions
            .write()
            .retain(|_, entry| entry.created.elapsed() < SESSION_TTL * 2);
    }
}

/// QQ `ptqrlogin` returns 66 while waiting, 67 after the phone scans and
/// before confirmation, 65 after the QR expires, and 0 after confirmation.
fn qq_state_from_code(code: &str, message: &str) -> Result<Option<QrLoginState>> {
    match code {
        "66" => Ok(Some(QrLoginState::Waiting)),
        "67" => Ok(Some(QrLoginState::Scanned)),
        "65" => Ok(Some(QrLoginState::Expired)),
        "0" => Ok(None),
        _other if message.contains("失效") => Ok(Some(QrLoginState::Expired)),
        other => Err(AppError::provider(format!(
            "QQ 登录失败（{other}）：{message}"
        ))),
    }
}

/// JavaScript `charCodeAt`-style hash used by `ptqrtoken`.
fn hash33(input: &str) -> u32 {
    let mut hash: u32 = 0;
    for ch in input.chars() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_add(hash)
            .wrapping_add(ch as u32);
    }
    hash & 0x7fff_ffff
}

/// QQ's `g_tk` hash (djb2 variant, seed 5381).
fn get_gtk(p_skey: &str) -> u32 {
    let mut hash: u32 = 5381;
    for ch in p_skey.chars() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_add(hash)
            .wrapping_add(ch as u32);
    }
    hash & 0x7fff_ffff
}

fn cookie_value(header: &str, name: &str) -> Option<String> {
    let first = header.split(';').next()?.trim();
    let (key, value) = first.split_once('=')?;
    (key.trim() == name && !value.trim().is_empty()).then(|| value.trim().to_string())
}

fn decode_qq_url(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("\\x26", "&")
        .replace("\\/", "/")
        .trim()
        .to_string()
}

fn code_from_location(location: &str) -> Option<String> {
    let url = url::Url::parse(location).ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "code")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct Mock {
        value: Mutex<Value>,
    }

    #[async_trait]
    impl HttpTransport for Mock {
        async fn get_json(&self, _url: &str, _headers: &Headers) -> Result<Value> {
            Ok(self.value.lock().unwrap().clone())
        }

        async fn post_form_json(
            &self,
            _url: &str,
            _form: &[(String, String)],
            _headers: &Headers,
        ) -> Result<Value> {
            Ok(self.value.lock().unwrap().clone())
        }

        async fn post_json(&self, _url: &str, _body: &Value, _headers: &Headers) -> Result<Value> {
            Ok(self.value.lock().unwrap().clone())
        }

        async fn get_bytes(&self, _url: &str, _headers: &Headers) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn creates_and_polls_netease_session() {
        let mock = Arc::new(Mock {
            value: Mutex::new(json!({"code": 200, "unikey": "abc"})),
        });
        let manager = QrLoginManager::new(mock.clone());
        let session = manager.create(MusicPlatform::Netease).await.unwrap();
        assert!(session.url.contains("codekey=abc"));
        assert!(session.image_data_url.is_none());

        *mock.value.lock().unwrap() = json!({"code": 802});
        assert_eq!(manager.poll("abc").await.unwrap(), QrLoginState::Scanned);

        *mock.value.lock().unwrap() =
            json!({"code": 803, "cookie": "MUSIC_U=x", "nickname": "小明"});
        match manager.poll("abc").await.unwrap() {
            QrLoginState::Confirmed { cookie, nickname } => {
                assert_eq!(cookie, "MUSIC_U=x");
                assert_eq!(nickname, "小明");
            }
            other => panic!("unexpected state: {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_unknown_session() {
        let manager = QrLoginManager::new(Arc::new(Mock {
            value: Mutex::new(json!({})),
        }));
        assert!(manager.poll("nope").await.is_err());
    }

    #[test]
    fn computes_qq_hashes() {
        // Values produced by the reference JavaScript implementation.
        assert_eq!(hash33("qrsig-test"), 1_341_976_211);
        assert_eq!(get_gtk("p_skey-test"), 1_404_666_077);
    }

    #[test]
    fn parses_cookie_jar_and_location() {
        let mut jar = CookieJar::default();
        jar.absorb_one("qrsig=abc; Path=/; Domain=ptlogin2.qq.com; Secure;");
        jar.absorb_one("p_skey=xyz; Path=/; Domain=qq.com;");
        assert_eq!(jar.get("qrsig"), Some("abc"));
        assert_eq!(jar.get("p_skey"), Some("xyz"));
        assert!(jar.header().contains("p_skey=xyz"));

        assert_eq!(
            code_from_location("https://y.qq.com/portal/wx_redirect.html?code=ABC&state=state"),
            Some("ABC".to_string())
        );
    }

    #[test]
    fn maps_qq_scan_status_codes() {
        assert_eq!(
            qq_state_from_code("66", "二维码未失效").unwrap(),
            Some(QrLoginState::Waiting)
        );
        assert_eq!(
            qq_state_from_code("67", "二维码已扫描，等待您确认").unwrap(),
            Some(QrLoginState::Scanned)
        );
        assert_eq!(
            qq_state_from_code("65", "二维码已失效").unwrap(),
            Some(QrLoginState::Expired)
        );
        assert_eq!(qq_state_from_code("0", "登录成功").unwrap(), None);
    }

    #[test]
    fn parses_ptui_callback() {
        let body = "ptuiCB('67','0','','0','二维码已扫描，等待您确认', '')";
        let caps = PTUI_CB.captures(body).unwrap();
        assert_eq!(caps.get(1).unwrap().as_str(), "67");
        assert_eq!(caps.get(5).unwrap().as_str(), "二维码已扫描，等待您确认");
    }

    #[derive(Debug, Default)]
    struct QqMock {
        stage: Mutex<usize>,
    }

    #[async_trait]
    impl HttpTransport for QqMock {
        async fn get_json(&self, _url: &str, _headers: &Headers) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn post_form_json(
            &self,
            _url: &str,
            _form: &[(String, String)],
            _headers: &Headers,
        ) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn post_json(&self, _url: &str, _body: &Value, _headers: &Headers) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn get_bytes(&self, _url: &str, _headers: &Headers) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }

        async fn send_raw(&self, request: RawRequest) -> Result<RawResponse> {
            let mut stage = self.stage.lock().unwrap();
            *stage += 1;
            let (status, headers, body) = match *stage {
                1 => (
                    200,
                    vec![("Set-Cookie".to_string(), "qrsig=test-qrsig; Path=/".to_string())],
                    b"\x89PNG\r\n\x1a\nfake".to_vec(),
                ),
                2 => (
                    200,
                    vec![(
                        "Set-Cookie".to_string(),
                        "uin=o123456; Path=/; Domain=qq.com".to_string(),
                    )],
                    b"ptuiCB('0','0','https://ptlogin2.qq.com/check_sig?uin=o123456&token=x','0','login ok','')"
                        .to_vec(),
                ),
                3 => (
                    302,
                    vec![
                        (
                            "Set-Cookie".to_string(),
                            "p_skey=TESTPSKEY; Path=/; Domain=qq.com".to_string(),
                        ),
                        (
                            "Set-Cookie".to_string(),
                            "uin=o123456; Path=/; Domain=qq.com".to_string(),
                        ),
                    ],
                    Vec::new(),
                ),
                4 => (
                    302,
                    vec![(
                        "Location".to_string(),
                        "https://y.qq.com/portal/wx_redirect.html?code=TESTCODE&state=state"
                            .to_string(),
                    )],
                    Vec::new(),
                ),
                5 => (
                    200,
                    vec![(
                        "Set-Cookie".to_string(),
                        "qm_keyst=TESTKEY; Path=/; Domain=qq.com".to_string(),
                    )],
                    br#"{"req":{"code":0}}"#.to_vec(),
                ),
                other => panic!("unexpected QQ request #{other}: {}", request.url),
            };
            Ok(RawResponse {
                status,
                headers,
                body,
                final_url: request.url,
            })
        }
    }

    #[derive(Debug, Default)]
    struct WechatMock {
        stage: Mutex<usize>,
    }

    #[async_trait]
    impl HttpTransport for WechatMock {
        async fn get_json(&self, _url: &str, _headers: &Headers) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn post_form_json(
            &self,
            _url: &str,
            _form: &[(String, String)],
            _headers: &Headers,
        ) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn post_json(&self, _url: &str, _body: &Value, _headers: &Headers) -> Result<Value> {
            Ok(Value::Null)
        }

        async fn get_bytes(&self, _url: &str, _headers: &Headers) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }

        async fn send_raw(&self, request: RawRequest) -> Result<RawResponse> {
            let mut stage = self.stage.lock().unwrap();
            *stage += 1;
            let (status, headers, body) = match *stage {
                1 => (
                    200,
                    vec![("Content-Type".to_string(), "text/html".to_string())],
                    br#"<img src="/connect/qrcode/test-uuid">"#.to_vec(),
                ),
                2 => (
                    200,
                    vec![("Content-Type".to_string(), "image/png".to_string())],
                    b"\x89PNG\r\n\x1a\nfake".to_vec(),
                ),
                3 => (
                    200,
                    vec![("Content-Type".to_string(), "text/plain".to_string())],
                    b"window.wx_errcode=408;window.wx_code='';".to_vec(),
                ),
                4 => (
                    200,
                    vec![("Content-Type".to_string(), "text/plain".to_string())],
                    b"window.wx_errcode=405;window.wx_code='TESTCODE';".to_vec(),
                ),
                5 => (
                    200,
                    vec![
                        (
                            "Set-Cookie".to_string(),
                            "qm_keyst=TESTKEY; Path=/; Domain=qq.com".to_string(),
                        ),
                        (
                            "Set-Cookie".to_string(),
                            "uin=o123456; Path=/; Domain=qq.com".to_string(),
                        ),
                    ],
                    br#"{"req":{"code":0}}"#.to_vec(),
                ),
                other => panic!("unexpected WeChat request #{other}: {}", request.url),
            };
            Ok(RawResponse {
                status,
                headers,
                body,
                final_url: request.url,
            })
        }
    }

    #[tokio::test]
    async fn completes_wechat_qr_flow() {
        let manager = QrLoginManager::new(Arc::new(WechatMock::default()));
        let session = manager.create_wechat().await.unwrap();
        assert!(session
            .image_data_url
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert_eq!(
            manager.poll(&session.key).await.unwrap(),
            QrLoginState::Waiting
        );
        match manager.poll(&session.key).await.unwrap() {
            QrLoginState::Confirmed { cookie, .. } => {
                assert!(cookie.contains("uin=o123456"));
                assert!(cookie.contains("qm_keyst=TESTKEY"));
            }
            other => panic!("unexpected state: {other:?}"),
        }
    }

    #[tokio::test]
    async fn completes_qq_qr_flow() {
        let manager = QrLoginManager::new(Arc::new(QqMock::default()));
        let session = manager.create(MusicPlatform::QQMusic).await.unwrap();
        assert!(session
            .image_data_url
            .unwrap()
            .starts_with("data:image/png;base64,"));
        match manager.poll(&session.key).await.unwrap() {
            QrLoginState::Confirmed { cookie, .. } => {
                assert!(cookie.contains("uin=o123456"));
                assert!(cookie.contains("qm_keyst=TESTKEY"));
            }
            other => panic!("unexpected state: {other:?}"),
        }
    }
}
