//! 飞牛音乐（trim.music）兼容协议的常量、响应包络与公共工具。
//!
//! 官方服务把每个接口的返回值包在 `{code, msg, data}` 里，成功时 `code`
//! 为 `0`（部分历史实现用 `200`），失败时返回业务错误码。手机端与桌面端
//! 都会先判断 HTTP 状态码，再判断业务码，因此这里保持同样的约定。

use std::collections::HashMap;

use serde_json::{json, Value};
use topcoat::{
    context::Cx,
    router::{request::uri, response::Response, Body, StatusCode},
};

/// 官方客户端保存用户令牌的 Cookie 名。
pub const TOKEN_COOKIE: &str = "music-token";
/// 官方客户端附加的请求签名头。
pub const SIGN_HEADER: &str = "authx";
/// 官方前端与服务端共用的签名盐。
pub const SIGN_SALT: &str = "NDzZTVxnRKP8Z0jXg1VAMonaG8akvh";
/// 官方前端内置的 API Key。
pub const SIGN_API_KEY: &str = "6D5602D4-A342-4799-A0F0-BB795E7167D0";

pub const CODE_OK: i64 = 0;
pub const CODE_UNKNOWN: i64 = 100001;
pub const CODE_INVALID_ARGS: i64 = 100002;
pub const CODE_ADMIN_REQUIRED: i64 = 100003;
pub const CODE_FORBIDDEN: i64 = 100004;
pub const CODE_NOT_FOUND: i64 = 100005;
pub const CODE_UNAUTHORIZED: i64 = 120001;
pub const CODE_USER_DISABLED: i64 = 120002;

/// 兼容层允许的最大请求体。
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// 成功包络。
pub fn envelope_ok(data: Value) -> Value {
    json!({ "code": CODE_OK, "msg": "", "data": data })
}

/// 失败包络。
pub fn envelope_error(code: i64, msg: &str) -> Value {
    json!({ "code": code, "msg": msg, "data": Value::Null })
}

fn build(status: StatusCode, content_type: &str, body: Body) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .header("cache-control", "no-store")
        .body(body)
        .unwrap_or_else(|_| {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            response
        })
}

/// 成功响应。
pub fn ok(data: Value) -> Response {
    build(
        StatusCode::OK,
        "application/json; charset=utf-8",
        Body::from(envelope_ok(data).to_string()),
    )
}

/// 失败响应。`status` 是 HTTP 状态码，`code` 是业务错误码。
pub fn fail(status: StatusCode, code: i64, msg: &str) -> Response {
    build(
        status,
        "application/json; charset=utf-8",
        Body::from(envelope_error(code, msg).to_string()),
    )
}

pub fn unauthorized(msg: &str) -> Response {
    fail(StatusCode::UNAUTHORIZED, CODE_UNAUTHORIZED, msg)
}

pub fn forbidden(msg: &str) -> Response {
    fail(StatusCode::FORBIDDEN, CODE_FORBIDDEN, msg)
}

pub fn not_found(msg: &str) -> Response {
    fail(StatusCode::NOT_FOUND, CODE_NOT_FOUND, msg)
}

pub fn bad_request(msg: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, CODE_INVALID_ARGS, msg)
}

pub fn server_error(msg: &str) -> Response {
    fail(StatusCode::INTERNAL_SERVER_ERROR, CODE_UNKNOWN, msg)
}

/// 查询参数集合。
#[derive(Debug, Default, Clone)]
pub struct QueryMap {
    pairs: Vec<(String, String)>,
}

