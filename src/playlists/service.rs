//! Playlist discovery, import and cache orchestration.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::{
    accounts::service::AccountService,
    core::{
        merge_csv_track, parse_netease_csv, parse_playlist_refs, MusicPlatform, Playlist,
        PlaylistOrigin, SavedPlaylist,
    },
    error::{AppError, Result},
    providers::manager::ProviderManager,
    storage::playlist_repo::PlaylistRepo,
};

#[derive(Debug, Clone)]
pub struct RefreshReport {
    pub platform: MusicPlatform,
    pub account_name: String,
    pub total: usize,
    pub collected: usize,
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub imported: Vec<SavedPlaylist>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CsvImportReport {
    pub playlist: SavedPlaylist,
    /// Songs imported from CSV metadata because the NetEase detail request
    /// failed or no longer returns that id.
    pub fallback: u32,
}

#[derive(Clone)]
pub struct PlaylistService {
    repo: PlaylistRepo,
    providers: Arc<ProviderManager>,
    accounts: Arc<AccountService>,
}

impl PlaylistService {
    pub fn new(
        repo: PlaylistRepo,
        providers: Arc<ProviderManager>,
        accounts: Arc<AccountService>,
    ) -> Self {
        Self {
            repo,
            providers,
            accounts,
        }
    }

    pub async fn list(
        &self,
        origin: PlaylistOrigin,
        platform: Option<MusicPlatform>,
        limit: u32,
    ) -> Result<Vec<SavedPlaylist>> {
        self.repo.list(origin, platform, limit).await
    }

    pub async fn counts(&self) -> Result<(u64, u64)> {
        self.repo.counts().await
    }

    /// Ensures the four public QQ Music charts exist in the local library.
    /// They are normal imported playlists, so no account or VIP is required.
    pub async fn ensure_default_charts(&self) -> Result<usize> {
        let mut created = 0;
        for (id, name, label) in crate::core::QQ_DEFAULT_CHARTS {
            if self
                .repo
                .find_unique(MusicPlatform::QQMusic, id, PlaylistOrigin::Imported, "")
                .await?
                .is_some()
            {
                continue;
            }
            let now = chrono::Local::now();
            let saved = SavedPlaylist {
                id: uuid::Uuid::new_v4().to_string(),
                platform: MusicPlatform::QQMusic,
                remote_id: (*id).to_string(),
                name: (*name).to_string(),
                cover_url: None,
                creator: "QQ 音乐".to_string(),
                description: format!("QQ 音乐官方{label}榜 · 无需登录，打开后自动同步"),
                track_count: 0,
                origin: PlaylistOrigin::Imported,
                account_id: String::new(),
                subscribed: false,
                tracks: Vec::new(),
                last_synced_at: None,
                created_at: now,
                updated_at: now,
            };
            self.repo.upsert(&saved).await?;
            created += 1;
        }
        Ok(created)
    }

    /// Adds one official QQ chart to the local collection if it is not there
    /// yet. Any chart from the official catalog can be added; the sync worker
    /// then keeps it up to date and downloads every song.
    pub async fn ensure_chart(&self, remote_id: &str, name: &str) -> Result<SavedPlaylist> {
        if let Some(existing) = self
            .repo
            .find_unique(
                MusicPlatform::QQMusic,
                remote_id,
                PlaylistOrigin::Imported,
                "",
            )
            .await?
        {
            return Ok(existing);
        }
        let now = chrono::Local::now();
        let saved = SavedPlaylist {
            id: uuid::Uuid::new_v4().to_string(),
            platform: MusicPlatform::QQMusic,
            remote_id: remote_id.to_string(),
            name: name.to_string(),
            cover_url: None,
            creator: "QQ 音乐".to_string(),
            description: "QQ 音乐官方榜单 · 无需登录，换榜后自动同步并下载".to_string(),
            track_count: 0,
            origin: PlaylistOrigin::Imported,
            account_id: String::new(),
            subscribed: false,
            tracks: Vec::new(),
            last_synced_at: None,
            created_at: now,
            updated_at: now,
        };
        self.repo.upsert(&saved).await
    }

