# RmioBot

Rust 实现的 Telegram AI 群聊机器人。架构参考 [kmua-bot v2](https://github.com/krau/kmua-bot/tree/v2)；**行为与配置语义**以同级目录 [`gemini_tg_bot`](../gemini_tg_bot) 为 ground truth。

> **当前状态（2026-08-02）**：生产路径已打通 — teloxide bot、四阶段 pipeline、OpenAI 兼容 LLM（真 SSE 流式 + 五轮短期记忆 + Agent 工具循环）、多 Provider 冷却回退、群管与 spam 执法、内嵌 MTProto 用户名解析，以及 FTS5 + sqlite-vec + TurboVec 群历史混合检索。`cargo test --workspace` 254 项通过，`cargo clippy --workspace --all-targets -- -D warnings` 通过。

## Workspace Crates

| Crate | 职责 |
|-------|------|
| `rmiobot-core` | 领域类型、`FollowUpJudge` trait |
| `rmiobot-config` | `settings.toml` + `RMIOBOT__*` 环境变量 |
| `rmiobot-pipeline` | pre_gate → trigger → dispatch → present |
| `rmiobot-spam` | 贝叶斯 + 规则 spam 检测 |
| `rmiobot-storage` | sqlx：群设置、警告计数、bayes 模型库 |
| `rmiobot-agent` | OpenAI 兼容 HTTP LLM |
| `rmiobot-bin` | teloxide 主程序 |

## 构建与测试

需要 **Rust 1.88+**（teloxide 0.17）。启用 TurboVec 时，Linux 还需要
OpenBLAS 开发包（Debian/Ubuntu：`apt install libopenblas-dev`）。

```bash
cd RmioBot

cargo build --workspace
cargo test --workspace          # 无需 BOT_TOKEN
cargo clippy --workspace --all-targets -- -D warnings
```

## 生产部署 Runbook

### 1. 配置

```bash
cp config/settings.example.toml config/settings.toml
mkdir -p data
```

编辑 `config/settings.toml`（或使用环境变量 `RMIOBOT__SECTION__KEY`）：

| 项 | 说明 |
|----|------|
| `[telegram].token` / `RMIOBOT__TELEGRAM__TOKEN` | BotFather 颁发的唯一 Bot Token（必填；生产建议使用 `env:TELEGRAM_BOT_TOKEN`） |
| `[agent.backend]` / `[[agent.providers]]` | 默认 Provider 与可选备用 Provider；至少一个有效 |
| `database_url` | 主库，默认 `sqlite://data/rmiobot.db?mode=rwc` |
| `bayes_database_url` | 贝叶斯库，默认 `sqlite://data/bayes_spam.db?mode=rwc` |
| `[bayes_spam]` | `ban_threshold`、`escalate_action`（kick/ban） |
| `[ml.embeddings]` / `[rag]` | 群历史 FTS5 + sqlite-vec + TurboVec 混合检索 |

仅做群管、暂不接 LLM 时可设 `agent.enabled = false`（启动不校验 API key）。

### 2. BotFather / 群权限

- **Privacy Mode**：建议 **关闭**，否则群消息不全、难扫描其他 bot 广告。
- 机器人需 **删除消息**、**封禁/限制成员**（spam 执法链）。

### 3. 启动

```bash
export RMIOBOT__TELEGRAM__TOKEN="你的 token"
export RUST_LOG=info,rmiobot=debug
cargo run -p rmiobot-bin --release
```

### 4. 使用

| 场景 | 行为 |
|------|------|
| 群聊 @bot / 回复 bot | LLM 回复（`ai_reply` 开启时），自动注入最近多轮历史 |
| `/menu` | 打开工具菜单：模型、群配置、Agent/媒体状态、人设与功能说明 |
| `/config` | Inline 切换 **AI 回复**、**贝叶斯广告**、**机器人管控** |
| `/markspam` / `/markham` | 回复目标消息，训练 bayes 模型 |
| `/allowbot` `/unallowbot` `/listbots` | 机器人入群白名单管理（仅群管理员） |
| `/del` `/warn` `/ban` `/kick` `/mute [时长]` `/unmute` | 群管命令（仅管理员；目标=回复或 user_id） |
| `/reload` | owner 重载并校验配置 |
| 新机器人入群 | bot_guard 宽限期后自动禁言（非管理员、非白名单） |
| 群 AI 关闭 + explicit 唤醒 | `simple_reply` 关键词兜底 |
| 续聊（窗口内） | follow-up + judge（FailOpen / Heuristic / candle） |
| 流式回复 | 私聊/群聊 SSE 增量 edit；长回答自动拆分为多条 Telegram 消息 |
| 高频群消息 | 群级 throttle 降级（不影响 spam 检测） |
| LLM 失败 | explicit → simple_reply；否则中文错误提示 |
| spam 命中 | 删帖 + 警告；满 `ban_threshold` 踢/封 |

## 文档

| 文件 | 说明 |
|------|------|
| [AGENTS.md](./AGENTS.md) | AI 编程助手约定 |
| [docs/架构.md](./docs/架构.md) | 系统架构 |
| [docs/spec.md](./docs/spec.md) | 技术规格 |
| [docs/roadmap.md](./docs/roadmap.md) | 路线图 |
| [docs/AUDIT.md](./docs/AUDIT.md) | 实现审计 |
| [docs/production-cutover.md](./docs/production-cutover.md) | 生产灰度、迁移、切换与回滚 |

## 已知限制（诚实差距）

- **MTProto username resolver**：只把公开 `@username` 解析为候选 ID，群成员身份仍须由 Bot API `getChatMember` 二次确认；内存会话在进程重启时会重新授权。
- **Hosted 模型稳定性**：公共模型目录不代表 SLA；运行时通过模型探测、Provider 冷却和安全回退降低影响。
- **工具回退边界**：工具执行成功后禁止跨模型重放，避免重复群管或其他外部副作用。
- **guest_bot 归责**：未移植 Python moderation_actor
- **candle judge**：默认 `FailOpenJudge`
