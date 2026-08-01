CREATE TABLE IF NOT EXISTS group_settings (
    chat_id INTEGER PRIMARY KEY NOT NULL,
    ai_reply INTEGER NOT NULL DEFAULT 1,
    bayes_enabled INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS user_warnings (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    warning_count INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (chat_id, user_id)
);

CREATE TABLE IF NOT EXISTS violations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    username TEXT,
    message_text TEXT,
    violation_type TEXT NOT NULL,
    action_taken TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_violations_chat_user ON violations(chat_id, user_id);
