# RmioBot 实施路线图

> 增量开发计划。每阶段应可独立验收、可部署（即使功能_subset）。

**参考基线**：

- 架构：[kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2)（插件、followup、runner）
- 行为 ground truth：`../gemini_tg_bot` + [KMUA_INSPIRED_ROADMAP](../../gemini_tg_bot/docs/KMUA_INSPIRED_ROADMAP.md)
- 文档审计：[AUDIT.md](./AUDIT.md)

---

## 总览

```mermaid
gantt
    title RmioBot 路线图（示意）
    dateFormat YYYY-MM
    section 基础
    Phase 0 脚手架           :p0, 2026-06, 2w
    Phase 1 对话 MVP         :p1, after p0, 3w
    section 体验
    Phase 2 群配置+存储      :p2, after p1, 3w
    Phase 3 ML judge         :p3, after p2, 2w
    section 扩展
    Phase 4 Agent 工具       :p4, after p3, 4w
    Phase 5 群管+社交        :p5, after p4, 6w
    Phase 6 优化+可选 ML     :p6, after p5, 4w
```

---

## Phase 0：脚手架（2 周）

**目标**：可编译 workspace、空 bot 跑通、CI 骨架。

| 任务 | 产出 |
|------|------|
| 创建 crates 骨架 | `rmiobot-{bin,core,config,telegram}` |
| teloxide echo bot | 收到 /start 回复 |
| 配置加载 | `settings.toml` + env |
| tracing 日志 | 结构化输出 |
| sqlx + 空 migration | DB 连接 ping |
| 文档 | 本仓库 docs 维护 |

**验收**：`cargo run -p rmiobot-bin` 本地 polling；`cargo test` 通过。

**不做**：Agent、candle、插件。

---

## Phase 1：对话 MVP（3 周）

**目标**：群聊 @bot AI 回复，对齐 gemini Phase 1 核心。

| 任务 | crate | 参考 |
|------|-------|------|
| `IncomingChatContext` + trigger | pipeline | `trigger_policy.py` |
| pre_gate + 贝叶斯检测 | pipeline + rmiobot-spam | `bayes_spam/*`、`chat_pipeline._ensure_group_gate` |
| LLM HTTP client（OpenAI 兼容） | agent | `llm/invoker.py` |
| 非流式 chat | agent | |
| present：typing + 单条回复 | pipeline | |
| Follow-up 规则（无 judge） | pipeline | `follow_up_tracker.py` |
| BotLastReply 内存 cache | core | moka TTL |
| simple_reply 插件 | plugins | |

**验收**：

- 群聊 @bot 得到 API 回复
- 回复后 5min 内同用户续聊免 @
- explicit 关闭 AI 时 simple_reply

**配置键**：`performance.follow_up_*`, `bot_nickname`

---

## Phase 2：群配置与存储（3 周）

**目标**：持久化、群面板、消息缓存。

| 任务 | 说明 |
|------|------|
| user_data / chat_data 表 | 对齐 spec schema |
| `/config` inline 面板 | ai_reply、回复其他机器人等开关 |
| MessageCache middleware | 供词云/检索 |
| 流式回复 + 长文分条 | stream_split_threshold |
| multi-segment output | output_policy |
| 历史压缩 | history_compress |
| Owner `/reload` | 热重载 performance |
| Throttle middleware | 1s spin |

**验收**：群主关闭 AI 后行为正确；流式 >2000 字分条；reload 生效。

**与 Python 对齐**：gemini Phase 1–2 ✅ 项。

---

## Phase 3：candle Follow-up Judge（2 周）

**目标**：本地 judge 替代/补充 API small model。

| 任务 | 说明 |
|------|------|
| `rmiobot-ml` crate | Feature flags |
| 加载 Q4 Phi-3 / Qwen2.5-0.5B | safetensors |
| `FollowUpJudge` trait | fail-open |
| pipeline 集成 | `FOLLOW_UP_LLM_JUDGE` |
| Remote fallback | API judge 当 ml.disabled |
| bench 脚本 | p95 延迟记录 |

