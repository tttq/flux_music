//! Audio tag, lyric and cover sidecar writing.

use std::path::Path;

use lofty::{
    config::WriteOptions,
    file::FileType,
    picture::{MimeType, Picture, PictureType},
    tag::{Accessor, ItemKey, Tag, TagExt, TagType},
};

use crate::error::{AppError, Result};

#[derive(Debug, Clone, Default)]
pub struct TrackTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: u32,
    pub track_total: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub comment: Option<String>,
    pub lyrics: Option<String>,
    pub cover: Option<Vec<u8>>,
}

fn tag_type_for_extension(ext: &str) -> Result<(FileType, TagType)> {
    let file_type = FileType::from_ext(ext.trim_start_matches('.'))
        .ok_or_else(|| AppError::bad_request(format!("无法识别的音频格式：{ext}")))?;
    Ok((file_type, file_type.primary_tag_type()))
}

fn cover_mime(bytes: &[u8]) -> MimeType {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        MimeType::Png
    } else {
        MimeType::Jpeg
    }
}

/// Writes ID3v2 / Vorbis / MP4 tags to an audio file.
pub fn write_tags(path: &Path, tags: &TrackTags) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let (_file_type, tag_type) = tag_type_for_extension(ext)?;
    let mut tag = Tag::new(tag_type);
    if !tags.title.is_empty() {
        tag.set_title(tags.title.clone());
    }
    if !tags.artist.is_empty() {
        tag.set_artist(tags.artist.clone());
    }
    if !tags.album.is_empty() {
        tag.set_album(tags.album.clone());
    }
    if !tags.album_artist.is_empty() {
        tag.insert_text(ItemKey::AlbumArtist, tags.album_artist.clone());
    }
    if tags.track_no > 0 {
        tag.set_track(tags.track_no);
    }
    if let Some(total) = tags.track_total {
        tag.set_track_total(total);
    }
    if let Some(year) = tags.year {
        tag.set_year(year);
    }
    if let Some(genre) = &tags.genre {
        tag.set_genre(genre.clone());
    }
    if let Some(comment) = &tags.comment {
        tag.set_comment(comment.clone());
    }
    if let Some(lyrics) = &tags.lyrics {
        if !lyrics.trim().is_empty() {
            tag.insert_text(ItemKey::Lyrics, lyrics.clone());
        }
    }
    if let Some(cover) = &tags.cover {
        if !cover.is_empty() {
            let picture = Picture::new_unchecked(
                PictureType::CoverFront,
                Some(cover_mime(cover)),
                None,
                cover.clone(),
            );
            tag.push_picture(picture);
        }
    }
    tag.save_to_path(path, WriteOptions::default())?;
    Ok(())
}

/// Writes a `.lrc` sidecar next to the audio file (UTF-8, no BOM).
pub fn write_lyric(path: &Path, lyric: &str) -> Result<()> {
    if lyric.trim().is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, lyric)?;
    Ok(())
}

/// Writes `cover.jpg` into the album directory, skipping identical files.
pub fn write_cover(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Ok(existing) = std::fs::read(path) {
        if existing == bytes {
            return Ok(());
        }
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Minimal PCM WAV used by tests and by the "sample" command.
pub fn silent_wav(seconds: u32, sample_rate: u32) -> Vec<u8> {
    let data_len = seconds.max(1) * sample_rate;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, 128);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::{file::TaggedFileExt, read_from_path, tag::Accessor};

    #[test]
    fn writes_and_reads_wav_tags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.wav");
        std::fs::write(&path, silent_wav(1, 8000)).unwrap();
        let tags = TrackTags {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            album: "叶惠美".to_string(),
            album_artist: "周杰伦".to_string(),
            track_no: 3,
            track_total: Some(10),
            year: Some(2003),
            lyrics: Some("[00:00]测试".to_string()),
            ..Default::default()
        };
        write_tags(&path, &tags).unwrap();
        let tagged = read_from_path(&path).unwrap();
        let tag = tagged.primary_tag().or_else(|| tagged.first_tag()).unwrap();
        assert_eq!(tag.title().as_deref(), Some("晴天"));
        assert_eq!(tag.artist().as_deref(), Some("周杰伦"));
        assert_eq!(tag.track(), Some(3));
        assert_eq!(tag.year(), Some(2003));
    }

    #[test]
    fn writes_lyric_and_cover() {
        let dir = tempfile::tempdir().unwrap();
        let lyric = dir.path().join("a.lrc");
        write_lyric(&lyric, "[00:01]hi").unwrap();
        assert_eq!(std::fs::read_to_string(&lyric).unwrap(), "[00:01]hi");
        let cover = dir.path().join("cover.jpg");
        write_cover(&cover, b"fake-jpeg").unwrap();
        write_cover(&cover, b"fake-jpeg").unwrap();
        assert_eq!(std::fs::read(&cover).unwrap(), b"fake-jpeg");
    }

    #[test]
    fn rejects_unknown_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xyz");
        std::fs::write(&path, b"x").unwrap();
        assert!(write_tags(&path, &TrackTags::default()).is_err());
    }
}
