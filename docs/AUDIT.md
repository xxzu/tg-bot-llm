# RmioBot 文档与实现审计报告

**审计日期**：2026-06-03（第三轮：生产路径验收）
**对照源**：

- [kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2)
- `/root/tg_bot/gemini_tg_bot`（`chat_pipeline`、贝叶斯 spam 等行为 ground truth）

---

## 1. 生产清单验收

| # | 项 | 状态 | 说明 |
|---|-----|------|------|
| 1 | teloxide + token | ✅ | `rmiobot-bin`，`AppConfig::validate()` |
| 2 | 四阶段 pipeline + 真实 LLM | ✅ | `LlmDispatcher` + wiremock 单测 |
| 3 | spam 执法 | ✅ | 删帖/警告/踢/封，`ban_threshold` + `escalate_action` |
| 4 | sqlx 持久化 | ✅ | `group_settings`、`user_warnings`、`bayes_spam.db` |
| 5 | `/config`、`/markspam`/`/markham` | ✅ | inline 面板 + 训练入库 |
| 6 | simple_reply / follow-up / output_policy | ✅ | 生产 handler 接线 |
| 7 | `cargo test` + `clippy -D warnings` | ✅ | 见 §5 |
| 8 | README runbook | ✅ | 部署、env、BotFather |
| 9 | LLM 降级 + per-chat bayes | ✅ | explicit→simple_reply；`bayes_enabled` 群级 |

---

## 2. Crate 摘要

| Crate | 职责 | 测试 |
|-------|------|------|
| `rmiobot-spam` | 朴素贝叶斯 + 规则 | 18 |
| `rmiobot-pipeline` | 四阶段 + spam 策略 | 45 |
| `rmiobot-storage` | 群配置 + bayes DB + 警告 | 5 |
| `rmiobot-agent` | OpenAI HTTP + dispatcher | 3 |
| `rmiobot-config` | figment 配置 + validate | 2 |
| `rmiobot-core` | 领域类型 | — |
| `rmiobot-bin` | teloxide 组装 | — |

---

## 3. 行为对齐（gemini chat_pipeline）

| 阶段 | gemini | RmioBot | 对齐 |
|------|--------|---------|------|
| pre_gate | bayes + 群开关 | `pre_gate` + 群 `bayes_enabled` | ✅ |
| spam 处置 | `handle_bayes_spam` | `bin/spam.rs` + `decide_spam_enforcement` | ✅ 子集 |
| trigger | `classify_trigger` | 同 | ✅ |
| dispatch | LLM invoker | `OpenAiClient` | ✅ 单轮 |
| present | multi + delay | `present_plan` + `send_pipeline_reply` | ✅ 非流式 edit |
| follow-up judge | fail-open | `FailOpenJudge` | ✅ |
| simple_reply | AI 关 + explicit | `process_with_group_flags` | ✅ |

**与 kmua 差异（保留）**：双 handler vs 四阶段；续聊 judge fail-closed vs fail-open；message_id 邻近默认 3。

---

## 4. 配置键

| TOML / env | 默认 | gemini |
|------------|------|--------|
| `bayes_spam.enabled` | true | `BAYES_SPAM_ENABLED` |
| `bayes_spam.ban_threshold` | 3 | `SPAM_BAN_THRESHOLD` |
| `bayes_spam.escalate_action` | kick | `SPAM_ESCALATE_ACTION` |
| `bayes_database_url` | `data/bayes_spam.db` | 独立 bayes DB |
| 群 `bayes_enabled` / `ai_reply` | true | `group_config` |

---

## 5. 测试与构建（2026-06-07 第四轮）

```bash
cargo build --workspace                              # 通过
cargo test --workspace                               # 142 passed（含 golden 8）
cargo clippy --workspace --all-targets -- -D warnings # 通过
cargo test  -p rmiobot-ml --features candle-judge    # 8 passed
```

分布：`agent` 24 + `bin` 8 + `pipeline` 57 + `pipeline(golden)` 8 + `pipeline(integration)` 5
+ `spam` 18 + `storage` 14 + `ml` 6 + `config` 2 = **142**。`candle-judge` 特性额外 +2。

> 测试不依赖 `BOT_TOKEN`；LLM/网络全部 wiremock mock；candle 走文件探测 mock，不下载模型。

