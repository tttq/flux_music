-- Account profile metadata and explicit per-platform account selection.
-- The legacy `priority` column is intentionally kept for compatibility with
-- existing databases, but the application no longer reads or writes it.

ALTER TABLE accounts ADD COLUMN is_selected INTEGER NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN vip_label TEXT;
ALTER TABLE accounts ADD COLUMN avatar_url TEXT;

CREATE TABLE IF NOT EXISTS playlists (
    id              TEXT PRIMARY KEY,
    platform        TEXT NOT NULL,
    remote_id       TEXT NOT NULL,
    name            TEXT NOT NULL,
    cover_url       TEXT,
    creator         TEXT NOT NULL DEFAULT '',
    description     TEXT NOT NULL DEFAULT '',
    track_count     INTEGER NOT NULL DEFAULT 0,
    origin          TEXT NOT NULL DEFAULT 'imported',
    account_id      TEXT NOT NULL DEFAULT '',
    subscribed      INTEGER NOT NULL DEFAULT 0,
    tracks_json     TEXT NOT NULL DEFAULT '[]',
    last_synced_at  TEXT,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (platform, remote_id, origin, account_id)
);

CREATE INDEX IF NOT EXISTS idx_playlists_origin
    ON playlists (origin, platform, account_id, created_at DESC);
