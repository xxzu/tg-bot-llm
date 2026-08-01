CREATE TABLE IF NOT EXISTS bayes_spam_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL,
    message_id INTEGER,
    user_id INTEGER,
    username TEXT NOT NULL DEFAULT '',
    message_text TEXT NOT NULL,
    p_spam REAL NOT NULL DEFAULT 1.0,
    label TEXT NOT NULL DEFAULT 'maybe_spam',
    source TEXT NOT NULL DEFAULT 'auto',
    action_taken TEXT NOT NULL DEFAULT '',
    legacy_id INTEGER,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_bayes_spam_log_chat
    ON bayes_spam_log(chat_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_bayes_spam_log_user
    ON bayes_spam_log(chat_id, user_id, created_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_bayes_spam_log_legacy_id
    ON bayes_spam_log(legacy_id) WHERE legacy_id IS NOT NULL;
