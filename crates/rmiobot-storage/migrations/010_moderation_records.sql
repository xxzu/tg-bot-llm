-- 方案 A：Rust 原生持久化群管状态；旧 Python 数据仅通过幂等迁移导入。
CREATE TABLE IF NOT EXISTS ignored_users (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    ignored_by INTEGER NOT NULL DEFAULT 0,
    ignored_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, user_id)
);

CREATE TABLE IF NOT EXISTS moderation_bans (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    banned_by INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT 'manual',
    banned_at TEXT NOT NULL DEFAULT (datetime('now')),
    unbanned_at TEXT,
    PRIMARY KEY (chat_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_moderation_bans_active
    ON moderation_bans(chat_id, unbanned_at, banned_at DESC);
CREATE INDEX IF NOT EXISTS idx_violations_chat_created
    ON violations(chat_id, created_at DESC);

ALTER TABLE violations ADD COLUMN legacy_id INTEGER;
CREATE UNIQUE INDEX IF NOT EXISTS idx_violations_legacy_id
    ON violations(legacy_id) WHERE legacy_id IS NOT NULL;
