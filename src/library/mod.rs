//! Music library indexing and generated playlist files.

pub mod fn_music;
pub mod index;
pub mod playlists;
pub mod scan;

pub use fn_music::{FnConnectionReport, FnMusicService, FnSyncReport};

pub use index::MusicIndex;
pub use playlists::{PlaylistFileReport, PlaylistFiles, PlaylistSyncReport};
pub use scan::ScanReport;
