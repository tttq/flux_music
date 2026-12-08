//! 飞牛账号服务（accountsrv）对接。
//!
//! 官方「飞牛音乐」用飞牛账号一键登录时，走的是 NAS 的账号服务：先用授权码
//! 换 access token，再用 token 读取用户信息。服务只在 unix 系统上以 unix
//! socket 暴露，因此非 unix 平台直接返回不支持。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{AppError, Result};

/// 官方飞牛音乐在账号服务上的 client id。
pub const DEFAULT_CLIENT_ID: &str = "EDDLUH2WLY";
/// 账号服务的 unix socket 路径。
pub const DEFAULT_ACCOUNTSRV_SOCKET: &str = "/var/run/trim.accountsrv.sock";

/// 飞牛账号的基本信息。
#[derive(Debug, Clone)]
pub struct NasUserInfo {
    pub user_id: String,
    pub user_name: String,
}

/// 用授权码换用户信息。
pub async fn exchange_code(
    socket: &Path,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<NasUserInfo> {
    if code.trim().is_empty() {
        return Err(AppError::bad_request("缺少飞牛授权码"));
    }
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code.trim())
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("client_id", client_id)
        .append_pair("client_secret", client_secret)
        .finish();
    let basic = basic_auth(client_id, client_secret);
    let (status, body) = unix_request(
        socket,
        "POST",
        "/oauthapi/token",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Authorization", &basic),
        ],
        Some(&form),
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(AppError::integration(format!(
            "飞牛账号服务拒绝授权码（HTTP {status}）：{}",
            truncate(&body, 160)
        )));
    }
    let payload: Value = serde_json::from_str(&body)
        .map_err(|error| AppError::integration(format!("飞牛账号服务返回格式无法解析：{error}")))?;
    let access_token = payload
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("data")
                .and_then(|data| data.get("access_token"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if access_token.is_empty() {
        return Err(AppError::integration("飞牛账号服务没有返回 access_token"));
    }

    let bearer = format!("Bearer {access_token}");
    let (status, body) = unix_request(
        socket,
        "POST",
        "/oauthapi/userinfo",
        &[("Authorization", &bearer)],
        Some(""),
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(AppError::integration(format!(
            "飞牛账号服务读取用户信息失败（HTTP {status}）：{}",
            truncate(&body, 160)
        )));
    }
    let payload: Value = serde_json::from_str(&body)
        .map_err(|error| AppError::integration(format!("飞牛用户信息格式无法解析：{error}")))?;
    let user = payload
        .get("data")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or(payload);
    let user_id = ["id", "user_id", "uid", "userId"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let user_name = ["name", "username", "nickname", "user_name", "display_name"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    if user_id.is_empty() && user_name.is_empty() {
        return Err(AppError::integration("飞牛账号服务没有返回用户信息"));
    }
    Ok(NasUserInfo {
        user_id: if user_id.is_empty() {
            super::protocol::md5_hex(&user_name)
        } else {
            user_id
        },
        user_name: if user_name.is_empty() {
            "飞牛用户".to_string()
        } else {
            user_name
        },
    })
}

/// 账号服务 socket 是否存在。
pub fn socket_path(configured: &str) -> Option<PathBuf> {
    let path = if configured.trim().is_empty() {
        DEFAULT_ACCOUNTSRV_SOCKET
    } else {
        configured.trim()
    };
    let path = PathBuf::from(path);
    path.exists().then_some(path)
}

fn basic_auth(client_id: &str, client_secret: &str) -> String {
    use base64::Engine;
    let raw = format!("{client_id}:{client_secret}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
    )
}

fn truncate(value: &str, max: usize) -> String {
    let mut text = value.trim().replace(['\r', '\n'], " ");
    if text.chars().count() > max {
        text = text.chars().take(max).collect::<String>() + "…";
    }
    text
}

#[cfg(unix)]
async fn unix_request(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<(u16, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|error| {
            AppError::integration(format!(
                "连接飞牛账号服务失败（{}）：{error}",
                socket.display()
            ))
        })?;
    let mut stream = stream;
    let body = body.unwrap_or_default();
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    request.push_str(body);

    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|error| AppError::integration(format!("向飞牛账号服务发送请求失败：{error}")))?;
    stream
        .flush()
        .await
        .map_err(|error| AppError::integration(format!("发送请求失败：{error}")))?;

    let mut raw = Vec::new();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream.read_to_end(&mut raw),
    )
    .await
    .map_err(|_| AppError::integration("飞牛账号服务响应超时".to_string()))?
    .map_err(|error| AppError::integration(format!("读取飞牛账号服务响应失败：{error}")))?;

    parse_http_response(&raw)
}

#[cfg(not(unix))]
async fn unix_request(
    _socket: &Path,
    _method: &str,
    _path: &str,
    _headers: &[(&str, &str)],
    _body: Option<&str>,
) -> Result<(u16, String)> {
    Err(AppError::unsupported(
        "当前系统不支持飞牛账号一键登录（仅 unix 系统可用）",
    ))
}

/// 解析一段 HTTP/1.1 响应。
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_http_response(raw: &[u8]) -> Result<(u16, String)> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| AppError::integration("飞牛账号服务响应格式异常".to_string()))?;
    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| AppError::integration("飞牛账号服务响应为空".to_string()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    let chunked = lines.any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let body = if chunked {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    Ok((status, body))
}

/// 解码 chunked 响应体。
#[cfg_attr(not(unix), allow(dead_code))]
fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, tail)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("0"), 16)
            .unwrap_or(0);
        if size == 0 {
            break;
        }
        if tail.len() < size {
            out.push_str(tail);
            break;
        }
        out.push_str(&tail[..size]);
        rest = tail[size..].trim_start_matches("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\n\r\n{\"code\":0}\r\n";
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert!(body.contains("code"));
    }

    #[test]
    fn decodes_chunked_bodies() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "hello");
    }
}
