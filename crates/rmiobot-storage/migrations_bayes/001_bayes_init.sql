CREATE TABLE IF NOT EXISTS bayes_classifier_state (
    scope TEXT PRIMARY KEY NOT NULL,
    spam_counts TEXT NOT NULL DEFAULT '{}',
    ham_counts TEXT NOT NULL DEFAULT '{}',
    total_spam_words INTEGER NOT NULL DEFAULT 0,
    total_ham_words INTEGER NOT NULL DEFAULT 0,
    total_spam_messages INTEGER NOT NULL DEFAULT 0,
    total_ham_messages INTEGER NOT NULL DEFAULT 0,
    vocabulary_size INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS bayes_trained_samples (
    content_hash TEXT NOT NULL,
    scope TEXT NOT NULL,
    training_target TEXT NOT NULL DEFAULT 'message_content',
    message_text TEXT NOT NULL,
    label TEXT NOT NULL,
    chat_id INTEGER,
    user_id INTEGER,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (content_hash, scope, training_target)
);
