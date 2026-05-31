# kmua-bot 借鉴落地路线图

> 参考 [kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2)，在保留喵喵 Bot 群管优势的前提下，补齐 AI 体验与群运营能力。

## 目标

| 已有优势（保持） | 待补齐（借鉴 kmua） |
|------------------|---------------------|
| 贝叶斯广告 + 训练闭环 | Follow-up 续聊（免 @） |
| AI tools / MCP 群管执法 | 对话历史压缩 |
| 多 Provider YAML 模型层 | 流式 UX（typing、长文分条） |
| 语音 STT/TTS | Per-chat 群配置面板 |
| 群图片 VL 审核 | 消息缓存 + 社交模块 |

**明确不做**（移植成本高、与定位无关）：waifu 系统、魔裁 meme、manyacg 全链路、好感度算法、Code self-awareness。

---

## Phase 1：AI 体验（优先）

**目标**：让用户感觉 bot「更自然、更跟手」，改动集中在 application 层。

| 项 | 文件 | 验收标准 |
|----|------|----------|
| 限流 middleware | `main.py`, `middleware/throttling.py` | `@flags.throttling_key("spin")` 生效，1s 内重复消息被丢弃 |
| Follow-up 续聊 | `trigger_policy.py`, `utils/follow_up_tracker.py`, `handlers/messages.py` | 群聊 bot 回复后 5min 内，同用户再发消息可续聊（无需 @） |
| 历史压缩 | `utils/history_compress.py`, `message_use_cases.py` | 超过 N 条时保留最近 8 条，旧对话合并为一条 summary system 消息 |
| Typing 保活 | `utils/typing_keepalive.py`, `stream_reply.py`, `message_use_cases.py` | 流式/工具调用期间持续 send_chat_action |
| 长文分条 | `stream_reply.py`, `config/performance.py` | 流式结果 >2000 字自动分多条发送 |

**配置项**（`config/performance.py` + `.env`）：

```
THROTTLE_SPIN_SEC=1.0
FOLLOW_UP_WINDOW_SEC=300
FOLLOW_UP_MAX_USER_TURNS=3
HISTORY_KEEP_RECENT=8
HISTORY_COMPRESS_ENABLED=1
STREAM_SPLIT_THRESHOLD=2000
TYPING_KEEPALIVE_INTERVAL_SEC=4.0
```

**预估工时**：1–2 天  
**状态**：✅ 已实现

---

## Phase 2：群配置与基础设施

**目标**：群主可自助开关功能，减少改 `.env` 重启。

| 项 | 文件 | 验收标准 |
|----|------|----------|
| `/config` Inline 面板 | `handlers/group_config.py`, `models/group_config.py` | 群主/TG 管理员可切换：AI 回复、贝叶斯、VL 审核、AI tools、服务消息删除 |
| Help 群聊自删 | `handlers/commands.py` | 群内 `/help` 120s 后自动删除 |
| 消息缓存 middleware | `middleware/message_cache.py` | 群消息写入 SQLite/内存，供词云与历史检索 |
| 配置热重载 | `config/reload.py`, `handlers/owner.py` | Owner `/reload` 重载非敏感配置 |

**依赖**：Phase 1 的 follow-up tracker 可复用于「AI 开关」判断。

**预估工时**：2–3 天  
**状态**：✅ 已实现

---

## Phase 3：群社交（按需）

| 项 | 说明 | 依赖 |
|----|------|------|
| 语录 `/q` `/qrand` | SQLite + Pillow 语录图 | Phase 2 消息缓存 |
| 词云 `/wordcloud` | 最近 200 条消息 | Phase 2 消息缓存 |
| Coins 基础 | 发消息随机得币，换系统角色/优先模型 | 新表 `user_coins` |
| Slash RP | `/摸 @人` 轻量互动 | 可选接 coins |

**预估工时**：3–5 天  
**状态**：✅ 已实现（语录图为文本版，未做 Pillow 图片）

---

## Phase 4：Agent 工具扩展

