//! 兼容层的会话管理：令牌提取、登录校验与令牌下发。
//!
//! 官方客户端把登录态放在 `music-token` Cookie 里（原生客户端会自己保存
//! 令牌并手动带上 `Cookie` 头），部分客户端还会同时带
//! `Authorization: Bearer <token>`。这里两种都接受。

use topcoat::{
    context::Cx,
    cookie::{cookies, time::Duration as CookieDuration, Cookie, Cookies, SameSite},
    router::{request::headers, response::Response},
};

use crate::{
    app::AppState,
    config::app_config::AuthConfig,
    error::Result,
    storage::{
        db::Database,
        fn_music_repo::{new_session, random_token, FnMusicRepo},
    },
};

use super::protocol::{looks_like_sha256, sha256_hex, unauthorized, TOKEN_COOKIE};

pub use crate::storage::fn_music_repo::FnSession;

/// 读取请求里的用户令牌：先看官方 Cookie，再看 Authorization，最后看
/// 原生客户端可能使用的 `music-token` / `X-Music-Token` 请求头。
pub fn token_from_request(cx: &Cx) -> Option<String> {
    for name in [TOKEN_COOKIE, "desktop-auth-session"] {
        if let Some(cookie) = cookies(cx).get(name) {
            let value = cookie.value().trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    if let Some(value) = headers(cx)
        .get("music-token")
        .or_else(|| headers(cx).get("x-music-token"))
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    let header = headers(cx)
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim()
        .to_string();
    let token = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))
        .map(str::trim)
        .unwrap_or_default();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// 登录成功后下发 `music-token` Cookie。
pub fn set_token_cookie(cx: &Cx, token: &str) {
    let mut cookie = Cookie::new(TOKEN_COOKIE, token.to_string());
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Strict);
    cookie.set_max_age(CookieDuration::seconds(30 * 24 * 3600));
    cookies(cx).add(cookie);
}

/// 清除会话 Cookie。
pub fn clear_token_cookie(cx: &Cx) {
    let mut cookie = Cookie::new(TOKEN_COOKIE, "");
    cookie.set_path("/");
    cookies(cx).remove(cookie);
}

/// 兼容层自己的仓储。`Database` 是轻量句柄，按需创建即可。
pub fn repo(state: &AppState) -> FnMusicRepo {
    FnMusicRepo::new(state.db.clone())
}

/// 校验客户端提交的密码。官方前端会先做一次 SHA-256，这里两种都接受。
pub fn verify_password(config: &AuthConfig, provided: &str) -> bool {
    if !config.is_configured() {
        return false;
    }
    let provided = provided.trim();
    if provided.is_empty() {
        return false;
    }
    if looks_like_sha256(provided) {
        provided.eq_ignore_ascii_case(&sha256_hex(config.password.trim()))
    } else {
        provided == config.password
    }
}

/// 校验数据库中新增用户的密码，兼容官方客户端的明文 / SHA-256 两种提交。
pub fn verify_user_password(stored: &str, provided: &str) -> bool {
    let stored = stored.trim();
    let provided = provided.trim();
    if stored.is_empty() || provided.is_empty() {
        return false;
    }
    if looks_like_sha256(provided) {
        // 新增用户可能由网页保存明文，也可能由官方 App 直接保存 SHA-256。
        provided.eq_ignore_ascii_case(stored) || provided.eq_ignore_ascii_case(&sha256_hex(stored))
    } else {
        provided == stored
    }
}

/// 依据配置里的账号生成稳定的用户 GUID。
pub fn local_user_guid(username: &str) -> String {
    super::protocol::md5_hex(&format!("flux-music:{username}"))
}

/// 创建一个会话并落库。同一用户 + 同一设备会顶掉旧令牌。
pub async fn create_session(
    state: &AppState,
    user_guid: &str,
    user_name: &str,
    role: &str,
    device_id: &str,
    source: &str,
) -> Result<FnSession> {
    create_session_with_ttl(
        state,
        user_guid,
        user_name,
        role,
        device_id,
        source,
        24 * 30,
    )
    .await
}

/// 创建会话并指定有效期（小时）。
pub async fn create_session_with_ttl(
    state: &AppState,
    user_guid: &str,
    user_name: &str,
    role: &str,
    device_id: &str,
    source: &str,
    ttl_hours: i64,
) -> Result<FnSession> {
    let repo = repo(state);
    repo.delete_device_sessions(user_guid, device_id).await?;
    let session = new_session(
        random_token(),
        user_guid.to_string(),
        user_name.to_string(),
        role.to_string(),
        device_id.to_string(),
        source,
        ttl_hours,
    );
    repo.save_session(&session).await?;
    Ok(session)
}

/// 解析请求里的会话。失败时返回 401 响应。
pub async fn authenticate(state: &AppState, cx: &Cx) -> std::result::Result<FnSession, Response> {
    let Some(token) = token_from_request(cx) else {
        return Err(unauthorized("缺少登录令牌"));
    };
    let session = repo(state)
        .session(&token)
        .await
        .map_err(|error| super::protocol::server_error(&error.user_message()))?;
    match session {
        Some(session) => Ok(session),
        None => Err(unauthorized("登录已失效，请重新登录")),
    }
}

/// 管理员校验。
pub fn require_admin(session: &FnSession) -> std::result::Result<(), Response> {
    if session.is_admin() {
        Ok(())
    } else {
        Err(super::protocol::fail(
            topcoat::router::StatusCode::FORBIDDEN,
            super::protocol::CODE_ADMIN_REQUIRED,
            "该操作需要管理员权限",
        ))
    }
}

/// 打开数据库（供测试与需要独立连接的调用方使用）。
pub fn open_repo(db: Database) -> FnMusicRepo {
    FnMusicRepo::new(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::app_config::AuthConfig;

    fn config() -> AuthConfig {
        AuthConfig {
            username: "admin".to_string(),
            password: "secret-pass".to_string(),
            session_hours: 1,
        }
    }

    #[test]
    fn accepts_both_plain_and_hashed_passwords() {
        let cfg = config();
        assert!(verify_password(&cfg, "secret-pass"));
        assert!(verify_password(&cfg, &sha256_hex("secret-pass")));
        assert!(!verify_password(&cfg, "wrong"));
        assert!(!verify_password(&cfg, ""));
        assert!(verify_user_password("user-pass", "user-pass"));
        assert!(verify_user_password("user-pass", &sha256_hex("user-pass")));
        assert!(!verify_user_password("user-pass", "wrong"));
        let hashed = sha256_hex("user-pass");
        assert!(verify_user_password(&hashed, &hashed));
    }

    #[test]
    fn user_guid_is_stable() {
        assert_eq!(local_user_guid("admin"), local_user_guid("admin"));
        assert_ne!(local_user_guid("admin"), local_user_guid("guest"));
    }
}
