# candle 集成指南

> RmioBot 本地 ML 层设计。框架：[Hugging Face candle](https://github.com/huggingface/candle)

## 0. 当前实现状态（2026-06）

已落地（`crates/rmiobot-ml`）：

| 能力 | 状态 | 位置 |
|------|------|------|
| `FollowUpJudge` trait + `FailOpenJudge` | ✅ | `rmiobot-core/src/judge.rs` |
| `HeuristicFollowUpJudge`（无权重，默认 `ml.enabled=true`） | ✅ | `judge.rs` |
| 模型文件探测 `model_files_present` | ✅ 单测 | `model.rs` |
| `candle-judge` feature flag | ✅ | `Cargo.toml` |
| `CandleFollowUpJudge`（探测 + `spawn_blocking` + 超时 + fail-open） | ✅ 骨架 | `candle_judge.rs` |
| judge 选择：disabled→FailOpen / 模型就位→Candle / 否则→Heuristic | ✅ | `build_follow_up_judge` |
| 真实量化前向推理（Phi-3/Qwen Q4） | ⏳ 文档化接入点 | `CandleFollowUpJudge::score_blocking` |

**设计取舍**：为遵守「`cargo test` 不下载大模型、默认构建轻量」约束，未将庞大的
`candle-core/candle-transformers` 依赖树编译进默认/测试路径。`candle-judge` 特性提供
生产形态的集成骨架（探测、超时、降级、`JudgeSource::LocalCandle` 标记），真实推理替换
`score_blocking` 即可，其余无需改动。

启用方式：

```bash
cargo build -p rmiobot-ml --features candle-judge
# 模型放置于 data/models/<model_id>/{tokenizer.json,config.json,model.safetensors|model.gguf}
# 缺文件时自动回退 Heuristic / FailOpen
```

---

## 1. 定位

candle **不是** RmioBot 的主 LLM 引擎，而是：

| 角色 | 说明 |
|------|------|
| **续聊 judge** | 低延迟二分类/短生成，减少 API 调用 |
| **Embeddings** | 统一 trait；当前生产群历史使用远程 OpenAI 兼容 API，本地 candle 可后续替换 |
| **实验性本地 LLM** | ≤3B 量化，离线/隐私场景 |
| **非目标** | 70B 对话、multimodal VL、training |

主对话、工具推理、视觉审核继续走 **外部 API**（与 gemini_tg_bot 一致）。

---

## 2.  crate 结构

```
crates/rmiobot-ml/
├── Cargo.toml
├── src/
│   ├── lib.rs
│   ├── error.rs
│   ├── device.rs          # Cpu / Cuda / Metal
│   ├── loader.rs          # safetensors, config.json
│   ├── judge/
│   │   ├── mod.rs
│   │   ├── phi.rs
│   │   └── prompt.rs
│   ├── embedding/
│   │   ├── mod.rs
│   │   └── bert.rs
│   └── optional_llm/      # feature = "local-llm"
└── tests/
```

### 2.1 Feature flags

```toml
[features]
default = ["judge"]
judge = ["candle-core", "candle-nn", "candle-transformers"]
embeddings = ["judge"]
cuda = ["candle-core/cuda", "candle-nn/cuda", "candle-transformers/cuda"]
metal = ["candle-core/metal", "candle-nn/metal", "candle-transformers/metal"]
local-llm = ["judge"]
```

生产 CPU 镜像：`default-features = true`，不启用 `cuda`。

---

## 3. 对外 trait（pipeline 只依赖这些）

```rust
#[async_trait]
pub trait FollowUpJudge: Send + Sync {
    async fn evaluate(&self, input: FollowUpJudgeInput) -> RelevanceVerdict;
}

pub struct FollowUpJudgeInput {
    pub last_bot_output: String,      // 截断 500 字
    pub original_user_message: String,
    pub new_user_message: String,
}

#[async_trait]
pub trait EmbeddingModel: Send + Sync {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;
    fn dimension(&self) -> usize;
}
```

实现体：

- `CandleFollowUpJudge` — 本地
- `RemoteFollowUpJudge` — reqwest → small model API（gemini `relevance_judge.py` 移植）
- `FailOpenJudge` — 装饰器，超时/错误 → relevant

---

## 4. Follow-up Judge 详细设计

### 4.1 模型选型

| 模型 | 参数量 | 量化 | 适用 |
|------|--------|------|------|
| **Phi-3-mini-4k-instruct** | 3.8B | Q4_K | 推荐默认 |
| **Qwen2.5-0.5B-Instruct** | 0.5B | Q4 | 极低资源 |
| **TinyLlama-1.1B** | 1.1B | Q4 | 备选 |

**选择理由**：

- candle-transformers 内置 Phi、Qwen 示例
- 任务仅为短输出「是/否」或 JSON，小模型足够
- Q4 权重 ~1–2GB，CPU 可接受

**不推荐**：7B+ 作 judge（延迟与内存得不偿失，不如 API gpt-4o-mini）。

### 4.2 Prompt 模板

对齐 kmua `followup.py` + gemini 简洁版：

```text
System: 你是相关性判断器，只输出 是 或 否。

User:
在群聊场景中发生如下原始对话:
用户: {original_user_message}
Bot回复: {last_bot_output}

现在收到了某用户发送的新消息: {new_user_message}

判断这条新消息是否是对Bot回复的评论、疑问、补充、反驳或相关讨论。
注意：新消息与原先话题必须存在明显关联性才算相关；不确定则判否。
```

kmua 用 pydantic-ai 结构化 `RelevanceCheck`；Rust 首版解析「否/不」前缀即可（与 gemini 一致），后续可加 JSON mode。

### 4.3 推理流程

```mermaid
flowchart TD
    A[FollowUpJudgeInput] --> B{ml.enabled?}
    B -->|no| R[RemoteFollowUpJudge]
    B -->|yes| C[spawn_blocking]
    C --> D[tokenize]
    D --> E[candle forward + sample max 8 tokens]
    E --> F[parse 是/否]
    F --> G[RelevanceVerdict]
    R --> G
    C -->|Err/Timeout| FO[fail-open relevant]
    FO --> G
```

```rust
// 伪代码
let verdict = tokio::time::timeout(
    Duration::from_millis(cfg.timeout_ms),
    tokio::task::spawn_blocking(move || candle_judge_sync(&input)),
).await;

match verdict {
    Ok(Ok(v)) => v,
    _ => RelevanceVerdict { relevant: true, source: JudgeSource::FailOpen, .. },
}
```

### 4.4 配置

```toml
[ml]
enabled = true
device = "cpu"
models_dir = "data/models"

[ml.follow_up_judge]
model_id = "phi-3-mini-4k-instruct-q4"
revision = "main"               # HuggingFace 缓存策略
max_tokens = 8
temperature = 0.0
timeout_ms = 6000
fail_open = true
```

环境变量覆盖：`RMIOBOT__ML__ENABLED=1`

---

## 5. Embeddings 与群历史 RAG 设计

### 5.1 用例

| 用例 | kmua 对标 | 优先级 |
|------|-----------|--------|
| 贴纸语义搜索 | `sticker_vec.py` + sqlite-vec | P3 |
| 群消息混合检索 | 无直接对标 | ✅ 已落地 |

### 5.2 模型与实现

| 模型 | 维度 | 说明 |
|------|------|------|
| nvidia/nemotron-3-embed-1b:free | 2048 | 当前 OpenRouter 远程生产默认 |
| BERT base Chinese | 768 | candle bert 示例 |
| JinaBERT | 768 | 多语/中文友好 |

上述模型只服务群历史 RAG。贴纸检索不再复用该配置，使用本地 ONNX
`OFA-Sys/chinese-clip-rn50`：RN50 编码图片、RBT3 编码中文 query，输出同一
1024 维空间。权重由 `scripts/export_chinese_clip_rn50.py` 从官方 checkpoint
一次性导出到 `data/models/chinese-clip-rn50/`。

部署前可执行 `target/release/rmiobot --check-sticker-embedding`；它会加载图像与
文本 ONNX Session，并对一条中文查询执行 1024 维编码，不连接 Telegram 或数据库。
模型准备示例：克隆官方 `OFA-Sys/Chinese-CLIP` 后，在一次性 Python venv 中安装
CPU 版 `torch==2.5.1`、`torchvision==0.20.1`、`onnxruntime==1.28.0`、
`huggingface_hub`、`onnx`、`six` 与 `timm`，随后运行
`python scripts/export_chinese_clip_rn50.py --source <Chinese-CLIP> --output data/models/chinese-clip-rn50`。

Pipeline 只依赖 `EmbeddingModel` trait。远程实现批量调用 OpenAI 兼容
`/embeddings`，区分 `query` / `passage` 输入并进行 L2 归一化；后续 candle
本地模型只需实现同一 trait。

### 5.3 群历史存储与恢复

群历史使用三层结构：

1. SQLite `rag_chunks` 保存原文、embedding 与索引状态，是唯一真相源。
2. FTS5 trigram 做关键词召回，sqlite-vec 做精确向量检索和故障回退。
3. TurboVec 4-bit 索引做主语义召回，启动时可从 SQLite 全量重建，增量写入采用
   串行锁和临时文件原子替换。

查询按 `chat_id` 生成 allowlist，禁止跨群召回；FTS5 与向量结果通过加权 RRF
融合。embedding API 失败时 fail-open 到关键词结果，TurboVec 失败时按配置
回退 sqlite-vec。

```sql
CREATE TABLE rag_chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    message_text TEXT NOT NULL,
    embedding BLOB,
    embedding_model TEXT NOT NULL DEFAULT '',
    embedding_status TEXT NOT NULL DEFAULT 'pending',
    UNIQUE(chat_id, message_id)
);
```

换模型 = 全量重建索引。

### 5.4 API

```rust
let query = embedding_model.embed_query("之前讨论的部署方案").await?;
let documents = embedding_model.embed_documents(&messages).await?;
```

Linux 构建 TurboVec 需要系统 OpenBLAS 开发包（Debian/Ubuntu：
`apt install libopenblas-dev`）。

---

## 6. 可选本地 LLM（experimental）

### 6.1 何时启用

- 离线演示环境
- 隐私要求禁止出站 LLM
- 有 GPU 且愿维护权重

### 6.2 实现路径

1. **内置 candle 生成**：参考 `candle-examples/examples/llama/main.rs`
2. **Sidecar**： [candle-vllm](https://github.com/EricLBuehler/candle-vllm) OpenAI 兼容 HTTP，RmioBot 仍用 `LlmProvider` HTTP 客户端

**推荐 sidecar 模式**：解耦 GPU 依赖，主 binary 保持轻量。

### 6.3 能力边界

| 能力 | candle 本地 | 外部 API |
|------|-------------|----------|
| 多轮对话 | ⚠️ 小模型质量有限 | ✅ |
| Function calling | ❌ 不可靠 | ✅ |
| Vision | ❌ 需另接 VL 模型 | ✅ |
| 长上下文 | ⚠️ | ✅ |

---

## 7. 模型下载与管理

### 7.1 目录布局

```
data/models/
├── phi-3-mini-4k-instruct-q4/
│   ├── config.json
│   ├── tokenizer.json
│   └── model.safetensors
└── jina-embeddings-v2-base-zh/
    └── ...
```

### 7.2 下载脚本（未来 `scripts/download_models.sh`）

```bash
# 示意：使用 huggingface-cli 或 hf-hub Rust crate
huggingface-cli download microsoft/Phi-3-mini-4k-instruct --include "*.json" "*.safetensors"
```

**不将权重提交 git**；Docker 构建时 multi-stage 可选下载层。

### 7.3 版本锁定

在 `docs/models.lock.toml` 记录 HF revision hash，确保可复现。

---

## 8. 依赖版本（workspace 建议）

```toml
[workspace.dependencies]
candle-core = "0.8"
candle-nn = "0.8"
candle-transformers = "0.8"
# tokenizers = "0.21"
# hf-hub = "0.3"
```

实际版本以实现时 `cargo add` 为准；candle 0.8+ 支持 Phi-3、Qwen2.5。

---

## 9. 测试

| 类型 | 方法 |
|------|------|
| 单元 | mock `FollowUpJudge` trait |
| 集成 | `#[ignore]` GPU/大文件测试；CI 仅跑 remote judge |
| 回归 | 固定 prompt → 期望 是/否 样本集（10–20 条中文） |
| bench | `criterion` 或自定义 p95 日志 |

```rust
#[tokio::test]
async fn judge_fail_open_on_timeout() {
    let judge = SlowJudge { delay: 10s };
    let v = judge.evaluate(input).await;
    assert!(v.relevant);
    assert_eq!(v.source, JudgeSource::FailOpen);
}
```

---

## 10. 运维

| 主题 | 建议 |
|------|------|
| 内存 | judge 模型单例 + `OnceLock`；避免每请求加载 |
| CPU | `spawn_blocking` 线程池大小 = num_cpus / 2 |
| GPU | `device = cuda:0`；批处理 embedding |
| 监控 | 记录 `judge_latency_ms`, `judge_source`, `judge_result` |
| 降级 | `ml.enabled=false` 一键切 API；再不行 judge 关闭 |

---

## 11. 可行性结论

| 问题 | 结论 |
|------|------|
| candle 能否做 follow-up judge？ | **能**，Phi-3/Qwen0.5B Q4 中文短判足够 |
| 能否替代主 LLM？ | **不能**作为默认；仅实验 |
| 能否替代 embedding API？ | **能**，BERT/Jina 中文可行 |
| 比 Python API judge 有何优势？ | 低延迟、无 token 费、可离线 |
| 主要风险 | 中文误判、CPU 负载、模型文件管理 |

---

## 12. 与 gemini_tg_bot / kmua 行为对齐清单

- [ ] `follow_up_llm_judge` / `FOLLOW_UP_LLM_JUDGE` 默认 **开启**
- [ ] `small_model_timeout_sec` = 6 → `timeout_ms = 6000`
- [ ] **fail-open**（跟 gemini）：超时/异常 → 继续回复；**不**跟 kmua followup 的 fail-closed
- [ ] 仅 `TriggerKind::FollowUp` 后调用 judge
- [ ] 截断 bot/user 文本各 500 字；judge 输入优先 `full_output`
- [ ] kmua `message_id` 邻近规则由 pipeline 配置项实现，非 candle 职责

---

## 13. 参考链接

- [candle README](https://github.com/huggingface/candle)
- [candle llama example](https://github.com/huggingface/candle/blob/main/candle-examples/examples/llama/main.rs)
- [candle bert example](https://github.com/huggingface/candle/tree/main/candle-examples/examples/bert)
- gemini 实现：`../gemini_tg_bot/services/application/relevance_judge.py`
- kmua 实现：`kmua/plugins/agent/followup.py`
