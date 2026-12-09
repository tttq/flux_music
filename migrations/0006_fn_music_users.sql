-- 飞牛音乐兼容层：除配置文件里的管理员外，支持新增普通用户。
-- 官方客户端可能提交明文或 SHA-256 密码，校验时两种都接受。
-- 密码只用于本机账号校验，不参与飞牛账号 OAuth。

CREATE TABLE IF NOT EXISTS fn_music_users
(
    guid              TEXT PRIMARY KEY,
    name              TEXT NOT NULL COLLATE NOCASE UNIQUE,
    password          TEXT NOT NULL DEFAULT '',
    role              TEXT NOT NULL DEFAULT 'member',
    trim_nas_user_id  TEXT,
    trim_nas_username TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_fn_music_users_name ON fn_music_users (name);
CREATE INDEX IF NOT EXISTS idx_fn_music_users_nas_user ON fn_music_users (trim_nas_user_id);
CREATE INDEX IF NOT EXISTS idx_fn_music_users_nas_name ON fn_music_users (trim_nas_username);
