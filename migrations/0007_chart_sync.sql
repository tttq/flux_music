-- Official chart sync state.
--
-- `period` is the published issue returned by QQ Music's
-- `musicToplist.ToplistInfoServer/GetAll` endpoint (`2026-12-15` for daily
-- charts, `2026_50` for weekly ones). The sync worker only re-snapshots and
-- re-enqueues a chart when this value changes, instead of downloading the same
-- 100~300 songs again on every poll.

CREATE TABLE IF NOT EXISTS chart_sync (
    platform        TEXT NOT NULL,
    remote_id       TEXT NOT NULL,
    title           TEXT NOT NULL DEFAULT '',
    period          TEXT NOT NULL DEFAULT '',
    update_time     TEXT NOT NULL DEFAULT '',
    last_checked_at TEXT,
    last_synced_at  TEXT,
    last_error      TEXT,
    PRIMARY KEY (platform, remote_id)
);