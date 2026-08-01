-- RAG 真源与 FTS5 关键词索引；向量虚表由运行时按配置维度创建。
CREATE TABLE IF NOT EXISTS rag_chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    message_text TEXT NOT NULL,
    source_type TEXT NOT NULL DEFAULT 'message',
    embedding BLOB,
    embedding_model TEXT NOT NULL DEFAULT '',
    embedding_status TEXT NOT NULL DEFAULT 'pending',
    embedding_error TEXT NOT NULL DEFAULT '',
    embedding_attempts INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE(chat_id, message_id)
);

CREATE INDEX IF NOT EXISTS idx_rag_chunks_chat_message
ON rag_chunks(chat_id, message_id DESC);

CREATE INDEX IF NOT EXISTS idx_rag_chunks_embedding_status
ON rag_chunks(embedding_status, id);

CREATE TABLE IF NOT EXISTS rag_index_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS rag_chunks_fts USING fts5(
    message_text,
    content='rag_chunks',
    content_rowid='id',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS rag_chunks_ai AFTER INSERT ON rag_chunks BEGIN
    INSERT INTO rag_chunks_fts(rowid, message_text)
    VALUES (new.id, new.message_text);
END;

CREATE TRIGGER IF NOT EXISTS rag_chunks_ad AFTER DELETE ON rag_chunks BEGIN
    INSERT INTO rag_chunks_fts(rag_chunks_fts, rowid, message_text)
    VALUES ('delete', old.id, old.message_text);
END;

CREATE TRIGGER IF NOT EXISTS rag_chunks_au AFTER UPDATE OF message_text ON rag_chunks BEGIN
    INSERT INTO rag_chunks_fts(rag_chunks_fts, rowid, message_text)
    VALUES ('delete', old.id, old.message_text);
    INSERT INTO rag_chunks_fts(rowid, message_text)
    VALUES (new.id, new.message_text);
END;

INSERT INTO rag_chunks_fts(rowid, message_text)
SELECT id, message_text FROM rag_chunks
WHERE id NOT IN (SELECT rowid FROM rag_chunks_fts);