**验收**：

- 明显无关续聊被过滤
- 超时 6s 仍回复
- CPU 2GB 机器可运行

详见 [candle-integration.md](./candle-integration.md)。

---

## Phase 4：Agent 工具（4 周）

**目标**：自研 Agent runner + 核心工具。

| 任务 | 说明 |
|------|------|
| `run_agent` 流式循环 | 对标 kmua runner |
| Tool registry + JSON schema | |
| websearch / webfetch | gemini 对齐 |
| search_group_history | 依赖 message_cache |
| chat_with_tools 超时 | 60s |
| 错误 UX | 400 清历史按钮 |
| Provider registry YAML | llm_models.yaml |

**验收**：群内「搜一下 XXX」触发 websearch；工具失败不 panic。

---

## Phase 5：群管与社交（6 周，可拆分）

**目标**：对齐 gemini 群管优势 + kmua 社交 subset。

### 5A 群管（优先）

| 任务 | 参考 |
|------|------|
| enforcement mixin 移植 | ban/mute/kick |
| 贝叶斯 spam | Python 训练数据导出/import |
| telegram_moderate tool | function calling |
| bot_guard | 宽限+持久化 |
| /ban 增强 | guest_bot_bindings |

### 5B 社交（按需）

| 任务 | 优先级 |
|------|--------|
| quote / wordcloud | P2 |
| coins / slash RP | P3 |

**验收**：spam 升级链；bot 入群 5min 未 admin 禁言。

---

## Phase 6：优化与可选 ML（4 周）

| 任务 | 说明 |
|------|------|
| ✅ 群历史混合检索 | 远程 embeddings + FTS5 + sqlite-vec 回退 + TurboVec 主索引 |
| ✅ Sticker 学习/理解/发送 | 当前聊天隔离的元数据与视觉描述检索；embedding 后续增强 |
| Embeddings + sticker 向量检索 | 复用 `EmbeddingModel` 与向量存储 |
| Webhook 部署 | teloxide axum |
| PostgreSQL 支持 | 高并发 |
| Health / metrics | kmua health |
| Docker GPU 镜像 | optional CUDA |
| 性能 profiling | tokio-console |

**可选**：本地 3B LLM 实验（**非生产默认**）。

---

## 与 Python bot 并行策略

| 阶段 | Python gemini_tg_bot | RmioBot |
|------|---------------------|---------|
| 0–2 | 生产主 bot | 开发/内测 |
| 3–4 | 生产 | 灰度单群 |
| 5+ | 逐步下线或分工 | 全量 |

**数据迁移**：Phase 2 结束后编写 `scripts/import_sqlite.py` → Rust DB（一次性）。

---

## 风险登记

| 风险 | 影响 | 缓解 |
|------|------|------|
| Agent runner 复杂度 | 延期 | 先非流式 + 少工具 |
| candle judge 中文效果差 | 误杀/误放 | A/B API judge；调 prompt |
| 贝叶斯 Rust 重写 | Phase 5 膨胀 | 暂 HTTP 调 Python 微服务 |
| teloxide 大版本升级 | API  break | pin 版本 + 集成测试 |
| kmua AGPL 误复制 | 法律 | 代码 review checklist |

---

## 进度跟踪

| 阶段 | 状态 | 完成日 |
|------|------|--------|
| Phase 0 | ✅ 脚手架 | 2026-06-03 |
| Phase 1 | ✅ 对话 MVP | 2026-06-03 |
| Phase 2 | ✅ 存储+LLM+执法（子集） | 2026-06-03 |
| Phase 3 | ⬜ candle judge | |
| Phase 4 | ⬜ Agent 工具 | |
| Phase 5 | ⬜ 群管 bot_guard 等 | |
| Phase 6 | ⬜ 优化 | |

---

## 下一步行动（Immediate）

1. bot_guard + `ChatMemberUpdated`（Phase 5A）
2. LLM 流式 edit / Agent 工具循环（Phase 4）
3. Golden fixtures：`gemini_tg_bot/tests/test_chat_pipeline_p0.py` → Rust
