//! Mapping between unified qualities and LX quality identifiers.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::core::quality::Quality;

static QUALITY_KEY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)['"]?(128k|320k|flac24bit|flac|hires|lossless)['"]?\s*:"#)
        .expect("valid quality regex")
});

/// Picks the best obtainable quality for a request.
///
/// When `allow_downgrade` is false only an exact match is returned.
pub fn pick_quality(
    available: &[Quality],
    desired: Quality,
    allow_downgrade: bool,
) -> Option<Quality> {
    if available.contains(&desired) {
        return Some(desired);
    }
    if !allow_downgrade {
        return None;
    }
    desired
        .downgrade_chain()
        .into_iter()
        .find(|quality| *quality != desired && available.contains(quality))
}

/// Reads quality identifiers from a script `qualitys` object.
pub fn qualities_from_value(value: &Value) -> Vec<Quality> {
    let mut qualities = Vec::new();
    if let Some(map) = value.as_object() {
        for key in map.keys() {
            if let Some(quality) = Quality::from_lx_id(key) {
                if !qualities.contains(&quality) {
                    qualities.push(quality);
                }
            }
        }
    }
    qualities.sort();
    qualities
}

/// Best-effort detection of supported qualities by scanning the script text.
pub fn detect_script_qualities(script: &str) -> Vec<Quality> {
    let mut qualities = Vec::new();
    for caps in QUALITY_KEY.captures_iter(script) {
        if let Some(quality) = Quality::from_lx_id(&caps[1]) {
            if !qualities.contains(&quality) {
                qualities.push(quality);
            }
        }
    }
    qualities.sort();
    if qualities.is_empty() {
        Quality::all().to_vec()
    } else {
        qualities
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_exact_then_downgrades() {
        assert_eq!(
            pick_quality(&[Quality::High], Quality::Lossless, true),
            Some(Quality::High)
        );
        assert_eq!(
            pick_quality(&[Quality::High], Quality::Lossless, false),
            None
        );
        assert_eq!(
            pick_quality(&[Quality::Standard, Quality::High], Quality::High, false),
            Some(Quality::High)
        );
    }

    #[test]
    fn detects_qualities_from_script() {
        let script = r#"
            const qualitys = {
              '128k': '128',
              '320k': '320',
              "flac": 'flac',
              flac24bit: 'flac24bit'
            }
        "#;
        assert_eq!(
            detect_script_qualities(script),
            vec![
                Quality::Standard,
                Quality::High,
                Quality::Lossless,
                Quality::HiRes
            ]
        );
    }

    #[test]
    fn defaults_to_all_when_unknown() {
        assert_eq!(detect_script_qualities("const x = 1;").len(), 4);
    }
}
