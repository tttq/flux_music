//! 本地音频文件的 Range 流响应。
//!
//! 浏览器播放器和飞牛音乐兼容层都要按文件路径直接出流，因此把 Range 解析
//! 与响应拼装抽到这里共用。

use std::path::Path;

use futures_util::TryStreamExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use topcoat::{
    context::Cx,
    router::{request::headers, response::Response, Body, StatusCode},
    Result,
};

use crate::{error::AppError, playback::local_cache::LocalFileCache};

/// 按扩展名推断 Content-Type。
pub fn content_type_for(ext: &str) -> &'static str {
    match ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "aiff" | "aif" => "audio/aiff",
        _ => "audio/mpeg",
    }
}

/// 以 Range 支持的方式输出一个本地音频文件。
pub async fn stream_audio_file(
    cx: &Cx,
    path: &Path,
    ext: &str,
    cache_control: &str,
    label: &str,
) -> Result<Response> {
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|error| AppError::internal(format!("读取{label}信息失败：{error}")))?
        .len();
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| AppError::internal(format!("打开{label}失败：{error}")))?;

    let range = headers(cx)
        .get("range")
        .and_then(|value| value.to_str().ok());
    let (start, end, partial) = if let Some(range) = range {
        match parse_byte_range(range, size) {
            Some((start, end)) => (start, end, true),
            None => {
                return Ok(Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header("content-range", format!("bytes */{size}"))
                    .body(Body::empty())
                    .map_err(|error| {
                        AppError::internal(format!("构建{label}响应失败：{error}"))
                    })?);
            }
        }
    } else {
        (0, size.saturating_sub(1), false)
    };
    let length = if size == 0 { 0 } else { end - start + 1 };
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|error| AppError::internal(format!("定位{label}失败：{error}")))?;
    }

    let body_stream = tokio_util::io::ReaderStream::new(file.take(length))
        .map_ok(http_body::Frame::data)
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) });
    let body = Body::new(http_body_util::StreamBody::new(body_stream));
    let mut builder = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header("content-type", content_type_for(ext))
        .header("content-length", length.to_string())
        .header("accept-ranges", "bytes")
        .header("cache-control", cache_control);
    if partial {
        builder = builder.header("content-range", format!("bytes {start}-{end}/{size}"));
    }
    Ok(builder
        .body(body)
        .map_err(|error| AppError::internal(format!("构建{label}响应失败：{error}")))?)
}

/// 带本地分块缓存的本地音频流。
///
/// 命中远程挂载文件缓存时优先从缓存出流；缓存尚未填充的块会按 Range 需要的
/// 顺序从源文件读取并写入本地，同时后台预读后续块。`cache` 为 `None` 或文件
/// 位于本地磁盘时退化为普通 `stream_audio_file`。
#[allow(clippy::too_many_arguments)]
pub async fn stream_audio_file_cached(
    cx: &Cx,
    path: &Path,
    ext: &str,
    cache_control: &str,
    label: &str,
    cache: Option<&LocalFileCache>,
    force_cache: bool,
    fast_start: bool,
) -> Result<Response> {
    let Some(cache) = cache.filter(|cache| cache.enabled()) else {
        return stream_audio_file(cx, path, ext, cache_control, label).await;
    };
    let Some(entry) = (if force_cache {
        cache.entry_for_always(path).await?
    } else {
        cache.entry_for(path).await?
    }) else {
        cache.note_miss();
        return stream_audio_file(cx, path, ext, cache_control, label).await;
    };
    cache.note_hit();

    if entry.is_complete() {
        return stream_audio_file(cx, &entry.data_path, ext, cache_control, label).await;
    }

    let size = entry.size;
    let range = headers(cx)
        .get("range")
        .and_then(|value| value.to_str().ok());
    let (start, end, partial) = if let Some(range) = range {
        match parse_byte_range(range, size) {
            Some((start, end)) => (start, end, true),
            None => {
                return Ok(Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header("content-range", format!("bytes */{size}"))
                    .body(Body::empty())
                    .map_err(|error| {
                        AppError::internal(format!("构建{label}响应失败：{error}"))
                    })?);
            }
        }
    } else {
        (0, size.saturating_sub(1), false)
    };
    let length = if size == 0 { 0 } else { end - start + 1 };

    // 第一次播放还没有任何分块时，直接从源文件出流，避免为了凑满 1 MB
    // 首块而让手机端一直停在“加载中”；同时后台预读首块附近的分块。
    if fast_start && entry.cached_chunks() == 0 {
        let index = start / entry.chunk_size;
        let fill_entry = entry.clone();
        tokio::spawn(async move {
            let _ = fill_entry.ensure_chunk(index).await;
        });
        cache.prefetch(&entry, index);
        return stream_audio_file(cx, path, ext, cache_control, label).await;
    }

    // 先把首块准备好再发响应头，避免播放器拿到 200 后长时间等不到字节。
    let first_chunk = start / entry.chunk_size;
    entry.ensure_chunk(first_chunk).await?;
    cache.prefetch(&entry, first_chunk);

    let body_stream = cache
        .read_stream(entry, start, end)
        .map_ok(http_body::Frame::data)
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) });
    let body = Body::new(http_body_util::StreamBody::new(body_stream));
    let mut builder = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header("content-type", content_type_for(ext))
        .header("content-length", length.to_string())
        .header("accept-ranges", "bytes")
        .header("cache-control", cache_control);
    if partial {
        builder = builder.header("content-range", format!("bytes {start}-{end}/{size}"));
    }
    Ok(builder
        .body(body)
        .map_err(|error| AppError::internal(format!("构建{label}响应失败：{error}")))?)
}

/// 解析 `Range: bytes=...`。支持 `a-b`、`a-`、`-n`。
pub fn parse_byte_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let value = value.trim().strip_prefix("bytes=")?;
    let (start, end) = value.split_once('-')?;
    if size == 0 {
        return None;
    }
    if start.is_empty() {
        let suffix = end.trim().parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = size.saturating_sub(suffix);
        return Some((start, size - 1));
    }
    let start = start.trim().parse::<u64>().ok()?;
    if start >= size {
        return None;
    }
    let end = if end.trim().is_empty() {
        size - 1
    } else {
        end.trim().parse::<u64>().ok()?.min(size - 1)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_range_headers() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_byte_range("bytes=1000-", 1000), None);
        assert_eq!(parse_byte_range("bytes=abc", 1000), None);
    }

    #[test]
    fn maps_extensions_to_content_types() {
        assert_eq!(content_type_for("flac"), "audio/flac");
        assert_eq!(content_type_for("MP3"), "audio/mpeg");
    }
}
