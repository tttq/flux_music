-- 飞牛音乐兼容层：登录会话、收藏曲目与播放历史。
-- 官方客户端（手机 App / 桌面端）用 `music-token` Cookie 携带会话，
-- 这里用同样的令牌形态落库，重启后手机端不需要重新登录。

CREATE TABLE IF NOT EXISTS fn_music_sessions
(
    token       TEXT PRIMARY KEY,
    user_guid   TEXT    NOT NULL,
    user_name   TEXT    NOT NULL,
    role        TEXT    NOT NULL DEFAULT 'member',
    device_id   TEXT    NOT NULL DEFAULT '',
    source      TEXT    NOT NULL DEFAULT 'local',
    created_at  TEXT    NOT NULL,
    expires_at  TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_fn_music_sessions_user ON fn_music_sessions (user_guid);
CREATE INDEX IF NOT EXISTS idx_fn_music_sessions_expiry ON fn_music_sessions (expires_at);

CREATE TABLE IF NOT EXISTS fn_music_favorites
(
    user_guid   TEXT NOT NULL,
    track_guid  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    PRIMARY KEY (user_guid, track_guid)
);

CREATE TABLE IF NOT EXISTS fn_music_play_history
(
    user_guid   TEXT    NOT NULL,
    track_guid  TEXT    NOT NULL,
    play_count  INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    PRIMARY KEY (user_guid, track_guid)
);

CREATE INDEX IF NOT EXISTS idx_fn_music_history_updated
    ON fn_music_play_history (user_guid, updated_at DESC);
