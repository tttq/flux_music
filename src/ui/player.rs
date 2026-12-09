//! Browser playback API and audio stream proxy.

use std::str::FromStr;

use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::json;
use topcoat::{
    context::{context, Cx},
    router::{
        content::Json, path_param, request::headers, response::Response, route, Body, StatusCode,
    },
    Result,
};

use crate::playback::file_stream::{stream_audio_file, stream_audio_file_cached};
use crate::{app::AppState, core::Quality, core::Track, error::AppError};

path_param!(session_id);
path_param!(cache_key);

fn app(cx: &Cx) -> AppState {
    context::<AppState>(cx).clone()
}

#[derive(Debug, Deserialize)]
pub struct PlaybackRequest {
    #[serde(default)]
    pub playlist_id: Option<String>,
    #[serde(default)]
    pub index: Option<usize>,
    /// A track supplied directly by search, charts or a source test. This
    /// lets the player play anything without first saving a playlist.
    #[serde(default)]
    pub track: Option<Track>,
    /// Music-library GUID for exact local playback. Search results carry this
    /// so duplicate titles/artists cannot resolve to the wrong file.
    #[serde(default)]
    pub local_guid: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PrefetchRequest {
    /// The track currently being played. Its cache fill gates the prefetch so
    /// preloading does not compete with the active song.
    #[serde(default)]
    pub current: Option<Track>,
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub quality: Option<String>,
}

#[route(POST "/api/playback/prefetch")]
pub async fn prefetch(
    cx: &Cx,
    Json(input): Json<PrefetchRequest>,
) -> Result<Json<serde_json::Value>> {
    let state = app(cx);
    let quality = input
        .quality
        .as_deref()
        .and_then(|value| Quality::from_str(value.trim()).ok())
        .unwrap_or(Quality::Lossless);
    // Tracks already present in the music library need neither a cache fill
    // nor an upstream request.
    let current = input
        .current
        .filter(|track| state.engine.local_path(track).is_none());
    let tracks = input
        .tracks
        .into_iter()
        .filter(|track| state.engine.local_path(track).is_none())
        .collect::<Vec<_>>();
    let queued = state
        .playback
        .prefetch(state.providers.clone(), current, tracks, quality, 3);
    Ok(Json(json!({
        "queued": queued,
        "limit": 3,
    })))
}

#[route(POST "/api/playback")]
pub async fn resolve(
    cx: &Cx,
    Json(input): Json<PlaybackRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>)> {
    let state = app(cx);
    let result = async {
        let track = if let Some(track) = input.track {
            track
        } else {
            let playlist_id = input
                .playlist_id
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("缺少歌曲或歌单".to_string()))?;
            let index = input
                .index
                .ok_or_else(|| AppError::BadRequest("缺少歌曲序号".to_string()))?;
            let playlist = state.playlists.detail(playlist_id).await?;
            playlist
                .tracks
                .get(index)
                .cloned()
                .ok_or_else(|| AppError::NotFound("歌曲不存在".to_string()))?
        };
        let quality = input
            .quality
            .as_deref()
            .and_then(|value| Quality::from_str(value.trim()).ok())
            .unwrap_or(Quality::Lossless);
        let local_path = match input.local_guid.as_deref() {
            Some(guid) => crate::fn_music_api::library::Library::load(&state)
                .find(guid)
                .map(|entry| std::path::PathBuf::from(&entry.path)),
            None => state.engine.local_path(&track),
        };
        state
            .playback
            .create(&state.providers, track, quality, local_path)
            .await
    }
    .await;
    match result {
        Ok(ticket) => Ok((StatusCode::OK, Json(json!(ticket)))),
        Err(error) => {
            let status = match error {
                AppError::NotFound(_) => StatusCode::NOT_FOUND,
                AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
                _ => StatusCode::BAD_GATEWAY,
            };
            Ok((
                status,
                Json(json!({
                    "error": error.user_message(),
                })),
            ))
        }
    }
}

#[route(GET "/api/playback/stream/{session_id}")]
pub async fn stream(cx: &Cx) -> Result<Response> {
    let id = session_id(cx).to_string();
    proxy_playback_session(cx, &id).await
}

/// 把播放票据的音频流代理给调用方。飞牛音乐兼容层的在线曲目也复用它，
/// 这样 Range、Content-Range 与缓存响应头都只有一份实现。
pub async fn proxy_playback_session(cx: &Cx, id: &str) -> Result<Response> {
    let state = app(cx);
    let range = headers(cx)
        .get("range")
        .and_then(|value| value.to_str().ok());
    let upstream = state.playback.open_stream(id, range).await?;
    let status = upstream.status();
    let mut builder = Response::builder().status(status);
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "cache-control",
        "etag",
    ] {
        if let Some(value) = upstream.headers().get(name) {
            builder = builder.header(name, value);
        }
    }
    let body_stream = upstream
        .bytes_stream()
        .map_ok(http_body::Frame::data)
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) });
    let body = Body::new(http_body_util::StreamBody::new(body_stream));
    Ok(builder
        .body(body)
        .map_err(|error| AppError::internal(format!("构建播放响应失败：{error}")))?)
}

/// Serves a completed playback-cache file with HTTP Range support, so a
/// second play can start instantly and seeking still works offline.
#[route(GET "/api/playback/cache/{cache_key}")]
pub async fn cached_stream(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let key = cache_key(cx);
    let entry = state
        .playback
        .cached(key)
        .ok_or_else(|| AppError::NotFound("缓存音频不存在".to_string()))?;
    stream_audio_file(
        cx,
        &entry.path,
        &entry.ext,
        "private, max-age=3600",
        "缓存音频",
    )
    .await
}

/// Serves a completed download from the music library. The path lives only in
/// the server-side playback session, so the browser never receives a local
/// filesystem path.
#[route(GET "/api/playback/local/{session_id}")]
pub async fn local_stream(cx: &Cx) -> Result<Response> {
    let state = app(cx);
    let id = session_id(cx).to_string();
    let path = state
        .playback
        .local_file(&id)
        .ok_or_else(|| AppError::NotFound("本地播放会话不存在或已过期".to_string()))?;
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("mp3")
        .to_ascii_lowercase();
    stream_audio_file_cached(
        cx,
        &path,
        &ext,
        "private, no-cache",
        "本地音频",
        Some(state.local_cache.as_ref()),
        true,
        true,
    )
    .await
}
