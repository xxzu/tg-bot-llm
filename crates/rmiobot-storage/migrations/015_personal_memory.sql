-- 无感个性化记忆。scope_chat_id=0 表示跨群用户卡；其他值只在对应 chat 内可见。
CREATE TABLE IF NOT EXISTS personal_memories (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL,
    scope_chat_id INTEGER NOT NULL DEFAULT 0,
    memory_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    confidence REAL NOT NULL,
    source_chat_id INTEGER NOT NULL,
    source_message_id INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    last_used_at TEXT,
    UNIQUE(user_id, scope_chat_id, memory_key)
);

CREATE INDEX IF NOT EXISTS idx_personal_memories_recall
    ON personal_memories(user_id, scope_chat_id, confidence DESC, updated_at DESC);

CREATE TABLE IF NOT EXISTS personal_memory_review_state (
    user_id INTEGER NOT NULL,
    chat_id INTEGER NOT NULL,
    turns_since_review INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (user_id, chat_id)
);
