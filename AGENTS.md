# RmioBot — AI 编程助手指南

本文档面向在 **RmioBot** 仓库中工作的 AI Agent（Cursor、Copilot 等）与人类维护者，定义目标、约定与增量开发顺序。

## 1. 项目目标

构建一个 **生产可用的 Rust Telegram AI Bot**，在架构上借鉴 [kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2)，在功能上对齐并继承 sibling 项目 `../gemini_tg_bot` 已验证的能力：

- 统一 **chat pipeline**（触发 → 编排 → 呈现）
- **Follow-up 续聊** + 可选 LLM/candle 相关性收紧
- **多 Provider LLM** + Agent 工具链
- **群管 / 群配置 / 社交插件**（按需）
- **candle** 承载本地轻量推理（judge、embedding），主对话仍走外部 API

**非目标（首版不做）**：waifu、好感度、manyacg 全链路、kmua 魔裁 meme、Code self-awareness 全套。

## 2. 仓库结构（目标态）

```
RmioBot/
├── Cargo.toml                 # workspace
├── crates/
│   ├── rmiobot-bin/           # main、启动、DI 组装
│   ├── rmiobot-core/          # 领域类型、错误、Plugin trait
│   ├── rmiobot-config/        # settings.toml + 热重载
│   ├── rmiobot-telegram/      # teloxide 适配、Update → DomainEvent
│   ├── rmiobot-pipeline/      # chat_pipeline 各阶段
│   ├── rmiobot-spam/          # 贝叶斯广告识别（pre_gate）
│   ├── rmiobot-agent/         # Agent runtime、工具注册、流式输出
│   ├── rmiobot-ml/            # candle：judge / embeddings / 可选 local LLM
│   └── rmiobot-storage/       # sqlx + migrations
├── plugins/                   # 可选独立 crate：quote、wordcloud、coins…
├── config/
├── docs/
│   ├── 架构.md                # 系统架构（唯一正文）
│   └── spec.md                # 技术规格
├── data/                      # 运行时 DB、模型权重（gitignore）
└── AGENTS.md
```

根目录 `架构.md` 仅跳转到 `docs/架构.md`，勿在其中写正文。

**原则**：Handler/Plugin 薄；业务在 `pipeline` / `agent` / `storage`；ML 隔离在 `rmiobot-ml`。

## 3. Rust 编码规范

### 3.1 版本与工具链

- Edition **2021**（稳定）；MSRV 跟随 teloxide / candle 要求，在 `README` 注明。
- `rustfmt` + `clippy -D warnings`（CI 阶段启用）。
- 禁止 `unwrap()` / `expect()` 出现在 bot 热路径；测试代码可放宽。

### 3.2 错误处理

| 层级 |  crate | 用途 |
|------|--------|------|
| 库 / 领域 | `thiserror` | 可枚举、可匹配的错误类型 |
| 二进制 / 插件边界 | `anyhow` | 上下文链、快速原型 |
| 用户可见 | 映射为中文短句 | 对齐 gemini_tg_bot 超时/模型错误文案 |

```rust
// 领域错误示例（docs/spec.md 有完整枚举）
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("模型响应超时，请重试或换模型")]
    LlmTimeout,
    #[error("群 AI 回复已关闭")]
    AiDisabled,
}
```

**fail-open 约定**（与 Python 一致）：续聊 judge、embedding 超时/失败 → 视为「相关/跳过 ML」，不阻断主流程。

### 3.3 异步

- 运行时：**tokio** multi-thread。
- 所有 Telegram I/O、DB、HTTP LLM 调用均为 `async`。
- CPU 密集的 candle 推理：`tokio::task::spawn_blocking` 或 dedicated `ml` worker pool，**禁止**在 tokio worker 上长时间阻塞。
- 并发控制：群级 `Semaphore`、全局限流（对标 `ThrottlingMiddleware`）。

### 3.4 日志与观测

- `tracing` + `tracing-subscriber`（env-filter）。
- 结构化字段：`chat_id`, `user_id`, `update_id`, `model_id`。
- 敏感信息（token、api_key）永不 log。

### 3.5 依赖添加

- 新依赖必须在 PR/提交说明中解释用途。
- ML 相关统一走 workspace `candle-*` 版本（见 `docs/candle-integration.md`）。
- 优先成熟 crate：`teloxide`, `sqlx`, `reqwest`, `serde`, `chrono`.

## 4. 插件系统设计

### 4.1 对标 kmua

kmua 通过 Pyrogram `plugins={"root": "kmua.plugins"}` **自动扫描** Python 模块；`agent=false` 时用 `include` 排除 `agent/` 子树。续聊在 `plugins/agent/followup.py` 为**独立 handler**，与 `myfilter.py` 驱动的显式唤醒路径分离。

Rust 首版采用 **编译期插件**（trait + registry），原因：

- 类型安全、无 `libloading` 安全面
- 单二进制部署简单
- 与 teloxide `Dispatcher::branch` 自然组合

### 4.2 Plugin trait（摘要，完整见 docs/spec.md）

```rust
#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn priority(&self) -> i32 { 0 }  // 越大越先匹配
    async fn register(&self, ctx: &mut PluginContext) -> anyhow::Result<()>;
}
```

