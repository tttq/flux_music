//! `MusicProvider` adapter over a runnable LX source.

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    core::{LyricInfo, MusicPlatform, Playlist, Quality, StreamInfo, Track},
    error::{AppError, Result},
    lx_runtime::LxMusicSource,
    providers::MusicProvider,
};

#[derive(Clone)]
pub struct LxProvider {
    source: Arc<LxMusicSource>,
}

impl std::fmt::Debug for LxProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LxProvider")
            .field("source", &self.source.id)
            .finish()
    }
}

impl LxProvider {
    pub fn new(source: Arc<LxMusicSource>) -> Self {
        Self { source }
    }

    pub fn source(&self) -> &Arc<LxMusicSource> {
        &self.source
    }
}

#[async_trait]
impl MusicProvider for LxProvider {
    fn name(&self) -> &str {
        &self.source.name
    }

    fn platform(&self) -> MusicPlatform {
        MusicPlatform::Lx
    }

    async fn search(
        &self,
        keyword: &str,
        page: u32,
        limit: u32,
        _cookie: Option<&str>,
    ) -> Result<Vec<Track>> {
        self.source.search(keyword, page, limit).await
    }

    async fn get_music_url(
        &self,
        track: &Track,
        quality: Quality,
        _cookie: Option<&str>,
    ) -> Result<StreamInfo> {
        self.source.get_music_url(track, quality).await
    }

    async fn get_lyric(&self, track: &Track, _cookie: Option<&str>) -> Result<LyricInfo> {
        self.source.get_lyric(track).await
    }

    async fn get_pic(&self, track: &Track, _cookie: Option<&str>) -> Result<Option<String>> {
        self.source.get_pic(track).await
    }

    async fn playlist_detail(&self, _id: &str, _cookie: Option<&str>) -> Result<Playlist> {
        Err(AppError::Unsupported(
            "LX 音源不支持直接读取歌单，请使用网易云/QQ 官方源".to_string(),
        ))
    }
}
