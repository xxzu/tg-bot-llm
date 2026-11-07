-- 接梗系统（cue）：群友教「听到 A 就接 B」，命中时注入 prompt。
-- 只在当前会话生效（chat_id 隔离），默认一年后过期。

CREATE TABLE IF NOT EXISTS cues (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id      INTEGER NOT NULL,
    trigger_text TEXT    NOT NULL,          -- 触发语（"下雨了"）
    reply_text   TEXT    NOT NULL,          -- 约定的接法（"带伞了吗猪"）
    created_by   INTEGER NOT NULL DEFAULT 0, -- 谁教的
    created_at   TEXT    NOT NULL DEFAULT (datetime('now')),
    expires_at   TEXT    NOT NULL,          -- 默认 now + 1 年
    hit_count    INTEGER NOT NULL DEFAULT 0,
    last_hit_at  TEXT
);

CREATE INDEX IF NOT EXISTS idx_cues_chat ON cues(chat_id, id);
