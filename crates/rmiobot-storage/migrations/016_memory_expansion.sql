-- 记忆扩充：
--   1) personal_memories 增加 tags / valid_from（细粒度事实的标签与生效时间）
--   2) user_profiles：按用户聚合的结构化画像 JSON
--   3) self_memories：机器人自身的长期笔记（只读，仅运维/开发者写入，模型无写入路径）

ALTER TABLE personal_memories ADD COLUMN tags TEXT;
ALTER TABLE personal_memories ADD COLUMN valid_from TEXT;

CREATE TABLE IF NOT EXISTS user_profiles (
    user_id INTEGER PRIMARY KEY,
    profile_json TEXT NOT NULL,
    source_chat_id INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS self_memories (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    memory_key TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_self_memories_kind
    ON self_memories(kind, updated_at DESC);