| 工具 | 说明 | 难度 |
|------|------|------|
| websearch | DuckDuckGo 搜索 | 中 |
| webfetch | 抓取网页正文（静态 httpx+trafilatura；可选远程 Crawl4AI API） | 中 |
| 群历史检索 | 基于 message cache | 低 |
| ask_user | 按钮/文字等待用户回答 | 中 |
| 定时消息 | APScheduler 持久化 | 中 |

注册方式：与现有 `moderation_tools.py` 并列，按模型 capability 条件启用。

**预估工时**：3–4 天  
**状态**：✅ 已实现（定时消息未做，见下方说明）

---

## 依赖关系

```
Phase 1（体验）
    ↓
Phase 2（群配置 + 消息缓存）
    ↓
Phase 3（社交）──────→ Phase 4（Agent 工具）
```

Phase 1 与 Phase 2 可部分并行；Phase 3/4 依赖 Phase 2 的消息缓存。

---

## 现有缺口（实施前记录）

- [x] `ThrottlingMiddleware` 未注册 → Phase 1 修复
- [ ] 图片生成 `pic_grade`/`pic_size` 遗留无入口 → 清理或实现（独立任务）
- [ ] 关键词命令文档有、handler 无 → 清理文档或实现（独立任务）
- [ ] Gemini 不支持 function calling 群管 → 文档说明或补适配
- [ ] FSM `MemoryStorage` 重启丢状态 → Phase 2 可选 Redis/SQLite

---

## 变更日志

| 日期 | 阶段 | 说明 |
|------|------|------|
| 2026-05-29 | Phase 1 | 限流、续聊、历史压缩、typing 保活、长文分条 |
| 2026-05-29 | Phase 2–4 | 群配置面板、消息缓存、热重载、语录/词云/coins、Agent 工具 |
| 2026-05-29 | 稳定性/体验 | ① LLM 硬超时（非流式整体超时、流式仅约束首 token、工具调用单独超时）；② 群管 `/prompt` 群人设覆盖（查看/设置/`reset` 恢复默认，仅群管理员可改）；③ 小模型续聊相关性「收紧器」（默认关闭，fail-open） |
| 2026-05-29 | 群管/菜单/可发现性 | ① `/ban` 增强：支持回复、`/ban <user_id>`、`/ban @username [原因]`（`get_chat` 解析失败给出可读提示而非崩溃），目标为机器人时通过 `guest_bot_bindings` 连带封禁背后真人，并在回复中列出实际封禁对象；权限/机器人非管理员/封禁群管均有中文报错。② `/menu` 内联键盘改为分组多列排版（emoji + 分区，callback_data 不变）。③ `功能列表` 与 `/help` 补全 Phase 2–4 命令（`/config` `/prompt` `/q` `/qrand` `/qlist` `/wordcloud` `/coins` `/buyrole` `/摸 /拍 /抱`）并按类别分组。审计：全部 Phase 1–4 路由/中间件/DB 初始化均已接好；coins 静默发放为产品取舍（已在帮助说明可获得途径）。 |
| 2026-05-29 | 群管/机器人管控 | 新增「群内机器人管控（anti-ad-bot）」：新机器人入群后启动 5 分钟宽限计时器（`ChatMemberUpdated`/`chat_member` 检测入群与提前放行），到期仍非群管理员则**永久禁言（移除全部发言权限，无 until_date）+ 群内 @提示管理员**（可 `/unmute` 解除）。自身机器人、已是管理员、白名单机器人永不禁言；权限不足时给出可读提示而非崩溃。新增命令 `/allowbot` `/unallowbot` `/listbots` `/unmute`（均仅群管理员），`/config` 面板新增「机器人管控」开关（默认开）。待检查项持久化到 `group_admin.db`（`bot_guard_pending`），白名单存 `bot_guard_whitelist`，重启时重新装载计时器/对已过期项立即评估。逻辑在 `services/group_admin/bot_guard.py`，handler 薄（`handlers/bot_guard.py`）。 |
| 2026-05-30 | Module B 网络工具 | 全量对齐 kmua web 工具栈：`webfetch`（静态抓取 + 可选 `AGENT_CRAWL_API_URL` 远程 Crawl4AI）、`WEBSEARCH_ENABLED`/`WEBFETCH_ENABLED` 全局开关、群内 `/config`「网络检索」per-chat 开关；未实现 t.me 专用抓取与本地 crawl4ai 依赖 |
| 2026-05-30 | 群聊 AI 执法对齐 | 统一群聊 AI 执法双路径：tools 模型走 function calling，非 tools 模型自动走 `@@MOD` 回退；`telegram_moderate` 扩展 `unmute`/`unban`/`target_user_id`，支持无引用消息按 user_id 执法；新增执法意图检测与条件性 `tool_choice`，提升 ban/mute/kick 指令命中率；更新群聊提示词与架构文档。 |

