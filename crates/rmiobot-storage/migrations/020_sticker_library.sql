-- 表情包库（对标大肥鱼）：来源区分、偏好计数、24 小时不重发窗口。
-- 导入的贴纸与群里被动收集的贴纸共表（chat_stickers），用 source 区分。
ALTER TABLE chat_stickers ADD COLUMN source TEXT NOT NULL DEFAULT 'collected';
ALTER TABLE chat_stickers ADD COLUMN use_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat_stickers ADD COLUMN last_used_at TEXT;

CREATE INDEX IF NOT EXISTS idx_chat_stickers_source
    ON chat_stickers(chat_id, source);

-- 每次成功发送记录一行，用于「多久不重复」窗口过滤。
CREATE TABLE IF NOT EXISTS sticker_usage (
    chat_id INTEGER NOT NULL,
    file_id TEXT NOT NULL,
    sent_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_sticker_usage_chat_sent
    ON sticker_usage(chat_id, file_id, sent_at DESC);
