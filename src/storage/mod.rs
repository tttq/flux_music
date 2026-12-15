//! Persistence layer backed by SQLite.

pub mod account_repo;
pub mod chart_sync_repo;
pub mod db;
pub mod event_repo;
pub mod fn_music_repo;
pub mod lx_source_repo;
pub mod music_index_repo;
pub mod playlist_repo;
pub mod schedule_repo;
pub mod settings_repo;
pub mod task_repo;

pub use account_repo::AccountRepo;
pub use chart_sync_repo::{ChartSyncRepo, ChartSyncState};
pub use db::Database;
pub use event_repo::{EventRecord, EventRepo};
pub use fn_music_repo::{FnMusicRepo, FnSession};
pub use lx_source_repo::LxSourceRepo;
pub use music_index_repo::{MusicIndexEntry, MusicIndexRepo};
pub use playlist_repo::PlaylistRepo;
pub use schedule_repo::ScheduleRepo;
pub use settings_repo::{
    SettingsRepo, KEY_LAST_SOURCE_ERROR, KEY_LAST_SOURCE_SYNC, KEY_LAST_SOURCE_SYNC_REPORT,
};
pub use task_repo::{TaskBatch, TaskQuery, TaskRepo};
