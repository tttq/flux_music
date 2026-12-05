//! Download pipeline: path resolution, HTTP download, tagging and orchestration.

pub mod archive;
pub mod deduplicator;
pub mod file_downloader;
pub mod path_resolver;
pub mod tag_writer;
pub mod task_scheduler;

pub use deduplicator::Deduplicator;
pub use file_downloader::{
    download, DownloadOutcome, DownloadSpec, ProgressFn, ProgressSnapshot, SpeedLimiter,
};
pub use path_resolver::{resolve as resolve_destination, Destination};
pub use tag_writer::{write_cover, write_lyric, write_tags, TrackTags};
pub use task_scheduler::{DownloadEngine, EnqueueOptions, TaskEvent};
