//! Source script validation, hashing and metadata extraction.

use std::path::Path;

use once_cell::sync::Lazy;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::{
    config::source_repo::{parse_script_meta, ScriptMeta},
    core::quality::Quality,
    error::{AppError, Result},
    lx_runtime::quality_mapping,
};

static SAFE_ID: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^A-Za-z0-9_.-]+").unwrap());

pub const MAX_SCRIPT_SIZE: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedScript {
    pub id: String,
    pub meta: ScriptMeta,
    pub script: String,
    pub hash: String,
    pub qualities: Vec<Quality>,
}

/// Validates and normalizes a LX source script.
pub fn prepare_script(id: &str, raw: &str) -> Result<PreparedScript> {
    let id = sanitize_id(id);
    if id.is_empty() {
        return Err(AppError::bad_request("音源 ID 不能为空"));
    }
    if raw.len() > MAX_SCRIPT_SIZE {
        return Err(AppError::bad_request(format!(
            "音源脚本超过 {} KB 限制",
            MAX_SCRIPT_SIZE / 1024
        )));
    }
    if raw.trim().is_empty() {
        return Err(AppError::bad_request("音源脚本不能为空"));
    }
    // 压缩/混淆后的音源可能通过字符串拼接访问 globalThis.lx，静态检查无法
    // 可靠判断；真正的兼容性由沙箱执行阶段（是否注册 request 事件）确认。

    let mut meta = parse_script_meta(raw);
    if meta.name.as_deref().unwrap_or("").trim().is_empty() {
        meta.name = Some(id.clone());
    }
    if meta.version.as_deref().unwrap_or("").trim().is_empty() {
        meta.version = Some("0.0.0".to_string());
    }
    if meta.author.as_deref().unwrap_or("").trim().is_empty() {
        meta.author = Some("未知作者".to_string());
    }

    let qualities = quality_mapping::detect_script_qualities(raw);
    let hash = script_hash(raw);

    Ok(PreparedScript {
        id,
        meta,
        script: raw.to_string(),
        hash,
        qualities,
    })
}

pub fn sanitize_id(id: &str) -> String {
    SAFE_ID
        .replace_all(id.trim(), "-")
        .trim_matches(['-', '.'])
        .to_string()
}

/// Builds a readable, collision-resistant id from a selected file name.
///
/// The script hash suffix means re-importing the same file updates the same
/// source, while two different scripts that happen to share a file name do not
/// overwrite each other. An empty or non-ASCII file name falls back to a
/// `custom-<hash>` id.
pub fn suggested_id(file_name: &str, script: &str) -> String {
    let hash = script_hash(script);
    let stem = Path::new(file_name.trim())
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let base = sanitize_id(stem);
    let suffix = &hash[..8.min(hash.len())];
    if base.is_empty() {
        format!("custom-{suffix}")
    } else {
        format!("{base}-{suffix}")
    }
}

pub fn script_hash(script: &str) -> String {
    let digest = Sha256::digest(script.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Extracts the `qualitys` object literal from a script for quick inspection.
pub fn quality_ids(script: &str) -> Vec<String> {
    quality_mapping::detect_script_qualities(script)
        .into_iter()
        .map(|quality| quality.lx_id().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
/**
 * @name 测试音源
 * @version 1.0.0
 * @author tester
 */
const { EVENT_NAMES, on, send, request } = globalThis.lx;
const qualitys = { '320k': '320', flac: 'flac' };
on(EVENT_NAMES.request, ({ source, action, info }) => {
  if (action === 'search') return request('https://example.com/search', {}, (err, resp) => {});
});
send(EVENT_NAMES.inited, { status: true, sources: { test: {} }, qualitys });
"#;

    #[test]
    fn prepares_valid_script() {
        let prepared = prepare_script("my-source", SAMPLE).unwrap();
        assert_eq!(prepared.id, "my-source");
        assert_eq!(prepared.meta.name.as_deref(), Some("测试音源"));
        assert_eq!(prepared.qualities, vec![Quality::High, Quality::Lossless]);
        assert_eq!(prepared.hash.len(), 64);
    }

    #[test]
    fn rejects_empty_script() {
        assert!(prepare_script("x", "").is_err());
        assert!(prepare_script("x", "   \n\t").is_err());
    }

    #[test]
    fn accepts_minified_destructured_lx_script() {
        // pdone 仓库中的脚本常把 on 重命名为短变量，不能依赖 `on(` 字面量。
        let script = r#"
/**
 * @name 压缩音源
 * @version 1.0.0
 */
const{EVENT_NAMES:_p,request:_r,on:_e,send:_s}=globalThis.lx;
_e(_p.request,({source:n,action:o,info:t})=>{});
_s(_p.inited,{sources:{kw:{}}});
"#;
        let prepared = prepare_script("minified", script).unwrap();
        assert_eq!(prepared.meta.name.as_deref(), Some("压缩音源"));
    }

    #[test]
    fn sanitizes_ids() {
        assert_eq!(sanitize_id(" hello world "), "hello-world");
        assert_eq!(sanitize_id("../../etc"), "etc");
        assert!(sanitize_id("中文").is_empty());
    }

    #[test]
    fn suggests_stable_file_ids() {
        let first = suggested_id("My Source.js", "script-a");
        let second = suggested_id("My Source.js", "script-a");
        assert_eq!(first, second);
        assert!(first.starts_with("My-Source-"));
        assert_eq!(first.len(), "My-Source-".len() + 8);
        assert_ne!(first, suggested_id("My Source.js", "script-b"));
        assert!(suggested_id("中文.js", "script-a").starts_with("custom-"));
        assert!(suggested_id("", "script-a").starts_with("custom-"));
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(script_hash("abc"), script_hash("abc"));
        assert_ne!(script_hash("abc"), script_hash("abd"));
    }
}
