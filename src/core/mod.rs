//! Core domain models.

pub mod account;
pub mod download_task;
pub mod platform;
pub mod playlist;
pub mod playlist_import;
pub mod quality;
pub mod schedule;
pub mod source;
pub mod track;

pub use account::{AccountProfile, MusicAccount, QrLoginSession, QrLoginState, VipLevel};
pub use download_task::{DownloadStatus, DownloadTask, TaskStats};
pub use platform::MusicPlatform;
pub use playlist::{
    is_qq_toplist, merge_daily_history, parse_playlist_ref, parse_playlist_refs, qq_chart_order,
    ChartMeta, Playlist, PlaylistOrigin, PlaylistRef, PlaylistSummary, SavedPlaylist,
    DAILY_HISTORY_LIMIT, QQ_DEFAULT_CHARTS, QQ_TOPLIST_IDS,
};
pub use playlist_import::{merge_csv_track, parse_netease_csv, CsvTrack};
pub use quality::Quality;
pub use schedule::{ScheduleRun, ScheduleTask, TaskKind};
pub use source::{
    HealthDimension, HealthReport, LxSource, LxSourceVersion, ManualTestReport, SourceKind,
    SourceMatrixCell, SourceMatrixRow, SourceStatus, SourceSyncReport, SourceTestMatrix,
    SourceTestTarget,
};
pub use track::{LyricInfo, SearchResult, StreamInfo, Track};
