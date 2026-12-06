-- Persistent music library index.  A row represents one concrete audio file
-- for a normalized song identity and one quality level.  The table survives
-- task-record cleanup and application restarts.

CREATE TABLE IF NOT EXISTS music_index (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    song_key TEXT NOT NULL,
    quality TEXT NOT NULL,
    platform TEXT NOT NULL DEFAULT '',
    track_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL,
    file_size INTEGER NOT NULL DEFAULT 0,
    ext TEXT NOT NULL DEFAULT '',
    duration_secs INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT 'download',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (song_key, quality)
);

CREATE INDEX IF NOT EXISTS idx_music_index_song_quality ON music_index(song_key, quality);
CREATE INDEX IF NOT EXISTS idx_music_index_path ON music_index(path);
CREATE INDEX IF NOT EXISTS idx_music_index_updated ON music_index(updated_at DESC);
