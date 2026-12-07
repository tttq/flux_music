//! Helpers for the built-in `pdone/lx-music-source` repository integration.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::{
    config::app_config::SourceRepoConfig,
    error::{AppError, Result},
};

static GITHUB_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?:https?://)?(?:www\.)?github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?$",
    )
    .expect("valid github regex")
});
static SSH_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^git@github\.com:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?$")
        .expect("valid ssh regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSpec {
    pub owner: String,
    pub repo: String,
}

impl RepoSpec {
    pub fn parse(url: &str) -> Result<Self> {
        let url = url.trim();
        if let Some(caps) = GITHUB_URL.captures(url) {
            return Ok(Self {
                owner: caps[1].to_string(),
                repo: caps[2].to_string(),
            });
        }
        if let Some(caps) = SSH_URL.captures(url) {
            return Ok(Self {
                owner: caps[1].to_string(),
                repo: caps[2].to_string(),
            });
        }
        // Also accept a bare `owner/repo` value.
        let parts: Vec<_> = url.trim_matches('/').split('/').collect();
        if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok(Self {
                owner: parts[0].to_string(),
                repo: parts[1].trim_end_matches(".git").to_string(),
            });
        }
        Err(AppError::config(format!("无法识别的音源仓库地址：{url}")))
    }

    pub fn canonical_url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }

    /// GitHub contents API for a directory.
    pub fn contents_api(&self, path: &str, git_ref: &str) -> String {
        let path = path.trim_matches('/');
        if path.is_empty() {
            format!(
                "https://api.github.com/repos/{}/{}/contents?ref={}",
                self.owner, self.repo, git_ref
            )
        } else {
            format!(
                "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
                self.owner, self.repo, path, git_ref
            )
        }
    }

    /// Raw file URL through a mirror. The mirror may be a plain GitHub URL or
    /// an acceleration prefix such as `https://gh.llkk.cc/<github url>`.
    pub fn raw_url(&self, mirror: &str, git_ref: &str, path: &str) -> String {
        let base = mirror.trim().trim_end_matches('/');
        let base = base.trim_end_matches(".git");
        let path = path.trim_start_matches('/');
        format!("{base}/raw/{git_ref}/{path}")
    }

    /// jsDelivr CDN URL for a repository file.
    pub fn jsdelivr_url(&self, git_ref: &str, path: &str) -> String {
        format!(
            "https://cdn.jsdelivr.net/gh/{}/{}@{}/{}",
            self.owner,
            self.repo,
            git_ref,
            path.trim_start_matches('/')
        )
    }
}

/// Accelerator prefixes tried after the configured mirrors when a file has to
/// be fetched.  These are the endpoints the upstream repository recommends in
/// its README for networks where GitHub is hard to reach.
pub const ACCELERATOR_PREFIXES: [&str; 4] = [
    "https://gh-proxy.org/",
    "https://gh.llkk.cc/",
    "https://github.moeyy.xyz/",
    "https://ghproxy.net/",
];