- `PluginContext` 提供：`Dispatcher` branch 注册、命令表、共享 `AppState`。
- Agent 工具通过 `AgentToolRegistry` 注册，而非直接挂 Telegram handler。
- **动态插件**（`libloading`）列为 Phase 4+，需明确 ABI 与 `Send` 约束。

### 4.3 插件开发 checklist

1. 新建 `plugins/<name>/` 或 `crates/rmiobot-plugin-<name>/`
2. 实现 `Plugin::register`，只注册路由/命令
3. 业务逻辑放 `crates/` 对应 service
4. 需要 DB 时在 `rmiobot-storage` 增加 migration
5. 在 `rmiobot-bin` 的 `build_plugins()` 中静态注册
6. 补充集成测试（teloxide 提供 mock update）

## 5. Chat Pipeline 约定

**行为基准**：`gemini_tg_bot/services/application/chat_pipeline.py` 四阶段（非 kmua 双 handler）：

```
pre_gate → trigger → dispatch → present
```

| 阶段 | Rust 模块 | 职责 |
|------|-----------|------|
| pre_gate | `pipeline::pre_gate` | 群管预审、贝叶斯 spam（`rmiobot-spam`）、忽略列表 |
| trigger | `pipeline::trigger` | @、昵称、reply、follow-up 窗口、message_id 邻近（可选） |
| dispatch | `pipeline::dispatch` | LLM/Agent、工具、历史压缩 |
| present | `pipeline::present` | stream/multi 输出、typing、分条、随机 delay |

**续聊与 judge**（对齐 gemini，注意与 kmua 差异）：

- `BotLastReply`：**chat 级**，TTL 300s，存 `full_output` + `message_id`（kmua 邻近判断）。
- `follow_up_llm_judge` 默认 **开启**；仅 `FOLLOW_UP` 触发后调用。
- **fail-open**：judge 超时/错误 → 继续回复（gemini）；kmua `followup.py` 超时/异常为 **不回复** — RmioBot 跟 gemini。
- `follow_up_cross_user` 默认 **false**（gemini）；kmua judge prompt 允许跨用户，RmioBot 用配置项控制。
- **simple_reply**：仅 `ai_reply` 关闭且 **explicit** 唤醒时触发。

**Agent 修改 pipeline 时**：保持阶段边界；新增逻辑先判断属于哪一阶段，避免 `handlers` 膨胀。

## 6. candle 集成指南（摘要）

完整内容见 [docs/candle-integration.md](./docs/candle-integration.md)。

| 用途 | 推荐 | 回退 |
|------|------|------|
| 续聊相关性 judge | 本地 Phi-3 / Qwen2.5-0.5B（量化） | 外部 small model API |
| Embeddings | BERT / JinaBERT via candle-transformers | 关闭语义检索 |
| 主对话 LLM | **不默认本地** | reqwest → OpenAI 兼容 API |

**Agent 实现 ML 功能时**：

1. 所有 candle 调用封装在 `rmiobot-ml`，对外只暴露 async trait `FollowUpJudge`, `EmbeddingModel`。
2. 模型文件放 `data/models/`，不提交 git；提供下载脚本文档。
3. Feature flag：`ml-cuda`, `ml-metal`, `ml-embeddings`, `ml-judge`。
4. 单元测试用小 fixture 或 mock trait，不依赖 GPU。

## 7. 与 Python 参考代码的关系

| 参考 | 路径 | 用法 |
|------|------|------|
| 已落地行为 | `../gemini_tg_bot/` | **行为与配置键的 ground truth** |
| 架构灵感 | kmua-bot v2 | 插件布局、agent runner、follow-up 语义 |
| 禁止 | 粘贴 kmua 源码 | AGPL + 语言不同；只移植**设计** |

移植顺序见 [docs/roadmap.md](./docs/roadmap.md)。

## 8. AI Agent 工作流

1. **读**：`docs/架构.md` → `docs/spec.md` → 相关 Python 文件（gemini 行为优先）
2. **小步提交**：一个 crate 或一个 pipeline 阶段 per PR
3. **测试**：`cargo test -p <crate>`；pipeline 用纯 Rust 单测 + 少量 golden JSON
4. **不擅自**：改配置键语义、删除 fail-open、引入 GPL/AGPL 代码
5. **文档**：行为变更同步 `docs/spec.md` 或 `docs/requirements.md`

## 9. 常见陷阱

| 陷阱 | 说明 |
|------|------|
| teloxide vs MTProto | Bot 场景用 teloxide；grammers 已 archived，且是 user client |
| pydantic-ai 无官方 Rust 版 | 自研 `AgentRunner`：工具循环 + streaming event |
| candle LLM 成熟度 | 小模型 judge 可行；70B 本地不现实；主模型走 API |
| SQLite 并发 | 使用 WAL + 连接池；高并发群考虑 PostgreSQL |
| kmua AGPL | 借鉴架构 OK；复制代码需法务评估 |

## 10. 文档维护

- 架构决策变更 → 更新 `docs/架构.md` + ADR 段落（可选 `docs/adr/`）
- 新 env/配置键 → `config/settings.example.toml` + `docs/spec.md`
- 完成 roadmap 条目 → 勾选 `docs/roadmap.md`
