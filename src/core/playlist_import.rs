//! Lightweight NetEase CSV playlist parser used by the import dialog.
//!
//! Export files are small and usually comma separated, but song and artist
//! names may contain commas. This parser handles quoted fields, escaped quotes
//! and a UTF-8 BOM without adding another dependency.

use crate::{
    core::{MusicPlatform, Quality, Track},
    error::{AppError, Result},
};

pub const MAX_CSV_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CSV_ROWS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u32,
    pub song_id: String,
}

fn normalize_header(value: &str) -> String {
    value
        .trim()
        .trim_start_matches('\u{feff}')
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '_' | '-'))
        .collect::<String>()
        .to_lowercase()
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

/// Accepts `269`, `4:29` and `1:02:03`; returns 0 when the value is absent or
/// malformed. CSV duration is only a fallback for missing provider metadata.
fn parse_duration(value: &str) -> u32 {
    let value = value.trim();
    if value.is_empty() {
        return 0;
    }
    if value.chars().all(|ch| ch.is_ascii_digit()) {
        return value.parse().unwrap_or(0);
    }
    let parts = value.split(':').collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) {
        return 0;
    }
    let mut seconds = 0u32;
    for part in parts {
        let part = part.trim();
        if part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()) {
            return 0;
        }
        seconds = seconds
            .saturating_mul(60)
            .saturating_add(part.parse().unwrap_or(0));
    }
    seconds
}

/// Parses a NetEase Cloud Music CSV export into title / artist / song id rows.
///
/// The exporter used by HollyMusic writes:
/// `序号,歌名,歌手,专辑,歌曲ID,时长,热度,状态`. Older exports may only contain
/// `歌名,歌手,歌曲ID`, so album and duration are optional.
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
            "网易云歌曲id",
            "neteasesongid",
            "songid",
            "song_id",
            "id",
            "网易云id",
            "音乐id",
        ],
    )
    .ok_or_else(|| {
        AppError::bad_request(
            "CSV 缺少歌曲 ID 列（歌曲ID / 网易云歌曲ID / song_id）。请使用网易云歌单导出工具重新导出",
        )
    })?;
    let album_index = find_column(&headers, &["专辑", "专辑名", "album", "albumname"]);
    let duration_index = find_column(
        &headers,
        &["时长", "时长秒", "duration", "durationsecs", "durationms"],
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
        let song_id = fields
            .get(id_index)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()))
            .map(ToString::to_string);
        let Some(song_id) = song_id else {
            continue;
        };
        let title = fields
            .get(title_index)
            .map(|value| value.trim())
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let artist = fields
            .get(artist_index)
            .map(|value| value.trim())
            .unwrap_or_default();
        if !seen.insert(song_id.clone()) {
            continue;
        }
        let album = album_index
            .and_then(|index| fields.get(index))
            .map(|value| value.trim())
            .unwrap_or_default();
        let duration_secs = duration_index
            .and_then(|index| fields.get(index))
            .map(|value| parse_duration(value))
            .unwrap_or(0);
        tracks.push(CsvTrack {
            title: title.to_string(),
            artist: if artist.is_empty() {
                "未知艺术家".to_string()
            } else {
                artist.to_string()
            },
            album: album.to_string(),
            duration_secs,
            song_id,
        });
    }
    if tracks.is_empty() {
        return Err(AppError::bad_request(
            "CSV 的「歌曲ID」列没有可用的数字 ID，无法导入。请确认使用网易云歌单导出工具生成的文件",
        ));
    }
    Ok(tracks)
}

