//! Lightweight NetEase CSV playlist parser used by the import dialog.
//!
//! Export files are small and usually comma separated, but song and artist
//! names may contain commas. This parser handles quoted fields, escaped quotes
//! and a UTF-8 BOM without adding another dependency.

use crate::error::{AppError, Result};

pub const MAX_CSV_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CSV_ROWS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvTrack {
    pub title: String,
    pub artist: String,
    pub song_id: Option<String>,
}

fn normalize_header(value: &str) -> String {
    value
        .trim()
        .trim_start_matches('\u{feff}')
        .replace([' ', '\t', '_', '-'], "")
        .to_ascii_lowercase()
}

fn find_column(headers: &[String], aliases: &[&str]) -> Option<usize> {
    headers.iter().position(|header| {
        aliases
            .iter()
            .any(|alias| header == &normalize_header(alias))
    })
}

fn parse_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            }
            '"' if field.trim().is_empty() && !quoted => {
                field.clear();
                quoted = true;
            }
            ',' if !quoted => {
                fields.push(field.trim().to_string());
                field.clear();
            }
            _ => field.push(ch),
        }
    }
    fields.push(field.trim().to_string());
    fields
}

/// Parses a NetEase Cloud Music CSV export into title / artist / song id rows.
pub fn parse_netease_csv(input: &str) -> Result<Vec<CsvTrack>> {
    if input.len() > MAX_CSV_BYTES {
        return Err(AppError::bad_request(format!(
            "CSV 超过 {} MB 限制",
            MAX_CSV_BYTES / 1024 / 1024
        )));
    }
    let text = input.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Err(AppError::bad_request("CSV 内容为空"));
    }
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() < 2 {
        return Err(AppError::bad_request("CSV 至少需要表头和一行歌曲"));
    }
    let headers = parse_row(lines[0])
        .into_iter()
        .map(|header| normalize_header(&header))
        .collect::<Vec<_>>();
    let title_index = find_column(
        &headers,
        &["歌名", "歌曲名", "歌曲名称", "title", "name", "songname"],
    )
    .ok_or_else(|| AppError::bad_request("CSV 缺少歌名列（歌名 / 歌曲名称 / title）"))?;
    let artist_index = find_column(&headers, &["歌手", "艺术家", "artist", "singer", "singers"])
        .ok_or_else(|| AppError::bad_request("CSV 缺歌手列（歌手 / 艺术家 / artist）"))?;
    let id_index = find_column(
        &headers,
        &[
            "歌曲id",
            "歌曲ID",
            "songid",
            "song_id",
            "id",
            "网易云id",
            "音乐id",
        ],
    );

    let mut tracks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in lines.iter().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        if tracks.len() >= MAX_CSV_ROWS {
            return Err(AppError::bad_request(format!(
                "CSV 最多支持 {MAX_CSV_ROWS} 行歌曲"
            )));
        }
        let fields = parse_row(line);
        let title = fields
            .get(title_index)
            .map(|value| value.trim())
            .unwrap_or_default();
        let artist = fields
            .get(artist_index)
            .map(|value| value.trim())
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let song_id = id_index
            .and_then(|index| fields.get(index))
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()))
            .map(ToString::to_string);
        let key = format!(
            "{title}\u{1f}{artist}\u{1f}{}",
            song_id.clone().unwrap_or_default()
        );
        if !seen.insert(key) {
            continue;
        }
        tracks.push(CsvTrack {
            title: title.to_string(),
            artist: if artist.is_empty() {
                "未知艺术家".to_string()
            } else {
                artist.to_string()
            },
            song_id,
        });
    }
    if tracks.is_empty() {
        return Err(AppError::bad_request("CSV 中没有可导入的歌曲"));
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bom_quotes_and_aliases() {
        let csv = "\u{feff}歌曲名称,歌手,歌曲ID\n\"晴天, Live\",周杰伦,186016\n\"Say \"\"Hi\"\"\",Someone,123\n";
        let rows = parse_netease_csv(csv).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "晴天, Live");
        assert_eq!(rows[0].artist, "周杰伦");
        assert_eq!(rows[0].song_id.as_deref(), Some("186016"));
        assert_eq!(rows[1].title, "Say \"Hi\"");
        assert_eq!(rows[1].song_id.as_deref(), Some("123"));
    }

    #[test]
    fn requires_title_and_artist_columns() {
        assert!(parse_netease_csv("歌名,歌曲ID\n晴天,1").is_err());
        assert!(parse_netease_csv("歌手,歌曲ID\n周杰伦,1").is_err());
    }

    #[test]
    fn deduplicates_and_keeps_rows_without_ids() {
        let rows =
            parse_netease_csv("歌名,歌手,歌曲ID\n晴天,周杰伦,\n晴天,周杰伦,\n七里香,周杰伦,2\n")
                .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].song_id.is_none());
        assert_eq!(rows[1].song_id.as_deref(), Some("2"));
    }

    #[test]
    fn rejects_oversized_csv() {
        let csv = format!("歌名,歌手\n{}", "x".repeat(MAX_CSV_BYTES));
        assert!(parse_netease_csv(&csv).is_err());
    }
}
