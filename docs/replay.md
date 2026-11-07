# 人设回放测试（replay）

开发工具，**不参与 bot 运行时**。照搬「大肥鱼」的做法：从线上真实群聊里抽十段对话，
分别喂给改前 / 改后两版人设，看回复是不是真的变人话了。

数据源：`data/rmiobot.db` 的 `conversation_messages`（`created_at` 存 UTC）。
**只读**该表，绝不写库、不发任何 Telegram 消息、不打印 API key。

## 用法

```bash
# 只看看会测哪些对话（不花钱）
cargo run --release --bin replay -- --dry-run --limit 3

# 只测一版：当前人设 vs 历史真实回复
cargo run --release --bin replay -- --limit 10

# A/B：改前备份 vs 当前人设（settings.toml 备份会自动取 agent.system_prompt）
cargo run --release --bin replay -- --limit 10 \
    --prompt-a config/settings.toml.bak-serious-20261108-000059 \
    --prompt-b config/settings.toml
```

`--prompt-a/--prompt-b` 既可以是 `settings.toml`（自动取 `agent.system_prompt`），
也可以是一段纯文本人设文件；`{{bot_nickname}}` / `{{chat_type}}` 会像线上一样替换。

其他开关：`--with-context`（带该群最近 3 条上下文）、`--timeout N`、`--db <path>`、
`--env-file <path>`（默认 `config/secrets.env`，和 systemd `EnvironmentFile` 对齐，取值永不打印）。

`--limit` 默认 10，硬上限 50。

## 流程

1. 取最近 2000 条 `user`/`assistant` 消息（按 id 升序），把「user + 紧跟其后的 assistant」
   在**同一 chat 内**配对；跳过 <2 字和 `/` 开头的命令。
2. 取最新 N 段，用指定人设走线上同一个模型重新生成（`max_output_tokens` / `temperature`
   都用配置值）。
3. 每段打印 `[用户] / [原] / [新]` 和指标，最后汇总成表。

## 指标

| 指标 | 判定 |
|------|------|
| 字数 | 非空白字符数 |
| 喵 | 含「喵」 |
| 论文腔 | 含 `只能说明` / `不能证明` / `综上所述` / `值得注意的是` / `；` / `因此` / `从而` |
| 语气词 | 含 啦 咯 嘛 诶 呀 呜 ～ |
| 开头重复 | 新回复前 4 个非空白字符与历史回复相同（历史不足 4 字不算） |

## 单测

```bash
cargo test -p rmiobot-bin --bin replay
```

覆盖：论文腔检测（含/不含）、语气词检测、对话配对与命令跳过、开头重复判定。
