//! Music providers: official NetEase / QQ APIs plus LX source fallback.

pub mod http;
pub mod lx_provider;
pub mod manager;
pub mod netease;
pub mod qqmusic;

use async_trait::async_trait;

use crate::{
    core::{
        AccountProfile, ChartMeta, LyricInfo, MusicPlatform, Playlist, PlaylistSummary, Quality,
        StreamInfo, Track,
    },
    error::{AppError, Result},
};

/// A music metadata / playback provider.
///
/// `cookie` is passed per call so the manager can rotate accounts without
/// rebuilding providers.
#[async_trait]
pub trait MusicProvider: Send + Sync {
    fn name(&self) -> &str;
    fn platform(&self) -> MusicPlatform;

    async fn search(
        &self,
        keyword: &str,
        page: u32,
        limit: u32,
        cookie: Option<&str>,
    ) -> Result<Vec<Track>>;

    async fn get_music_url(
        &self,
        track: &Track,
        quality: Quality,
        cookie: Option<&str>,
    ) -> Result<StreamInfo>;

    async fn get_lyric(&self, track: &Track, cookie: Option<&str>) -> Result<LyricInfo>;

    async fn get_pic(&self, track: &Track, cookie: Option<&str>) -> Result<Option<String>>;

    async fn playlist_detail(&self, id: &str, cookie: Option<&str>) -> Result<Playlist>;

    /// Reads the signed-in user's nickname, avatar and membership state.
    async fn account_profile(&self, _cookie: Option<&str>) -> Result<AccountProfile> {
        Err(AppError::Unsupported(format!(
            "{} 不支持读取账号资料",
            self.name()
        )))
    }

    /// Lists playlists created or collected by the signed-in user.
    async fn account_playlists(&self, _cookie: Option<&str>) -> Result<Vec<PlaylistSummary>> {
        Err(AppError::Unsupported(format!(
            "{} 不支持读取账号歌单",
            self.name()
        )))
    }

    /// Loads track metadata for a set of platform song ids.
    async fn tracks_by_ids(&self, _ids: &[String], _cookie: Option<&str>) -> Result<Vec<Track>> {
        Err(AppError::Unsupported(format!(
            "{} 不支持批量读取歌曲",
            self.name()
        )))
    }

    /// Platform daily recommendation. Official providers may implement it.
    async fn daily_recommend(&self, _cookie: Option<&str>) -> Result<Vec<Track>> {
        Err(AppError::Unsupported(format!(
            "{} 不支持每日推荐",
            self.name()
        )))
    }

    /// Official chart catalog with the current published issue per chart.
    /// Providers without chart support return an empty list.
    async fn chart_catalog(&self, _cookie: Option<&str>) -> Result<Vec<ChartMeta>> {
        Ok(Vec::new())
    }
}

/// Percent-encodes a query component.
pub fn encode_query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
