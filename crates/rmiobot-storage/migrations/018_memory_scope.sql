-- 全局用户记忆（scope）：
--   personal_memories 增加显式 scope 列，取值为 'global' | 'session'。
--     global  = 以用户为主体、脱离原群仍成立的个人事实（称呼/偏好/过敏/职业/长期计划），
--               跟随 user_id 跨群可见；
--     session = 群内事件、约定、接梗、转述、聊天摘要，只在写入时的 chat_id 可见。
--
-- 检索口径仍是 scope_chat_id（0 = 全局哨兵，其余 = 该会话），scope 列只做显式记录与展示，
-- 因此本次迁移不会把任何历史 session 行提升为全局：旧行按 scope_chat_id 回填，
-- 缺省（NULL）在代码里一律视为 session。
ALTER TABLE personal_memories ADD COLUMN scope TEXT;

UPDATE personal_memories
SET scope = CASE WHEN scope_chat_id = 0 THEN 'global' ELSE 'session' END
WHERE scope IS NULL;

CREATE INDEX IF NOT EXISTS idx_personal_memories_scope
    ON personal_memories(user_id, scope, updated_at DESC);