    /// Copies an account playlist into the local collection. The copy is a
    /// normal imported playlist: it survives account refreshes and can be
    /// downloaded or edited independently.
    pub async fn import_account_to_local(&self, id: &str) -> Result<SavedPlaylist> {
        let saved = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
        if saved.origin != PlaylistOrigin::Account {
            return Err(AppError::bad_request("只有账号歌单需要导入到本地"));
        }
        let detail = self.detail(id).await?;
        if detail.tracks.is_empty() {
            return Err(AppError::bad_request("该账号歌单没有可导入的歌曲"));
        }
        let playlist = Playlist {
            id: detail.remote_id.clone(),
            platform: detail.platform,
            name: detail.name.clone(),
            cover_url: detail.cover_url.clone(),
            creator: detail.creator.clone(),
            description: format!("从账号歌单导入 · 原歌单 {}", detail.remote_id),
            track_count: detail.tracks.len() as u32,
            tracks: detail.tracks.clone(),
        };
        let mut copy = SavedPlaylist::from_detail(&playlist);
        copy.name = detail.name.clone();
        copy.cover_url = detail.cover_url.clone();
        copy.creator = detail.creator.clone();
        copy.description = playlist.description;
        self.repo.upsert(&copy).await
    }

    /// Imports every account playlist currently cached in the database,
    /// optionally limited to one platform.
    pub async fn import_all_account_playlists(
        &self,
        platform: Option<MusicPlatform>,
    ) -> Result<(usize, Vec<String>)> {
        let rows = self
            .repo
            .list(PlaylistOrigin::Account, platform, 500)
            .await?;
        let mut imported = 0;
        let mut errors = Vec::new();
        for row in rows {
            match self.import_account_to_local(&row.id).await {
                Ok(_) => imported += 1,
                Err(error) => errors.push(format!("{}：{}", row.name, error.user_message())),
            }
        }
        Ok((imported, errors))
    }

    pub async fn get(&self, id: &str) -> Result<Option<SavedPlaylist>> {
        self.repo.get(id).await
    }

    /// Pulls playlists for the currently selected account of one platform and
    /// replaces only that account's cached rows.
    pub async fn refresh_platform(&self, platform: MusicPlatform) -> Result<RefreshReport> {
        self.refresh_platform_with(platform, |_, _| {}).await
    }

    pub async fn refresh_platform_with<F>(
        &self,
        platform: MusicPlatform,
        progress: F,
    ) -> Result<RefreshReport>
    where
        F: Fn(u8, &str),
    {
        if platform == MusicPlatform::Lx {
            return Err(AppError::bad_request("LX 音源没有账号歌单"));
        }
        progress(8, "读取当前登录账号");
        let account = self.accounts.selected(platform).await?.ok_or_else(|| {
            AppError::bad_request(format!("请先在账号页添加并登录 {} 账号", platform.label()))
        })?;
        progress(28, "请求平台账号歌单");
        let summaries = self.providers.account_playlists(platform).await?;
        progress(72, "写入本地歌单快照");
        let collected = summaries.iter().filter(|item| item.subscribed).count();
        let saved = self
            .repo
            .replace_account(platform, &account.id.to_string(), &summaries)
            .await?;
        progress(96, "整理同步结果");
        Ok(RefreshReport {
            platform,
            account_name: account.account_name,
            total: saved.len(),
            collected,
        })
    }

    pub async fn refresh_all(&self) -> Vec<(MusicPlatform, Result<RefreshReport>)> {
        self.refresh_all_with(|_, _| {}).await
    }

    pub async fn refresh_all_with<F>(
        &self,
        progress: F,
    ) -> Vec<(MusicPlatform, Result<RefreshReport>)>
    where
        F: Fn(u8, &str),
    {
        let platforms = MusicPlatform::account_platforms();
        let count = platforms.len().max(1) as u8;
        let mut reports = Vec::new();
        for (index, platform) in platforms.into_iter().enumerate() {
            let base = index as u8 * 100 / count;
            let span = 100 / count;
            let report = self
                .refresh_platform_with(platform, |percent, detail| {
                    let overall = base.saturating_add(percent.saturating_mul(span) / 100);
                    progress(overall, &format!("{}：{}", platform.label(), detail));
                })
                .await;
            reports.push((platform, report));
        }
        reports
    }