/// All configured mirrors plus the canonical URL, de-duplicated in order.
pub fn mirror_candidates(config: &SourceRepoConfig) -> Vec<String> {
    let mut urls = Vec::new();
    for url in std::iter::once(&config.mirror_url)
        .chain(config.mirrors.iter())
        .chain(std::iter::once(&config.repo_url))
    {
        let url = url.trim().trim_end_matches('/').to_string();
        if !url.is_empty() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// Builds candidate raw URLs for a repository file across all mirrors.
pub fn raw_candidates(config: &SourceRepoConfig, path: &str) -> Result<Vec<String>> {
    let spec = RepoSpec::parse(&config.repo_url)?;
    Ok(mirror_candidates(config)
        .into_iter()
        .map(|mirror| spec.raw_url(&mirror, &config.git_ref, path))
        .collect())
}

/// Extracts source ids from a repository README.
///
/// `pdone/lx-music-source` lists every source as a `.../<id>/latest.js` link,
/// both on `raw.githubusercontent.com` and through accelerators.  Reading that
/// list avoids the GitHub Contents API, which is rate limited on most shared
/// and home networks, and works through the jsDelivr CDN that is reachable in
/// mainland China.
pub fn readme_source_ids(readme: &str, spec: &RepoSpec) -> Vec<String> {
    let raw_needle = format!("/{}/{}/", spec.owner, spec.repo);
    let cdn_needle = format!("gh/{}/{}@", spec.owner, spec.repo);
    let mut ids: Vec<String> = Vec::new();
    for token in readme.split_whitespace() {
        let token = token.trim_matches(|character: char| {
            matches!(
                character,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';'
            )
        });
        if !token.ends_with("/latest.js") {
            continue;
        }
        if !token.contains(&raw_needle) && !token.contains(&cdn_needle) {
            continue;
        }
        let Some(id) = token.trim_end_matches("/latest.js").rsplit('/').next() else {
            continue;
        };
        if id.is_empty()
            || id.starts_with('.')
            || !id.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
        {
            continue;
        }
        // `archive/<id>/latest.js` keeps retired sources; they are not part of
        // the online import list.
        if id.eq_ignore_ascii_case("archive") || ids.iter().any(|existing| existing == id) {
            continue;
        }
        ids.push(id.to_string());
    }
    ids
}

/// Extracts `@name`, `@version` and `@author` style JSDoc metadata from a
/// source script header without executing it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptMeta {
    pub name: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub homepage: Option<String>,
}

pub fn parse_script_meta(script: &str) -> ScriptMeta {
    let mut meta = ScriptMeta::default();
    let header: String = script.lines().take(60).collect::<Vec<_>>().join("\n");
    for raw_line in header.lines() {
        let line = raw_line.trim().trim_start_matches('*').trim();
        let Some(rest) = line.strip_prefix('@') else {
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or_default().to_ascii_lowercase();
        let value = parts.next().unwrap_or_default().trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "name" => meta.name = Some(value),
            "version" => meta.version = Some(value),
            "author" => meta.author = Some(value),
            "description" => meta.description = Some(value),
            "homepage" | "home" => meta.homepage = Some(value),
            _ => {}
        }
    }
    // Fallback: first comment line if no @name was declared.
    if meta.name.is_none() {
        if let Some(first) = header
            .lines()
            .find(|line| line.trim_start().starts_with("//") || line.trim_start().starts_with('*'))
        {
            let text = first
                .trim()
                .trim_start_matches('/')
                .trim_start_matches('*')
                .trim();
            if !text.is_empty() && !text.starts_with('@') {
                meta.name = Some(text.to_string());
            }
        }
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_urls() {
        let spec = RepoSpec::parse("https://github.com/pdone/lx-music-source").unwrap();
        assert_eq!(spec.owner, "pdone");
        assert_eq!(spec.repo, "lx-music-source");
        assert_eq!(
            RepoSpec::parse("git@github.com:pdone/lx-music-source.git").unwrap(),
            spec
        );
        assert_eq!(RepoSpec::parse("pdone/lx-music-source").unwrap(), spec);
        assert!(RepoSpec::parse("not a repo").is_err());
    }

    #[test]
    fn builds_mirror_urls() {
        let spec = RepoSpec::parse("https://github.com/pdone/lx-music-source").unwrap();
        assert_eq!(
            spec.raw_url(
                "https://gh.llkk.cc/https://github.com/pdone/lx-music-source",
                "main",
                "xinghai/latest.js"
            ),
            "https://gh.llkk.cc/https://github.com/pdone/lx-music-source/raw/main/xinghai/latest.js"
        );
        assert_eq!(
            spec.contents_api("", "main"),
            "https://api.github.com/repos/pdone/lx-music-source/contents?ref=main"
        );
    }

    #[test]
    fn parses_readme_source_list() {
        let spec = RepoSpec::parse("https://github.com/pdone/lx-music-source").unwrap();
        let readme = "\
https://raw.githubusercontent.com/pdone/lx-music-source/main/changqing/latest.js
https://gh-proxy.org/raw.githubusercontent.com/pdone/lx-music-source/main/fish/latest.js
https://cdn.jsdelivr.net/gh/pdone/lx-music-source@main/xinghai/latest.js
https://raw.githubusercontent.com/other/repo/main/nope/latest.js
https://raw.githubusercontent.com/pdone/lx-music-source/main/archive/latest.js
";
        assert_eq!(
            readme_source_ids(readme, &spec),
            vec!["changqing", "fish", "xinghai"]
        );
    }

    #[test]
    fn parses_jsdoc_metadata() {
        let script = r#"
/**
 * @name 星海音乐源
 * @version 2.3.1
 * @author lx
 * @description 一个示例音源
 * @homepage https://example.com
 */
const { on, send } = globalThis.lx;
"#;
        let meta = parse_script_meta(script);
        assert_eq!(meta.name.as_deref(), Some("星海音乐源"));
        assert_eq!(meta.version.as_deref(), Some("2.3.1"));
        assert_eq!(meta.author.as_deref(), Some("lx"));
        assert_eq!(meta.description.as_deref(), Some("一个示例音源"));
    }

    #[test]
    fn raw_candidates_are_deduplicated() {
        let config = SourceRepoConfig::default();
        let urls = raw_candidates(&config, "xinghai/latest.js").unwrap();
        assert_eq!(urls.len(), 3);
        assert!(urls[0].contains("gh.llkk.cc"));
    }
}
