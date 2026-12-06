//! Blocking HTTP bridge used by LX scripts.
//!
//! LX scripts run on a blocking worker; every `lx.request` call is marshalled
//! into this client. Only `http`/`https` is allowed, responses are capped and
//! bodies are returned as UTF-8 text, matching `resp.body` in LX Music.

use std::{collections::HashMap, sync::Arc, time::Duration};

use rand::seq::SliceRandom;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::{
    config::app_config::NetworkConfig,
    error::{AppError, Result},
};

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct LxHttpClient {
    client: Client,
    default_timeout: Duration,
    user_agents: Arc<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct HttpPayload {
    url: String,
    #[serde(default)]
    options: HttpOptions,
}

#[derive(Debug, Default, Deserialize)]
struct HttpOptions {
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<Value>,
    form: Option<HashMap<String, String>>,
    #[serde(rename = "formData")]
    form_data: Option<HashMap<String, Value>>,
    timeout: Option<u64>,
    #[serde(rename = "follow_max")]
    follow_max: Option<usize>,
}

impl LxHttpClient {
    pub fn new(config: &NetworkConfig) -> Result<Self> {
        Self::with_default_timeout(config, Duration::from_secs(config.request_timeout.max(1)))
    }

    /// Builds a client whose default timeout is shorter than the JavaScript
    /// runtime deadline. This leaves the runtime enough time to surface the
    /// HTTP error instead of reporting the generic "inited not sent" timeout.
    pub fn with_default_timeout(config: &NetworkConfig, timeout: Duration) -> Result<Self> {
        let timeout = timeout.max(Duration::from_secs(1));
        let mut builder = Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(
                config.max_redirects.clamp(1, 20),
            ));
        if let Some(agent) = config.user_agents.first() {
            builder = builder.user_agent(agent);
        }
        if !config.proxy.trim().is_empty() {
            let proxy = reqwest::Proxy::all(config.proxy.trim())
                .map_err(|error| AppError::config(format!("代理地址无效：{error}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|error| AppError::internal(format!("初始化 HTTP 客户端失败：{error}")))?;
        Ok(Self {
            client,
            default_timeout: timeout,
            user_agents: Arc::new(config.user_agents.clone()),
        })
    }

    /// Entry point exposed to JavaScript. Always returns JSON, never panics.
    pub fn handle_json(&self, payload: &str) -> String {
        match self.execute_json(payload) {
            Ok(value) => value.to_string(),
            Err(error) => json!({ "error": error.user_message() }).to_string(),
        }
    }

    fn execute_json(&self, payload: &str) -> Result<Value> {
        let payload: HttpPayload = serde_json::from_str(payload)
            .map_err(|error| AppError::bad_request(format!("无效的请求参数：{error}")))?;
        let url = Url::parse(payload.url.trim())
            .map_err(|error| AppError::bad_request(format!("无效的 URL：{error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(AppError::bad_request(format!(
                "音源只允许访问 http/https，拒绝 {}",
                url.scheme()
            )));
        }
        if url.host_str().unwrap_or_default().is_empty() {
            return Err(AppError::bad_request("URL 缺少主机名"));
        }

        let options = payload.options;
        let method = options
            .method
            .as_deref()
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|error| AppError::bad_request(format!("无效的 HTTP 方法：{error}")))?;

        let mut request = self.client.request(method, url.clone());
        let mut has_user_agent = false;
        let mut has_content_type = false;
        if let Some(headers) = &options.headers {
            for (name, value) in headers {
                if name.eq_ignore_ascii_case("user-agent") {
                    has_user_agent = true;
                }
                if name.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                }
                request = request.header(name, value);
            }
        }
        if !has_user_agent {
            if let Some(agent) = self.user_agents.choose(&mut rand::thread_rng()) {
                request = request.header(reqwest::header::USER_AGENT, agent);
            }
        }

        if let Some(timeout) = options.timeout {
            request = request.timeout(Duration::from_millis(timeout.clamp(1, 60_000)));
        } else {
            request = request.timeout(self.default_timeout);
        }

        if let Some(form) = options.form {
            request = request.form(&form);
        } else if let Some(form_data) = options.form_data {
            let mut fields = HashMap::new();
            for (key, value) in form_data {
                let text = match value {
                    Value::String(text) => text,
                    other => other.to_string(),
                };
                fields.insert(key, text);
            }
            request = request.form(&fields);
        } else if let Some(body) = options.body {
            match body {
                Value::String(text) => {
                    if !has_content_type {
                        request = request.header(
                            reqwest::header::CONTENT_TYPE,
                            "application/x-www-form-urlencoded",
                        );
                    }
                    request = request.body(text);
                }
                other => {
                    request = request.json(&other);
                }
            }
        }

        if let Some(follow) = options.follow_max {
            let _ = follow; // redirect policy is fixed per client
        }

        let started = std::time::Instant::now();
        let response = request.send()?;
        let status = response.status();
        let status_message = status.canonical_reason().unwrap_or("").to_string();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    Value::String(value.to_str().unwrap_or_default().to_string()),
                )
            })
            .collect::<serde_json::Map<String, Value>>();
        if let Some(length) = response.content_length() {
            if length as usize > MAX_RESPONSE_BYTES {
                return Err(AppError::bad_request(format!(
                    "响应体过大（{} 字节），已拒绝",
                    length
                )));
            }
        }
        let bytes = response.bytes()?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(AppError::bad_request("响应体超过 32MB 限制"));
        }
        let body = decode_body(&bytes);
        Ok(json!({
            "statusCode": status.as_u16(),
            "statusMessage": status_message,
            "headers": headers,
            "bytes": bytes.len(),
            "body": body,
            "elapsedMs": started.elapsed().as_millis() as u64
        }))
    }
}

