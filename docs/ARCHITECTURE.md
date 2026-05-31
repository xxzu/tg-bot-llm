# Gemini Telegram Bot — 架构说明

面向维护者的快速 onboarding 文档（非设计论文）。

## 分层概览

```
Telegram Update
      │
      ▼
handlers/          ← aiogram Router：解析命令/回调，权限检查，回复用户
      │
      ▼
services/          ← 业务逻辑：群管、LLM、coins、web_fetch 等
      │
      ├── application/   ← 用例编排（如 message_use_cases）
      │
      ▼
models/ + middleware/ + utils/
      │
      ▼
data/*.db          ← SQLite（aiosqlite；用户表另有 Peewee 遗留路径）
```

**原则**

- Handler 应薄：权限 + 参数解析 + 调用 service + 格式化回复。
- 群管 Telegram API（封禁/禁言/删消息）在 `services/group_admin/enforcement.py`。
- Spam 警告计数与升级在 `services/group_admin/spam_handler.py`。
- `services/group_admin/manager.py` 的 `GroupAdmin` 通过 mixin 组合上述能力，对外仍导出 `group_admin` 单例。

## 目录职责

| 路径 | 职责 |
|------|------|
| `handlers/` | 命令与消息路由 |
| `services/group_admin/` | 群管核心（贝叶斯 spam、封禁、bot_guard） |
| `services/llm/` | 模型调用与流式回复 |
| `services/db_init.py` | 启动时统一 `init_all_databases()` |
| `models/` | 用户数据、群配置（aiosqlite） |
| `middleware/` | 节流、消息缓存 |
| `utils/` | 跨 handler/service 的小工具 |
| `config/` | 环境变量、文案、性能开关 |

## 共享工具（Phase 1 新增）

| 模块 | 用途 |
|------|------|
| `utils/telegram_admin.py` | 目标用户解析、管理员/机器人权限检查 |
| `utils/command_parse.py` | `/cmd` 参数拆分、回复目标提取 |
| `utils/auto_delete.py` | 发送消息后 N 秒自删（help、喵币通知等） |

## 数据库文件（`data/`）

| 文件 | 初始化函数 | 内容 |
|------|------------|------|
| `users_data.db` | `models.database.init_db` | 用户会话/偏好 |
| `group_admin.db` | `group_admin.init_db` + `bot_guard.init` | 违规、封禁、警告、忽略、bot 白名单 |
| `group_config`（同上库） | `init_group_config_db` | 每群功能开关 |
| `message_cache.db` | `init_message_cache_db` | 近期消息缓存 |
| `quotes.db` | `init_quotes_db` | 群语录 |
| `coins.db` | `init_coins_db` | 喵币余额 |
| `bayes_spam.db` | bayes 模块懒加载 | 贝叶斯 spam 模型 |

启动入口 `main.py` 只调用 `await init_all_databases()`，不再散落 6+ 行 init。

## Middleware 顺序（`main.py` → `start_bot`）

1. `ThrottlingMiddleware` — 消息节流
2. `MessageCacheMiddleware` — 写入近期消息缓存

## Router 注册顺序（`handlers/__init__.py`）

顺序影响匹配优先级（先注册先匹配）：

1. `commands` — /start /help
2. `owner` — 主人命令
3. `group_config` — 群设置
4. `quote` / `wordcloud` / `coins` / `slash`
5. `service_messages` — 服务消息自删
6. `bot_guard` — 机器人入群管控
7. `agent_callbacks`
8. `callbacks` — 内联按钮
9. `admin` — 群管命令（/ban /mute …）
10. **`messages`** — 放最后，通用 AI 回复与 spam 检测

## 群管模块内部（Phase 2）

```
group_admin (GroupAdmin)
├── EnforcementMixin   → ban/kick/mute/delete
├── WarningsMixin    → warn_user（MAX(warning_count)+1）
├── SpamHandlerMixin → warn_user 升级、handle_bayes_spam
├── IgnoreListMixin  → is_ignored / ignore_user / unignore / list
├── StatsMixin       → get_violation_stats
├── ImageChecksMixin → should_check_image / record_image_sent / 视觉违规
├── guest_bot_bindings → 访客机器人 ↔ 真人映射
├── bot_guard          → 新机器人入群计时禁言
├── bayes_spam/        → 分类器与训练
└── image_moderation   → 视觉审核入口（handler 层调用）
```

Handler 群管命令（`handlers/admin.py`）统一使用：

- `require_group_admin` / `require_bot_admin` / `ensure_group_admin_db`
- `split_command` / `trailing_reason` / `resolve_user_target` / `format_target_label`

导入约定：`from services.group_admin import group_admin`（保持不变）。

## 添加新功能指南

### 新命令

1. 在 `handlers/` 新建或扩展 router。
2. 在 `handlers/__init__.py` 注册（注意与 `messages` 的先后顺序）。
3. 业务逻辑放 `services/`，需要持久化则新增 `init_*_db` 并注册到 `services/db_init.py`。

### 新群管动作

1. Telegram API 调用 → `enforcement.py` 或新 mixin 方法。
2. 计数/升级逻辑 → `spam_handler.py`。
3. Handler 只用 `utils/telegram_admin` 做目标解析与权限检查。

### 新环境开关

`config/performance.py` 或专用 config 模块；热重载见 `config/reload.py`。

## 测试与运行

```bash
cd gemini_tg_bot
uv run pytest tests/ -q
# 或 uv run python -m pytest tests/ -q
uv run python -c "import main"
./manage.sh restart
```

## 已知技术债（Phase 3+）

- Peewee 与 aiosqlite 并存（用户表路径）
- `manager.py` 仍可拆：封禁列表查询、贝叶斯训练封装
- `handlers/group_config.py`、`handlers/bot_guard.py` 内仍有少量 inline `is_admin` 检查
- 贝叶斯/LLM 层未动；阈值与 prompt 保持原样

## 群聊 AI 执法链路（Phase 3）

优先路径是 function calling；非 tools 模型自动回退 `@@MOD` 文本协议：

```mermaid
flowchart TD
  groupMsg[GroupMessage] --> trigger{触发条件满足}
  trigger --> modelTools{model supports tools}
  modelTools -->|yes| fcPath[chat_with_agent_tools]
  fcPath --> modTool[telegram_moderate]
  modTool --> tgModeration[execute_moderation]
  modelTools -->|no| legacyPath[legacy context + @@MOD 指引]
  legacyPath --> modTagParse[parse_and_strip_mod_tags]
  modTagParse --> tgModeration
```

当前 `telegram_moderate` 已支持动作：`mute`/`unmute`/`ban`/`unban`/`kick`/`warn`/`del`，并支持在无引用消息时通过 `target_user_id` 指定处置对象。

### 群聊 AI 执法验收清单

1. tools 模型（NVIDIA/OpenRouter）下，群管回复目标消息并要求「封禁/禁言/踢出」时，实际调用 `telegram_moderate` 并执行成功。
2. 无引用消息但提供 `user_id` 时，模型可传 `target_user_id` 完成处置。
3. `unmute`/`unban` 在 tools 与 `@@MOD` 回退路径都可执行。
4. 非 tools 模型（如 Gemini）群聊中可输出 `@@MOD` 标签并被 `parse_and_strip_mod_tags` 解析执行。
5. 非群管普通成员无法对正常消息执行执法（仅保留 spam 自动处置例外）。
