ALTER TABLE chat_stickers ADD COLUMN embedding BLOB;
ALTER TABLE chat_stickers ADD COLUMN embedding_model TEXT NOT NULL DEFAULT '';
ALTER TABLE chat_stickers ADD COLUMN embedding_dimension INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat_stickers ADD COLUMN embedding_status TEXT NOT NULL DEFAULT 'pending';
ALTER TABLE chat_stickers ADD COLUMN embedding_error TEXT NOT NULL DEFAULT '';
ALTER TABLE chat_stickers ADD COLUMN embedding_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat_stickers ADD COLUMN embedding_updated_at TEXT;

CREATE INDEX IF NOT EXISTS idx_chat_stickers_semantic_ready
    ON chat_stickers(chat_id, embedding_status, embedding_model, embedding_dimension);