fn decode_body(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// A dedicated blocking HTTP worker.
///
/// `reqwest::blocking::Client` owns an internal Tokio runtime which must be
/// dropped on a non-async thread; a long-lived bridge thread guarantees that
/// even when the runtime object itself is dropped from async code.
#[derive(Clone)]
pub struct HttpBridge {
    tx: std::sync::mpsc::Sender<(String, std::sync::mpsc::Sender<String>)>,
}

impl std::fmt::Debug for HttpBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpBridge").finish()
    }
}

impl HttpBridge {
    pub fn new(config: &NetworkConfig) -> Result<Self> {
        let timeout = Duration::from_secs(config.request_timeout.max(1));
        Self::with_timeout(config, timeout)
    }

    pub fn with_timeout(config: &NetworkConfig, timeout: Duration) -> Result<Self> {
        let config = config.clone();
        let (tx, rx) = std::sync::mpsc::channel::<(String, std::sync::mpsc::Sender<String>)>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::result::Result<(), String>>();
        std::thread::Builder::new()
            .name("lx-http-bridge".to_string())
            .spawn(move || {
                // The blocking client owns a Tokio runtime; it must be built and
                // dropped on this dedicated thread, never inside async code.
                let client = match LxHttpClient::with_default_timeout(&config, timeout) {
                    Ok(client) => {
                        let _ = ready_tx.send(Ok(()));
                        client
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.user_message()));
                        return;
                    }
                };
                while let Ok((payload, reply)) = rx.recv() {
                    let _ = reply.send(client.handle_json(&payload));
                }
            })
            .map_err(|error| AppError::internal(format!("启动 HTTP 工作线程失败：{error}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { tx }),
            Ok(Err(message)) => Err(AppError::config(message)),
            Err(_) => Err(AppError::internal("HTTP 工作线程启动失败")),
        }
    }

    pub fn handle_json(&self, payload: &str) -> String {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if self.tx.send((payload.to_string(), reply_tx)).is_err() {
            return json!({ "error": "HTTP 工作线程已停止" }).to_string();
        }
        reply_rx
            .recv()
            .unwrap_or_else(|_| json!({ "error": "HTTP 工作线程未返回结果" }).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> LxHttpClient {
        LxHttpClient::new(&NetworkConfig::default()).unwrap()
    }

    #[test]
    fn returns_body_as_text_not_base64() {
        let body = br#"{"code":200,"url":"https://example.com/a.mp3"}"#;
        let text = decode_body(body);
        assert!(text.starts_with("{\"code\":200"));
        assert!(!text.starts_with("eyJ"));
    }

    #[test]
    fn rejects_non_http_schemes() {
        let response = client().handle_json(r#"{"url":"file:///etc/passwd"}"#);
        assert!(response.contains("error"));
        assert!(response.contains("http"));
    }

    #[test]
    fn rejects_garbage_payload() {
        assert!(client().handle_json("not json").contains("error"));
    }
}
