-- Initial schema for the music downloader.

CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    account_name TEXT NOT NULL,
    vip_level TEXT NOT NULL DEFAULT 'none',
    cookie_encrypted TEXT NOT NULL,
    cookie_hint TEXT NOT NULL DEFAULT '',
    expires_at TEXT,
    is_active INTEGER NOT NULL DEFAULT 1,
    priority INTEGER NOT NULL DEFAULT 0,
    request_count INTEGER NOT NULL DEFAULT 0,
    last_used_at TEXT,
    created_at TEXT NOT NULL,
    UNIQUE (platform, account_name)
);

CREATE INDEX IF NOT EXISTS idx_accounts_platform ON accounts(platform, is_active);

CREATE TABLE IF NOT EXISTS download_tasks (
    id TEXT PRIMARY KEY,
    batch_id TEXT NOT NULL,
    playlist_name TEXT NOT NULL,
    track_json TEXT NOT NULL,
    quality TEXT NOT NULL,
    status TEXT NOT NULL,
    status_detail TEXT,
    target_path TEXT,
    custom_dir TEXT,
    source_used TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    total_bytes INTEGER,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_tasks_batch ON download_tasks(batch_id);
CREATE INDEX IF NOT EXISTS idx_tasks_status ON download_tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_created ON download_tasks(created_at DESC);

CREATE TABLE IF NOT EXISTS schedule_tasks (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    platform TEXT NOT NULL,
    quality TEXT NOT NULL,
    cron TEXT NOT NULL,
    save_path TEXT,
    playlist_input TEXT,
    chart_name TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_run_at TEXT,
    next_run_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS schedule_runs (
    id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL,
    task_name TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    success INTEGER NOT NULL DEFAULT 0,
    message TEXT NOT NULL DEFAULT '',
    downloaded INTEGER NOT NULL DEFAULT 0,
    skipped INTEGER NOT NULL DEFAULT 0,
    failed INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (schedule_id) REFERENCES schedule_tasks(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_runs_schedule ON schedule_runs(schedule_id, started_at DESC);

CREATE TABLE IF NOT EXISTS lx_sources (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    version TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    homepage TEXT,
    kind TEXT NOT NULL DEFAULT 'repo',
    status TEXT NOT NULL DEFAULT 'unknown',
    supported_qualities TEXT NOT NULL DEFAULT '[]',
    script_path TEXT NOT NULL DEFAULT '',
    script_hash TEXT NOT NULL DEFAULT '',
    is_enabled INTEGER NOT NULL DEFAULT 1,
    last_tested_at TEXT,
    last_score REAL,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS lx_source_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id TEXT NOT NULL,
    version TEXT NOT NULL,
    script_path TEXT NOT NULL,
    script_hash TEXT NOT NULL,
    score REAL,
    passed INTEGER NOT NULL DEFAULT 0,
    is_current INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    tested_at TEXT,
    FOREIGN KEY (source_id) REFERENCES lx_sources(id) ON DELETE CASCADE,
    UNIQUE (source_id, script_hash)
);

CREATE INDEX IF NOT EXISTS idx_versions_source ON lx_source_versions(source_id, created_at DESC);

CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    level TEXT NOT NULL DEFAULT 'info',
    category TEXT NOT NULL DEFAULT 'general',
    message TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_events_created ON events(created_at DESC);
