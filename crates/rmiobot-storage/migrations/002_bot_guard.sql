CREATE TABLE IF NOT EXISTS bot_guard_pending (
    chat_id INTEGER NOT NULL,
    bot_id INTEGER NOT NULL,
    username TEXT,
    join_time TEXT NOT NULL DEFAULT (datetime('now')),
    due_time REAL NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, bot_id)
);

CREATE INDEX IF NOT EXISTS idx_bot_guard_pending_status ON bot_guard_pending(status);

CREATE TABLE IF NOT EXISTS bot_guard_whitelist (
    chat_id INTEGER NOT NULL,
    bot_id INTEGER NOT NULL,
    username TEXT,
    added_by INTEGER,
    added_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, bot_id)
);
