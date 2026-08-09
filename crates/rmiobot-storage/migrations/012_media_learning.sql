CREATE TABLE IF NOT EXISTS group_user_media_state (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    first_photo_seen_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, user_id)
);

CREATE TABLE IF NOT EXISTS chat_stickers (
    chat_id INTEGER NOT NULL,
    file_unique_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    emoji TEXT,
    set_name TEXT,
    description TEXT,
    last_seen_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, file_unique_id)
);

CREATE INDEX IF NOT EXISTS idx_chat_stickers_recent
    ON chat_stickers(chat_id, last_seen_at DESC);
