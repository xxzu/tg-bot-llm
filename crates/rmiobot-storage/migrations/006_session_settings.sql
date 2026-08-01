CREATE TABLE IF NOT EXISTS session_settings (
    chat_id INTEGER PRIMARY KEY NOT NULL,
    selected_model TEXT,
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