**分词**：Rust 中文按单字；与 Python+jieba 不同，种子训练仍可命中典型广告短语。

---

## 6. 第四轮交付（2026-06-07）：四能力 + P0 + P1 子集

### 6.1 四项延期能力 → 已落地

| 能力 | 状态 | 实现要点 | 测试 |
|------|------|----------|------|
| **bot_guard** | ✅ MVP+ | `ChatMemberUpdated` 监听 + pending/whitelist 表 + 宽限计时 + 启动 rearm；`/allowbot` `/unallowbot` `/listbots`；`/config` 加管控开关 | storage/pipeline/bin 多测 |
| **流式回复** | ✅ MVP+ | `OpenAiClient::chat_stream` 真 SSE（`bytes_stream` 增量 + `SseDecoder` 纯解码器）；dispatcher streaming 优先、失败回退非流式；present 增量 edit + 群 multi 回退 | SSE 解码/流式 7 测 |
| **Agent 工具循环** | ✅ MVP+ | `run_tool_loop` 多轮；真实工具 `webfetch`(reqwest) + `telegram_moderate` + `ping`，`websearch`/`search_group_history` 占位；按配置注册 | tools/loop 多测（wiremock） |
| **candle judge** | ✅ 骨架 | feature `candle-judge`；模型文件探测；`spawn_blocking`+超时+fail-open；默认缺模型回退 Heuristic/FailOpen | 默认 6 / 特性 8 测 |

### 6.2 P0 生产对等 → 已落地

| 项 | 状态 | 实现 | 测试 |
|----|------|------|------|
| 多轮会话历史 | ✅ | `conversation_messages` 表 + `ConversationStore`；`HistoryProvider` trait 注入 dispatcher；system+history+user 拼接 | storage 4 + dispatcher 注入测 |
| 短期记忆 | ✅ | `short_term_memory_rounds` 默认 5 轮；请求注入严格限制为 10 条并叠加字符预算；`prune` 防 DB 膨胀 | output_guard/history 测试 |
| golden 回归 | ✅ | `tests/golden_p0.rs` 等价导出 gemini `test_chat_pipeline_p0.py` | 8 测 |

### 6.3 P1 子集 → 已落地

| 项 | 状态 | 说明 |
|----|------|------|
| 群管命令 | ✅ | `/del /warn /ban /kick /mute /unmute`（管理员门禁 + 时长解析 `parse_mute_duration`） |
| throttle 节流 | ✅ | `ChatThrottle` 群级最小间隔，命中则本条降级关 AI（不影响 spam） |
| owner `/reload` | ✅ 子集 | 校验式重载（load+validate 回报）；运行时热替换待后续 |
| `/config` 扩展 | ✅ | 新增 bot_guard 开关项 |
| 工具扩展全集 | ⏳ 部分 | websearch/group_history 为占位后端；moderate 产出意图字符串，bin 侧消费待接 |

### 6.4 仍推迟（诚实差距）

| 项 | 原因 |
|----|------|
| 真实 candle 量化推理 | 避免默认构建引入巨型依赖/下载权重；替换 `score_blocking` 即可 |
| present 端 token 级实时 edit | 当前 dispatcher 消费完整流，present 做节流式增量 edit（非逐 token） |
| websearch/group_history 真实后端 | 需搜索 API key / message_cache 检索 |
| guest_bot / waifu / affection / powermem / manyacg / code_* | 按 roadmap 范围外 |

---

## 7. 特性矩阵

| 能力 | gemini | RmioBot |
|------|--------|---------|
| 四阶段 pipeline | ✅ | ✅ |
| 贝叶斯检测 + 执法 | ✅ | ✅ |
| 贝叶斯训练命令 | ✅ | ✅ `/markspam` `/markham` |
| 群配置面板 | ✅ | ✅ `/config` |
| bot_guard | ✅ | ❌ 推迟 |
| LLM 工具 / 流式 | ✅ | ⏳ 单轮 HTTP |

---

## 8. 变更文件（第三轮）

- `crates/rmiobot-storage/**` — migrations、群配置、bayes 持久化
- `crates/rmiobot-agent/**` — HTTP client、dispatcher、wiremock
- `crates/rmiobot-bin/**` — 消息/spam/config 命令、多段 present
- `crates/rmiobot-pipeline` — `spam_enforcement`、`process_with_group_flags`
- `README.md`、`docs/AUDIT.md`