    /// Imports one or more shared playlist links into the local collection.
    pub async fn import_shared(&self, input: &str) -> ImportReport {
        let mut report = ImportReport::default();
        let refs = parse_playlist_refs(input);
        if refs.is_empty() {
            report
                .errors
                .push("没有识别到有效的歌单链接或 ID".to_string());
            return report;
        }
        for reference in refs {
            let reference = match reference {
                Ok(reference) => reference,
                Err(error) => {
                    report.errors.push(error.user_message());
                    continue;
                }
            };
            match self
                .providers
                .playlist_detail(reference.platform, &reference.id)
                .await
            {
                Ok(playlist) => {
                    let saved = SavedPlaylist::from_detail(&playlist);
                    match self.repo.upsert(&saved).await {
                        Ok(saved) => report.imported.push(saved),
                        Err(error) => report.errors.push(format!(
                            "{} 保存失败：{}",
                            reference.platform.label(),
                            error.user_message()
                        )),
                    }
                }
                Err(error) => report.errors.push(format!(
                    "{} {}：{}",
                    reference.platform.label(),
                    reference.id,
                    error.user_message()
                )),
            }
        }
        report
    }

    /// Imports a NetEase CSV export. Song metadata is resolved through the
    /// official batch song endpoint; when that endpoint fails (network, rate
    /// limit, removed songs), the CSV row is still imported with its id, title,
    /// artist, album and duration instead of failing the whole playlist.
    pub async fn import_csv(&self, name: &str, csv: &str) -> Result<CsvImportReport> {
        let rows = parse_netease_csv(csv)?;
        let ids = rows
            .iter()
            .map(|row| row.song_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let fetched = match self
            .providers
            .tracks_by_ids(MusicPlatform::Netease, &ids)
            .await
        {
            Ok(tracks) => tracks,
            Err(error) => {
                tracing::warn!(%error, "网易云 CSV 详情补全失败，改用 CSV 基础信息导入");
                Vec::new()
            }
        };
        let mut by_id = fetched
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect::<HashMap<_, _>>();
        let mut tracks = Vec::with_capacity(rows.len());
        let mut fallback = 0u32;
        for (index, row) in rows.into_iter().enumerate() {
            let detail = by_id.remove(&row.song_id);
            let (track, used_fallback) = merge_csv_track(&row, detail, (index + 1) as u32);
            if used_fallback {
                fallback += 1;
            }
            tracks.push(track);
        }
        let now = chrono::Local::now();
        let playlist_name = if name.trim().is_empty() {
            format!("CSV 导入 · {}", now.format("%Y-%m-%d %H:%M"))
        } else {
            name.trim().to_string()
        };
        let playlist = Playlist {
            id: format!("csv-{}", uuid::Uuid::new_v4()),
            platform: MusicPlatform::Netease,
            name: playlist_name,
            cover_url: tracks.first().and_then(|track| track.cover_url.clone()),
            creator: "CSV 导入".to_string(),
            description: if fallback == 0 {
                "从网易云 CSV 导入".to_string()
            } else {
                format!("从网易云 CSV 导入，{fallback} 首暂未获取到详情，使用 CSV 基础信息")
            },
            track_count: tracks.len() as u32,
            tracks,
        };
        let saved = self
            .repo
            .upsert(&SavedPlaylist::from_detail(&playlist))
            .await?;
        Ok(CsvImportReport {
            playlist: saved,
            fallback,
        })
    }

    /// Pulls the latest snapshot for one of the four public QQ charts.
    /// Unlike `detail`, this never returns the cached snapshot: the local
    /// chart playlist must be refreshed even after it already has tracks.
    pub async fn refresh_default_chart(&self, remote_id: &str) -> Result<SavedPlaylist> {
        let saved = self
            .repo
            .find_unique(
                MusicPlatform::QQMusic,
                remote_id,
                PlaylistOrigin::Imported,
                "",
            )
            .await?
            .ok_or_else(|| AppError::NotFound(format!("默认榜单不存在：{remote_id}")))?;
        let playlist = self
            .providers
            .playlist_detail(MusicPlatform::QQMusic, remote_id)
            .await?;
        let mut updated = saved;
        updated.name = playlist.name;
        updated.cover_url = playlist.cover_url.or(updated.cover_url);
        updated.creator = playlist.creator;
        updated.description = playlist.description;
        updated.track_count = playlist.tracks.len() as u32;
        updated.tracks = playlist.tracks;
        updated.last_synced_at = Some(chrono::Local::now());
        updated.updated_at = chrono::Local::now();
        self.repo.upsert(&updated).await
    }

    /// Refresh all four QQ charts and return the playlists that now have songs.
    pub async fn refresh_default_charts(&self) -> Vec<(SavedPlaylist, Result<SavedPlaylist>)> {
        let mut out = Vec::new();
        for (id, name, _) in crate::core::QQ_DEFAULT_CHARTS {
            let result = self.refresh_default_chart(id).await;
            match &result {
                Ok(playlist) => tracing::info!(
                    chart = %name,
                    tracks = playlist.tracks.len(),
                    "QQ 音乐默认榜单已刷新"
                ),
                Err(error) => tracing::warn!(chart = %name, %error, "刷新 QQ 音乐默认榜单失败"),
            }
            match result {
                Ok(playlist) => out.push((playlist.clone(), Ok(playlist))),
                Err(error) => {
                    // 保留旧快照也可以下载，只是本次刷新失败；调用方按错误记录。
                    if let Ok(Some(old)) = self
                        .repo
                        .find_unique(MusicPlatform::QQMusic, id, PlaylistOrigin::Imported, "")
                        .await
                    {
                        out.push((old, Err(error)));
                    }
                }
            }
        }
        out
    }

    pub async fn detail(&self, id: &str) -> Result<SavedPlaylist> {
        let saved = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
        // 默认榜单是“活歌单”：打开时如果快照超过 10 分钟就强制拉一次。
        // 以前有 tracks 就直接返回缓存，导致榜单永远停在第一次导入时的歌。
        if saved.platform == MusicPlatform::QQMusic && crate::core::is_qq_toplist(&saved.remote_id)
        {
            let stale = saved
                .last_synced_at
                .map(|at| chrono::Local::now().signed_duration_since(at).num_minutes() >= 10)
                .unwrap_or(true);
            if stale {
                match self.refresh_default_chart(&saved.remote_id).await {
                    Ok(refreshed) => return Ok(refreshed),
                    Err(error) => {
                        tracing::warn!(playlist = %saved.name, %error, "打开默认榜单时刷新失败，使用旧快照");
                    }
                }
            }
        }
        if !saved.tracks.is_empty() {
            return Ok(saved);
        }
        let playlist = self
            .providers
            .playlist_detail(saved.platform, &saved.remote_id)
            .await?;
        let mut updated = saved.clone();
        updated.name = playlist.name;
        updated.cover_url = playlist.cover_url.or(updated.cover_url);
        updated.creator = playlist.creator;
        updated.description = playlist.description;
        updated.track_count = playlist.tracks.len() as u32;
        updated.tracks = playlist.tracks;
        updated.last_synced_at = Some(chrono::Local::now());
        updated.updated_at = chrono::Local::now();
        self.repo.upsert(&updated).await
    }

    pub async fn delete_imported(&self, id: &str) -> Result<bool> {
        let saved = self
            .repo
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound("歌单不存在".to_string()))?;
        if saved.origin == PlaylistOrigin::Account {
            return Err(AppError::bad_request(
                "账号歌单由平台同步维护，请在账号页刷新，不能单独删除",
            ));
        }
        self.repo.delete(id).await
    }
}
