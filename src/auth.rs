//! Web 登录凭据校验与会话管理。
//!
//! 账号和密码来自 `[auth]` 配置。密码按需求以明文保存在本机配置文件中，
//! 因此配置文件写入时会尽量收紧为仅当前用户可读写。会话只保存在内存中，
//! 应用重启或修改账号密码后需要重新登录。

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use rand::seq::SliceRandom;

use crate::config::app_config::{AuthConfig, MIN_PASSWORD_CHARS};

/// 浏览器保存登录会话的 Cookie 名称。
pub const SESSION_COOKIE: &str = "flux_session";

const SESSION_TOKEN_LEN: usize = 48;
const PASSWORD_CHARSET: &[u8] =
    b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*()-_=+";

/// 进程内的登录会话表。
#[derive(Clone, Default)]
pub struct AuthService {
    sessions: Arc<RwLock<HashMap<String, Instant>>>,
}

impl AuthService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_configured(config: &AuthConfig) -> bool {
        config.is_configured()
    }

    /// 使用配置中的账号密码做恒定时间比较。
    pub fn verify_credentials(&self, config: &AuthConfig, username: &str, password: &str) -> bool {
        if !config.is_configured() {
            return false;
        }
        let username_ok = constant_time_eq(
            config.username.trim().as_bytes(),
            username.trim().as_bytes(),
        );
        let password_ok = constant_time_eq(config.password.as_bytes(), password.as_bytes());
        username_ok && password_ok
    }

    /// 创建会话并返回随机 Token。Token 只保存在内存中。
    pub fn create_session(&self, config: &AuthConfig) -> String {
        let token = random_string(SESSION_TOKEN_LEN);
        let expires_at = Instant::now() + Duration::from_secs(config.session_seconds());
        let mut sessions = self.sessions.write();
        prune_sessions(&mut sessions);
        // 限制会话数量，避免长期运行后无限增长。
        if sessions.len() >= 512 {
            if let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, expires_at)| **expires_at)
                .map(|(token, _)| token.clone())
            {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(token.clone(), expires_at);
        token
    }

    /// 校验会话，并顺带清理已过期的记录。
    pub fn is_session_valid(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut sessions = self.sessions.write();
        sessions.retain(|_, expires_at| *expires_at > now);
        sessions.contains_key(token)
    }

    pub fn remove_session(&self, token: &str) {
        if !token.is_empty() {
            self.sessions.write().remove(token);
        }
    }

    /// 修改账号或密码后让所有已登录会话失效。
    pub fn clear_sessions(&self) {
        self.sessions.write().clear();
    }

    /// 生成满足最低长度要求的随机密码。
    pub fn random_password(length: usize) -> String {
        let length = length.max(MIN_PASSWORD_CHARS);
        random_string(length)
    }
}

fn prune_sessions(sessions: &mut HashMap<String, Instant>) {
    let now = Instant::now();
    sessions.retain(|_, expires_at| *expires_at > now);
}

fn random_string(length: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..length)
        .map(|_| PASSWORD_CHARSET.choose(&mut rng).copied().unwrap_or(b'a') as char)
        .collect()
}

/// 比较两个字节串，避免在第一个不同字节处提前返回。
fn constant_time_eq(expected: &[u8], actual: &[u8]) -> bool {
    let max = expected.len().max(actual.len());
    let mut diff = expected.len() ^ actual.len();
    for index in 0..max {
        let left = expected.get(index).copied().unwrap_or(0);
        let right = actual.get(index).copied().unwrap_or(0);
        diff |= (left ^ right) as usize;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(password: &str) -> AuthConfig {
        AuthConfig {
            username: "admin".to_string(),
            password: password.to_string(),
            session_hours: 1,
        }
    }

    #[test]
    fn password_requires_eight_characters() {
        assert!(AuthConfig::password_problem("1234567").is_some());
        let valid = "12345678";
        assert!(AuthConfig::password_problem(valid).is_none());
        assert_eq!(AuthConfig::password_problem("12345678"), None);
        assert_eq!(MIN_PASSWORD_CHARS, 8);
    }

    #[test]
    fn generated_password_meets_requirement() {
        let password = AuthService::random_password(40);
        assert_eq!(password.chars().count(), 40);
        assert!(AuthConfig::password_problem(&password).is_none());
        assert_ne!(password, AuthService::random_password(40));
    }

    #[test]
    fn credentials_are_checked_and_sessions_can_be_revoked() {
        let service = AuthService::new();
        let cfg = config(&"x".repeat(MIN_PASSWORD_CHARS));
        assert!(service.verify_credentials(&cfg, "admin", &cfg.password));
        assert!(!service.verify_credentials(&cfg, "admin", "wrong"));
        assert!(!service.verify_credentials(&cfg, "other", &cfg.password));

        let token = service.create_session(&cfg);
        assert!(service.is_session_valid(&token));
        service.remove_session(&token);
        assert!(!service.is_session_valid(&token));
    }

    #[test]
    fn empty_password_disables_login_until_configured() {
        let service = AuthService::new();
        let cfg = config("");
        assert!(!cfg.is_configured());
        assert!(!service.verify_credentials(&cfg, "admin", ""));
        assert_eq!(service.create_session(&cfg).len(), SESSION_TOKEN_LEN);
    }
}