/// Merges a CSV row with optional NetEase detail metadata.
///
/// `None` means the batch detail request failed or the song is no longer
/// available. The CSV row is still importable: it keeps its NetEase id, title,
/// artist, album and duration, and starts at 128k quality. This mirrors the
/// HollyMusic import behaviour instead of failing the whole playlist.
pub fn merge_csv_track(row: &CsvTrack, fetched: Option<Track>, track_no: u32) -> (Track, bool) {
    let fallback = fetched.is_none();
    let mut track = fetched.unwrap_or_else(|| {
        Track::new(
            row.song_id.clone(),
            MusicPlatform::Netease,
            row.title.clone(),
            row.artist.clone(),
        )
        .with_qualities(vec![Quality::Standard])
    });
    if track.title.trim().is_empty() {
        track.title = row.title.clone();
    }
    if track.artist.trim().is_empty() || track.artist == "未知艺术家" {
        track.artist = row.artist.clone();
    }
    if track.album.trim().is_empty() || track.album == "未知专辑" {
        track.album = row.album.clone();
    }
    if track.duration_secs == 0 {
        track.duration_secs = row.duration_secs;
    }
    track.id = row.song_id.clone();
    track.platform = MusicPlatform::Netease;
    track.track_no = track_no;
    (track, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_music_playlist_exporter_csv() {
        let csv = "\u{feff}序号,歌名,歌手,专辑,歌曲ID,时长,热度,状态\r\n\
1,\"晴天, Live\",周杰伦,叶惠美,186016,4:29,100,正常\r\n\
2,七里香,周杰伦,七里香,185809,4:59,98,正常\r\n";
        let rows = parse_netease_csv(csv).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "晴天, Live");
        assert_eq!(rows[0].artist, "周杰伦");
        assert_eq!(rows[0].album, "叶惠美");
        assert_eq!(rows[0].duration_secs, 269);
        assert_eq!(rows[0].song_id, "186016");
        assert_eq!(rows[1].song_id, "185809");
    }

    #[test]
    fn parses_bom_quotes_and_aliases() {
        let csv =
            "\u{feff}歌曲名称,歌手,歌曲ID\n\"晴天, Live\",周杰伦,186016\n\"Say \"\"Hi\"\"\",Someone,123\n";
        let rows = parse_netease_csv(csv).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "晴天, Live");
        assert_eq!(rows[0].artist, "周杰伦");
        assert_eq!(rows[0].song_id, "186016");
        assert_eq!(rows[1].title, "Say \"Hi\"");
        assert_eq!(rows[1].song_id, "123");
    }

    #[test]
    fn requires_title_artist_and_id_columns() {
        assert!(parse_netease_csv("歌名,歌曲ID\n晴天,1").is_err());
        assert!(parse_netease_csv("歌手,歌曲ID\n周杰伦,1").is_err());
        assert!(parse_netease_csv("歌名,歌手\n晴天,周杰伦").is_err());
    }

    #[test]
    fn rejects_csv_without_numeric_ids() {
        let error = parse_netease_csv("歌名,歌手,歌曲ID\n晴天,周杰伦,abc\n").unwrap_err();
        assert!(error.user_message().contains("没有可用的数字 ID"));
    }

    #[test]
    fn deduplicates_by_song_id() {
        let rows = parse_netease_csv(
            "歌名,歌手,歌曲ID\n晴天,周杰伦,186016\n晴天,周杰伦,186016\n七里香,周杰伦,2\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].song_id, "186016");
        assert_eq!(rows[1].song_id, "2");
    }

    #[test]
    fn rejects_oversized_csv() {
        let csv = format!("歌名,歌手,歌曲ID\n{}", "x".repeat(MAX_CSV_BYTES));
        assert!(parse_netease_csv(&csv).is_err());
    }

    #[test]
    fn fallback_track_keeps_csv_metadata() {
        let after = "歌名,歌手,专辑,歌曲ID,时长\n晴天,周杰伦,叶惠美,186016,4:29";
        let row = parse_netease_csv(after).unwrap().remove(0);
        let (track, fallback) = merge_csv_track(&row, None, 3);
        assert!(fallback);
        assert_eq!(track.id, "186016");
        assert_eq!(track.platform, MusicPlatform::Netease);
        assert_eq!(track.title, "晴天");
        assert_eq!(track.artist, "周杰伦");
        assert_eq!(track.album, "叶惠美");
        assert_eq!(track.duration_secs, 269);
        assert_eq!(track.track_no, 3);
        assert_eq!(track.qualities, vec![Quality::Standard]);
    }

    #[test]
    fn fetched_track_keeps_cover_and_fills_missing_metadata() {
        let row = parse_netease_csv("歌名,歌手,专辑,歌曲ID,时长\n晴天,周杰伦,叶惠美,186016,4:29")
            .unwrap()
            .remove(0);
        let fetched = Track::new("186016", MusicPlatform::Netease, "晴天", "周杰伦")
            .with_cover("https://example.com/cover.jpg")
            .with_qualities(vec![Quality::High]);
        let (track, fallback) = merge_csv_track(&row, Some(fetched), 1);
        assert!(!fallback);
        assert_eq!(
            track.cover_url.as_deref(),
            Some("https://example.com/cover.jpg")
        );
        assert_eq!(track.album, "叶惠美");
        assert_eq!(track.duration_secs, 269);
        assert_eq!(track.qualities, vec![Quality::High]);
    }
}
