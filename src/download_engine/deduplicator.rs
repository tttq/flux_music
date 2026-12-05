//! Deduplication index for completed tracks.
//!
//! The index is rebuilt from completed download tasks at startup. The key is
//! the normalized `title + artist` pair instead of the platform song id, so a
//! song that appears on the hot/new/rising charts, or on two providers, is
//! downloaded only once. The local path is retained so playlists can show a
//! "本地" badge and M3U8 exports can reference the existing file.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use parking_lot::Mutex;

use crate::core::{DownloadStatus, DownloadTask, Track};

#[derive(Debug, Default)]
pub struct Deduplicator {
    done: Mutex<HashMap<String, PathBuf>>,
}

impl Deduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(track: &Track) -> String {
        track.match_key()
    }

    pub fn load(&self, tasks: &[DownloadTask]) {
        let mut done = self.done.lock();
        done.clear();
        for task in tasks {
            if let DownloadStatus::Completed { path, .. } = &task.status {
                let path = PathBuf::from(path);
                if path.exists() {
                    done.entry(Self::key(&task.track)).or_insert(path);
                }
            }
        }
    }

    pub fn is_done(&self, track: &Track) -> bool {
        self.done
            .lock()
            .get(&Self::key(track))
            .is_some_and(|path| path.exists())
    }

    pub fn local_path(&self, track: &Track) -> Option<PathBuf> {
        self.done
            .lock()
            .get(&Self::key(track))
            .filter(|path| path.exists())
            .cloned()
    }

    pub fn mark_done(&self, track: &Track, path: impl AsRef<Path>) {
        self.done
            .lock()
            .insert(Self::key(track), path.as_ref().to_path_buf());
    }

    pub fn mark_pending(&self, track: &Track) {
        self.done.lock().remove(&Self::key(track));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MusicPlatform;

    #[test]
    fn tracks_completion_by_normalized_song() {
        let dedup = Deduplicator::new();
        let track = Track::new("1", MusicPlatform::Netease, "晴天", "周杰伦");
        assert!(!dedup.is_done(&track));
        let path = std::env::temp_dir().join("flux-dedup-test.flac");
        std::fs::write(&path, b"x").unwrap();
        dedup.mark_done(&track, &path);
        assert!(dedup.is_done(&track));
        assert_eq!(dedup.local_path(&track), Some(path.clone()));

        // Same normalized title/artist from another provider is the same song.
        let other = Track::new("2", MusicPlatform::QQMusic, "晴天", "周杰伦");
        assert!(dedup.is_done(&other));
        assert_eq!(dedup.local_path(&other), Some(path.clone()));
        let _ = std::fs::remove_file(path);
        assert!(!dedup.is_done(&other));
        assert!(dedup.local_path(&other).is_none());
    }
}
