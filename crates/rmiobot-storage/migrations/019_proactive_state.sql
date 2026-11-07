-- 主动搭话（proactive messaging）状态表。
-- 每个群一行：上次开口时间、当天已开口次数、当天日期（用于跨天归零）。
-- 只记状态，不参与会话历史：主动消息刻意不写入 conversation_messages，
-- 机器人不会因为自己说过的话而再次被触发。

CREATE TABLE IF NOT EXISTS proactive_state (
    chat_id      INTEGER PRIMARY KEY,
    last_sent_at TEXT,
    sent_today   INTEGER NOT NULL DEFAULT 0,
    today_date   TEXT,
    updated_at   TEXT NOT NULL DEFAULT (datetime('now'))
);