### 本次新增配置键（默认值）

| 配置键 | 默认 | 说明 |
|--------|------|------|
| `CHAT_TIMEOUT_SEC` | `45` | 非流式 `chat()` 整体硬超时（秒） |
| `STREAM_FIRST_TOKEN_TIMEOUT_SEC` | `20` | 流式仅约束等待「首个 token」的时长；首包到达后不限制整体时长，避免长答案被截断 |
| `CHAT_TOOLS_TIMEOUT_SEC` | `60` | function calling（群管/Agent 工具）调用的超时（更宽松） |
| `SMALL_MODEL_ID` | `""` | 续聊判断用的小模型；空=回退主模型（registry 默认模型） |
| `SMALL_MODEL_TIMEOUT_SEC` | `6` | 小模型相关性判断超时；超时 fail-open 返回相关 |
| `FOLLOW_UP_LLM_JUDGE` | `0`（关闭） | 是否启用「小模型续聊相关性收紧器」；关闭时零额外延迟、无模型调用 |
| `COINS_AWARD_COOLDOWN_SEC` | `300` | 同一用户（按群）两次「中奖」最小间隔；冷却内不再 roll/发放/通知，防刷屏 + 防通胀 |
| `COINS_NOTIFY` | `1`（开） | 中奖时是否发送轻量通知；`0` 关闭回到静默发放 |
| `COINS_NOTICE_AUTODELETE_SEC` | `20` | 中奖通知自删延迟（秒）；`0`=不自删 |
| `BOT_GUARD_ENABLED` | `1`（开） | 群内机器人管控全局开关；`0` 关闭全部群的自动禁言（per-group `/config` 可再细分） |
| `BOT_GUARD_GRACE_SEC` | `300` | 新机器人入群到「必须被设为管理员」的宽限期（秒）；超时仍非管理员且未加白名单则永久禁言 |
| `WEBSEARCH_ENABLED` | `1`（开） | 全局 websearch 开关 |
| `WEBFETCH_ENABLED` | `1`（开） | 全局 webfetch 开关 |
| `WEBFETCH_MAX_CHARS` | `32000` | 抓取正文最大字符数（kmua 默认 64k） |
| `WEBFETCH_TIMEOUT_SEC` | `20` | 静态 HTTP 抓取超时 |
| `WEBFETCH_STATIC_MIN_CHARS` | `200` | 静态正文过短时尝试 Crawl API |
| `AGENT_CRAWL_API_URL` | `""` | 可选远程 Crawl4AI API 根地址（POST `{url}/crawl`） |
| `AGENT_CRAWL_API_TOKEN` | `""` | Crawl API Bearer token |
| `AGENT_CRAWL_API_TIMEOUT` | `30` | Crawl API 请求超时（秒） |

超时统一抛出可读错误「模型响应超时，请重试或换模型」，由 `message_use_cases` 的 except 分支透传给用户；流式首 token 超时会清掉占位「思考中」消息再走统一错误回复。`/prompt` 仅在群聊生效（私聊提示改用 `/menu`），人设存储复用 `model_storage_ids` 的群键 `(chat_id, chat_id)`。续聊收紧器仅在规则判定可续聊（免 @ 窗口）后才调用，作为「收紧」而非「放宽」，且默认关闭。
