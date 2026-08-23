# RmioBot 需求规格

> 功能与非功能需求、特性对齐矩阵、Telegram/ML 策略。优先级：P0 必须 → P3 可选。

## 1. 产品定位

**RmioBot** 是面向 Telegram 群聊与私聊的 AI 助手机器人，结合：

- [kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2) 的 **插件化 Agent 设计**（Pyrogram + pydantic-ai + `plugins/` 自动扫描）；
- [`gemini_tg_bot`](../gemini_tg_bot) 已落地的 **四阶段 chat pipeline、续聊 judge fail-open、群管** — **行为实现时优先对照后者**；
- Rust + candle 带来的 **部署与本地推理** 优势。

**用户价值**：自然群聊 AI 体验、可配置群功能、稳定群管、可选本地隐私增强（judge/embedding）。

---

## 2. 功能需求

### 2.1 Telegram 接入

| ID | 需求 | 优先级 | 说明 |
|----|------|--------|------|
| TG-01 | Bot Token 登录 | P0 | 标准 @BotFather token |
| TG-02 | Long polling 模式 | P0 | 开发与小规模部署默认 |
| TG-03 | Webhook 模式 | P2 | 生产可选，teloxide webhooks-axum |
| TG-04 | 命令菜单注册 | P1 | 对标 kmua scope：群/管理员/私聊/owner |
| TG-05 | Inline keyboard / callback | P1 | 群配置面板、Agent 清历史 |
| TG-06 | 流式回复 + typing | P0 | SSE token 已直达 Telegram edit；模型/工具调用前立即 typing，并按配置持续保活 |
| TG-07 | 多媒体消息 | P2 | ✅ 图片 vision；✅ 语音 STT |

#### MTProto vs Bot API — **推荐决策**

| 方案 | 适用 | RmioBot |
|------|------|---------|
| **Bot API（teloxide）** | 标准 bot、群管、AI 对话 | ✅ **默认采用** |
| MTProto user client（grammers） | userbot、冷门 TL API | ❌ 不采纳（库已 archived） |
| MTProto bot（grammers） | 公开 `@username` 解析 | ⚠️ 仅作为内嵌只读 resolver；收发消息和群管仍走 teloxide |

**理由摘要**：

1. gemini_tg_bot（aiogram）与 kmua bot token 场景均不需要 user 会话。
2. teloxide 生态成熟；grammers 维护风险高。
3. 降低 `api_id`/`api_hash` 泄露与会话文件管理复杂度。

**例外触发条件**（需新开 ADR）：必须以 **用户账号** 身份执行的 TL 方法。

---

### 2.2 AI 对话与 Pipeline

| ID | 需求 | 优先级 | 参考 |
|----|------|--------|------|
| AI-01 | 统一 chat pipeline 四阶段 | P0 | gemini `chat_pipeline.py` |
| AI-02 | 触发：@ / reply / 唤醒词 / 昵称 | P0 | `trigger_policy.py` |
| AI-03 | Follow-up 续聊窗口（300s、用户轮次、可选 message_id 邻近≤3） | P0 | kmua `followup.py`, gemini `follow_up_service` |
| AI-04 | Follow-up LLM/candle judge（默认开，**fail-open**） | P0 | gemini `relevance_judge.py`；kmua 超时为 fail-**closed** |
| AI-05 | 历史压缩 | P1 | keep N + summary |
| AI-06 | 流式 UX + 长文分条 | P0 | `stream_reply`, threshold 2000 |
| AI-07 | Multi-segment 输出 + delay | P1 | `output_policy.py` |
| AI-08 | simple_reply 关键词兜底 | P1 | kmua + gemini |
| AI-09 | 多 Provider 模型 registry | P0 | ✅ 逻辑模型映射、固定顺位、429/timeout/5xx 冷却与 Half-Open |
| AI-10 | Agent 工具调用 | P1 | ✅ 自研 runner + 真实工具 |
| AI-11 | 群/私聊 system prompt 覆盖 | P2 | ✅ 群 `/prompt` |
| AI-12 | 语音 STT/TTS | P3 | gemini 已有，Rust 后期 |
| AI-13 | 群内其他 Bot 回复开关 + 每个对端固定 10 轮会话 | P1 | ✅ 非滑动窗口，耗尽后需新消息重新触发 |
| AI-14 | 用户级无感长期记忆（全局用户卡 + chat 关系域、后台提炼、自动纠错） | P1 | ✅ 无用户侧命令或提示 |

---

