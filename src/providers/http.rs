//! Async HTTP transport used by the official providers.
//!
//! A trait is used so provider parsers can be unit tested with local fixtures
//! without touching the network.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;

use crate::{
    config::app_config::NetworkConfig,
    error::{AppError, Result},
};

pub type Headers = Vec<(String, String)>;

/// A request that needs the raw status, headers and body instead of a decoded
/// JSON value. Login flows use this to read `Set-Cookie` and `Location`.
#[derive(Debug, Clone)]
pub struct RawRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub form: Option<Vec<(String, String)>>,
    pub body: Option<Vec<u8>>,
    pub follow_redirects: bool,
}

impl RawRequest {
    pub fn get(url: impl Into<String>, headers: Headers) -> Self {
        Self {
            method: "GET".to_string(),
            url: url.into(),
            headers,
            form: None,
            body: None,
            follow_redirects: true,
        }
    }

    pub fn post_form(
        url: impl Into<String>,
        form: Vec<(String, String)>,
        headers: Headers,
    ) -> Self {
        Self {
            method: "POST".to_string(),
            url: url.into(),
            headers,
            form: Some(form),
            body: None,
            follow_redirects: true,
        }
    }

    pub fn post_body(url: impl Into<String>, body: Vec<u8>, headers: Headers) -> Self {
        Self {
            method: "POST".to_string(),
            url: url.into(),
            headers,
            form: None,
            body: Some(body),
            follow_redirects: true,
        }
    }

    pub fn without_redirects(mut self) -> Self {
        self.follow_redirects = false;
        self
    }
}

#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub final_url: String,
}

impl RawResponse {
    pub fn header_values(&self, name: &str) -> impl Iterator<Item = &str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(move |(key, _)| key.eq_ignore_ascii_case(&name))
            .map(|(_, value)| value.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn get_json(&self, url: &str, headers: &Headers) -> Result<Value>;
    async fn post_form_json(
        &self,
        url: &str,
        form: &[(String, String)],
        headers: &Headers,
    ) -> Result<Value>;
    async fn post_json(&self, url: &str, body: &Value, headers: &Headers) -> Result<Value>;
    async fn get_bytes(&self, url: &str, headers: &Headers) -> Result<Vec<u8>>;

    /// Sends a request and preserves response headers and redirects. The
    /// default keeps lightweight test doubles source-compatible.
    async fn send_raw(&self, _request: RawRequest) -> Result<RawResponse> {
        Err(AppError::Unsupported(
            "当前 HTTP 传输不支持读取原始响应".to_string(),
        ))
    }
}

#[derive(Clone, Debug)]
pub struct ReqwestTransport {
    client: Client,
    no_redirect_client: Client,
}

impl ReqwestTransport {
    pub fn new(config: &NetworkConfig) -> Result<Self> {
        let builder = Self::client_builder(config)?;
        let no_redirect_client = builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| AppError::internal(format!("初始化 HTTP 客户端失败：{error}")))?;
        let client = Self::client_builder(config)?
            .build()
            .map_err(|error| AppError::internal(format!("初始化 HTTP 客户端失败：{error}")))?;
        Ok(Self {
            client,
            no_redirect_client,
        })
    }

    fn client_builder(config: &NetworkConfig) -> Result<reqwest::ClientBuilder> {
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(config.request_timeout.max(1)))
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
        Ok(builder)
    }

    fn apply_headers(
        &self,
        mut request: reqwest::RequestBuilder,
        headers: &Headers,
    ) -> reqwest::RequestBuilder {
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request
    }

    async fn parse(response: reqwest::Response) -> Result<Value> {
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| AppError::provider(format!("读取响应失败：{error}")))?;
        if !status.is_success() {
            return Err(AppError::provider(format!(
                "HTTP {}：{}",
                status.as_u16(),
                truncate(&text, 200)
            )));
        }
        parse_json_body(&text).map_err(|error| {
            AppError::provider(format!(
                "响应不是合法 JSON：{error}（{}）",
                truncate(&text, 120)
            ))
        })
    }
}

/// Parses plain JSON and the JSONP wrapper used by several QQ Music CGI
/// endpoints, e.g. `jsonCallback({"code":0,...})`.
fn parse_json_body(text: &str) -> serde_json::Result<Value> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if let Ok(value) = serde_json::from_str(text) {
        return Ok(value);
    }
    let (Some(start), Some(end)) = (text.find('('), text.rfind(')')) else {
        return serde_json::from_str(text);
    };
    if end <= start {
        return serde_json::from_str(text);
    }
    serde_json::from_str(text[start + 1..end].trim())
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn get_json(&self, url: &str, headers: &Headers) -> Result<Value> {
        let request = self.client.get(url);
        let request = self.apply_headers(request, headers);
        let response = request.send().await?;
        Self::parse(response).await
    }

    async fn post_form_json(
        &self,
        url: &str,
        form: &[(String, String)],
        headers: &Headers,
    ) -> Result<Value> {
        let request = self.client.post(url).form(form);
        let request = self.apply_headers(request, headers);
        let response = request.send().await?;
        Self::parse(response).await
    }

    async fn post_json(&self, url: &str, body: &Value, headers: &Headers) -> Result<Value> {
        let request = self.client.post(url).json(body);
        let request = self.apply_headers(request, headers);
        let response = request.send().await?;
        Self::parse(response).await
    }

    async fn get_bytes(&self, url: &str, headers: &Headers) -> Result<Vec<u8>> {
        let request = self.client.get(url);
        let request = self.apply_headers(request, headers);
        let response = request.send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::provider(format!("HTTP {}", status.as_u16())));
        }
        Ok(response.bytes().await?.to_vec())
    }

    async fn send_raw(&self, request: RawRequest) -> Result<RawResponse> {
        let client = if request.follow_redirects {
            &self.client
        } else {
            &self.no_redirect_client
        };
        let method = request.method.to_ascii_uppercase();
        let mut builder = match method.as_str() {
            "GET" => client.get(&request.url),
            "POST" => client.post(&request.url),
            other => {
                return Err(AppError::bad_request(format!(
                    "不支持的 HTTP 方法：{other}"
                )))
            }
        };
        builder = self.apply_headers(builder, &request.headers);
        if let Some(form) = request.form {
            builder = builder.form(&form);
        } else if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let response = builder.send().await?;
        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect::<Vec<_>>();
        let body = response.bytes().await?.to_vec();
        Ok(RawResponse {
            status,
            headers,
            body,
            final_url,
        })
    }
}

pub fn truncate(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect::<String>() + "…"
}

pub fn default_headers() -> Headers {
    vec![
        (
            "User-Agent".to_string(),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36".to_string(),
        ),
        ("Accept".to_string(), "application/json, text/plain, */*".to_string()),
    ]
}

pub fn with_cookie(headers: &mut Headers, cookie: Option<&str>) {
    if let Some(cookie) = cookie {
        if !cookie.trim().is_empty() {
            headers.push(("Cookie".to_string(), cookie.trim().to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_chars() {
        assert_eq!(truncate("abcdef", 3), "abc…");
        assert_eq!(truncate("abc", 3), "abc");
    }

    #[test]
    fn parses_plain_and_jsonp_bodies() {
        let plain = parse_json_body(r#"{"code":0}"#).unwrap();
        assert_eq!(plain["code"], 0);

        let jsonp =
            parse_json_body("\u{feff}jsonCallback({\"code\":0,\"name\":\"歌单\"});").unwrap();
        assert_eq!(jsonp["name"], "歌单");
    }
}