impl QueryMap {
    /// 从当前请求解析查询参数。
    pub fn from_cx(cx: &Cx) -> Self {
        let query = uri(cx)
            .query()
            .map(|value| value.to_string())
            .unwrap_or_default();
        let pairs = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        Self { pairs }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// 官方 App / 第三方客户端的历史字段名并不统一，按顺序取第一个非空值。
    pub fn get_any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|key| {
            self.get(key)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get(key).and_then(|value| value.trim().parse().ok())
    }

    /// 逗号分隔的参数，例如 `guids=a,b,c`。
    pub fn get_list(&self, key: &str) -> Vec<String> {
        self.get(key)
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn as_map(&self) -> HashMap<&str, &str> {
        self.pairs
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect()
    }
}

/// 分页参数。官方使用 `page`（从 1 开始）与 `size`（默认 50）。
#[derive(Debug, Clone, Copy)]
pub struct Paging {
    pub page: u32,
    pub size: u32,
}

impl Paging {
    pub fn from_query(query: &QueryMap) -> Self {
        let page = query
            .get_u32("page")
            .or_else(|| query.get_u32("pageNo"))
            .or_else(|| query.get_u32("page_no"))
            .unwrap_or(1)
            .max(1);
        let size = query
            .get_u32("size")
            .or_else(|| query.get_u32("limit"))
            .or_else(|| query.get_u32("pageSize"))
            .or_else(|| query.get_u32("page_size"))
            .or_else(|| query.get_u32("perPage"))
            .or_else(|| query.get_u32("per_page"))
            .unwrap_or(50)
            .clamp(1, 500);
        Self { page, size }
    }

    /// 当前页的起始下标。
    pub fn offset(&self) -> usize {
        (self.page.saturating_sub(1) as usize).saturating_mul(self.size as usize)
    }

    /// 切出当前页的数据，并给出是否还有更多。
    pub fn page_of<'a, T>(&self, items: &'a [T]) -> (&'a [T], bool) {
        let start = self.offset().min(items.len());
        let end = start.saturating_add(self.size as usize).min(items.len());
        (&items[start..end], end < items.len())
    }
}

/// 统一的分页响应体：`{list, items, total, sort, hasMore}`。
///
/// 官方 Web 前端读 `list`，部分桌面/移动客户端读 `items`。两个字段同时
/// 下发，避免客户端因为分页字段名不同把搜索结果当成空列表。
pub fn page_body<T: serde::Serialize>(
    items: &[T],
    total: usize,
    sort: &str,
    has_more: bool,
) -> Value {
    let items = serde_json::to_value(items).unwrap_or_else(|_| Value::Array(Vec::new()));
    json!({
        "items": items.clone(),
        "list": items,
        "total": total,
        "sort": sort,
        "hasMore": has_more,
    })
}

/// 32 位十六进制的 MD5。官方协议里的 GUID 都是这种不透明标识符。
pub fn md5_hex(value: &str) -> String {
    use md5::{Digest, Md5};
    let mut hasher = Md5::new();
    hasher.update(value.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 官方客户端把密码先做一次 SHA-256，服务端收到的就是这串摘要。
pub fn sha256_hex(value: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 判断一个字符串是否像 SHA-256 摘要。
pub fn looks_like_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_the_reference_digest() {
        assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex("/music/周杰伦/叶惠美/晴天.flac").len(), 32);
    }

    #[test]
    fn paging_slices_the_requested_window() {
        let items: Vec<u32> = (0..120).collect();
        let paging = Paging { page: 2, size: 50 };
        let (page, more) = paging.page_of(&items);
        assert_eq!(page.len(), 50);
        assert_eq!(page[0], 50);
        assert!(more);

        let paging = Paging { page: 3, size: 50 };
        let (page, more) = paging.page_of(&items);
        assert_eq!(page.len(), 20);
        assert!(!more);
    }

    #[test]
    fn envelope_uses_the_official_shape() {
        let value = envelope_ok(json!({"a": 1}));
        assert_eq!(value["code"], 0);
        assert_eq!(value["data"]["a"], 1);
        let value = envelope_error(CODE_UNAUTHORIZED, "未授权");
        assert_eq!(value["code"], 120001);
        assert_eq!(value["msg"], "未授权");
    }
}