### 2.3 群管与配置

| ID | 需求 | 优先级 | 参考 |
|----|------|--------|------|
| MOD-01 | 贝叶斯 spam + 训练闭环 | P2 | ✅ 检测、DB、命令、升级执法 |
| MOD-02 | AI tools 群管执法 | P2 | ✅ 权限/目标/群策略三重校验 |
| MOD-03 | /ban /mute /warn 等命令 | P2 | ✅ |
| MOD-04 | bot_guard 新机器人宽限禁言 | P2 | ✅ 持久化并重启恢复 |
| MOD-05 | /config 群功能面板 | P1 | ✅ 8 项开关，含“回复其他机器人” |
| MOD-06 | 配置热重载 /reload | P2 | owner only |

---

### 2.4 社交与插件

| ID | 需求 | 优先级 | kmua | gemini |
|----|------|--------|------|--------|
| SOC-01 | 语录 /q /qrand | P2 | ✅ | ✅ 文本版 |
| SOC-02 | 词云 /wordcloud | P2 | ✅ | ✅ |
| SOC-03 | Coins / RP | P3 | 部分 | ✅ |
| SOC-04 | 漂流瓶 bottle | P3 | ✅ | ❌ |
| SOC-05 | waifu / 好感度 | — | ✅ | **不做** |
| SOC-06 | manyacg 色图链路 | — | ✅ | **不做** |

---

### 2.5 Agent 工具

| ID | 需求 | 优先级 | 状态参考 |
|----|------|--------|----------|
| TOOL-01 | websearch | P2 | gemini ✅ |
| TOOL-02 | webfetch (+ Crawl API) | P2 | gemini ✅ |
| TOOL-03 | 群历史检索 | P2 | gemini ✅ |
| TOOL-04 | ask_user | P3 | 设计有，Python 部分 |
| TOOL-05 | 定时消息 | P3 | kmua APScheduler，gemini 未做 |
| TOOL-06 | MCP 集成 | P3 | gemini requirements-mcp |

---

## 3. ML / candle 需求

### 3.1 原则

| 原则 | 说明 |
|------|------|
| **API 优先** | 主对话、multimodal、复杂 tool reasoning 走外部 LLM |
| **candle 本地化** | 延迟敏感、可离线、隐私敏感的任务 |
| **fail-open** | 本地 ML 失败不阻断用户体验 |
| **可关闭** | 所有 ML feature 有配置开关 |

### 3.2 功能矩阵

| ID | 能力 | candle | 外部 API 回退 | 优先级 |
|----|------|--------|---------------|--------|
| ML-01 | 续聊相关性 judge | ✅ 推荐 Q4 小模型 | small model chat | P0 |
| ML-02 | 文本 embedding | ✅ BERT/JinaBERT | 关闭语义功能 | P2 |
| ML-03 | 贴纸检索 | ✅ Chinese-CLIP RN50 直接图文向量；按群 Top-1，失败不冒充已发送 | 独立于 RAG embedding | P3 |
| ML-04 | 本地主 LLM | ⚠️ 可选 ≤3B | 默认 API | P3 |
| ML-05 | Whisper STT | ⚠️ candle-whisper 可能 | 外部 STT API | P3 |
| ML-06 | 贝叶斯 spam | ❌ 不用 candle | 传统 NB / 规则 | P2 |

### 3.3 非功能（ML）

| ID | 需求 | 指标 |
|----|------|------|
| ML-NF-01 | Judge 延迟 | p95 < 3s（CPU Q4） |
| ML-NF-02 | Judge 超时 | 6s 默认，fail-open |
| ML-NF-03 | 模型磁盘 | 默认 bundle < 2GB |
| ML-NF-04 | GPU | 可选 feature flag，非必须 |
| ML-NF-05 | 内存 | ML 子进程/ blocking pool 隔离，不拖垮 tokio |

### 3.4 candle 成熟度 — 诚实说明

| 场景 | 成熟度 | 风险 |
|------|--------|------|
| BERT/embedding | 高 | 模型选择与中文效果需评测 |
| Phi/Qwen 小 LLM 文本生成 | 中 | 需手写 sampling；中文 judge 足够 |
| 70B+ 本地对话 | 低 | 不推荐内置 |
| Function calling 本地 | 低 | 必须 API |
| 量化 GGUF | 中 | 依赖 candle 量化示例与社区 |

---

## 4. 特性对齐矩阵（kmua v2 → RmioBot）

| kmua v2 特性 | RmioBot 优先级 | gemini 已有 | 备注 |
|--------------|----------------|-------------|------|
| pydantic-ai Agent | P0 | 部分（invoker+tools） | 需自研 runner |
| 插件 auto-load（`kmua.plugins`） | — | 无（aiogram handlers） | Rust 静态 trait |
| 续聊独立 handler（kmua） | — | 统一 pipeline | RmioBot 跟 gemini |
| Follow-up + judge | P0 | ✅ fail-open | candle 或 API small model |
| message_id 邻近 ≤3 | P1 | ❌ | 可配置，默认启用 |
| Streaming output | P0 | ✅ | |
| 历史压缩 | P1 | ✅ | |
| chatconfig 面板 | P1 | ✅ `/config` | |
| simple_reply | P1 | ✅ | |
| quote / wordcloud | P2 | ✅ | |
| groupmanage | P2 | ✅ 更强 | 贝叶斯为 gemini 优势 |
| sticker_vec | P3 | ❌ | candle embedding |
| user_memory / powermem | P3 | 部分 | |
| bottle / gift | P3 | 部分 coins | |
| waifu / affection | — | ❌ | 明确不做 |
| manyacg | — | ❌ | 明确不做 |
| infographic | P3 | ❌ | |
| i18n | P2 | 中文为主 | kmua 完整 i18n |
| health server | P2 | ❌ | kmua 有 |
| code self-awareness | — | ❌ | 不做 |

---

## 5. 非功能需求

### 5.1 性能

| ID | 需求 | 目标 |
|----|------|------|
| NF-P01 | 冷启动 | < 5s（无大模型加载）；< 30s（加载 Q4 judge） |
| NF-P02 | 并发群聊 | 单实例 50+ 活跃群（API LLM 瓶颈在外部） |
| NF-P03 | 内存 | 空载 < 100MB；+ML < 2GB |
| NF-P04 | 节流 | 1s spin throttle（防刷） |

### 5.2 可靠性

| ID | 需求 |
|----|------|
| NF-R01 | LLM 硬超时与可读错误 |
| NF-R02 | 优雅 shutdown（完成进行中的 reply） |
| NF-R03 | bot_guard pending 持久化，重启恢复 |
| NF-R04 | DB migrations 向前兼容 |

### 5.3 安全

| ID | 需求 |
|----|------|
| NF-S01 | Token/API key 仅 env 或 gitignore 文件 |
| NF-S02 | Owner-only 危险命令 |
| NF-S03 | 群管动作权限校验（bot 需 admin） |
| NF-S04 | webfetch SSRF 防护（block private IP） |

### 5.4 部署

| ID | 需求 |
|----|------|
| NF-D01 | 单二进制 + config + data 目录 |
| NF-D02 | Docker 多阶段构建（可选 GPU 镜像） |
| NF-D03 | 配置热重载（非敏感项） |
| NF-D04 | 日志 rotation（对标 kmua log_retention_days） |

### 5.5 可维护性

| ID | 需求 |
|----|------|
| NF-M01 | Workspace 分 crate，边界如架构文档 |
| NF-M02 | 中文用户文案 + 英文日志可选 |
| NF-M03 | AGENTS.md 保持 AI 助手约定更新 |

---

## 6. 约束与假设

1. **不上线 waifu/manyacg** 以降低 scope 与 AGPL 功能耦合。
2. **主 LLM 假设网络可达**；离线模式仅 judge/embedding。
3. **单 bot 实例** 为默认；多实例需 Redis 锁（P3）。
4. **中文群聊** 为第一语言场景。

---

## 7. 验收标准（P0 里程碑）

- [ ] teloxide 接收群消息 @bot → 流式回复
- [ ] bot 回复后 5min 内同用户续聊免 @
- [ ] judge 开启时无关消息不触发
- [ ] judge 超时仍正常回复（fail-open）
- [ ] LLM 超时返回中文错误
- [ ] `/config` 关闭 AI 后仅 explicit 走 simple_reply
- [ ] cargo test 覆盖 trigger + judge mock

---

## 8. 相关文档

- [架构.md](./架构.md)
- [spec.md](./spec.md)
- [roadmap.md](./roadmap.md)
- [candle-integration.md](./candle-integration.md)
- [AUDIT.md](./AUDIT.md)
- 参考：[gemini_tg_bot/docs/KMUA_INSPIRED_ROADMAP.md](../../gemini_tg_bot/docs/KMUA_INSPIRED_ROADMAP.md)
