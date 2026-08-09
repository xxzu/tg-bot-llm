# RmioBot 生产切换

RmioBot 与 GeminiBot 使用同一个 Telegram Token 时不能同时长轮询。正式切换必须遵循
“测试 Token 灰度 → 停旧服务 → 数据迁移 → 启新服务 → 健康验证”的顺序。

## 1. 灰度准备

1. 使用独立测试 Bot Token 运行 RmioBot，禁止提前填入正式 Token。
2. 复制 `config/settings.example.toml` 为 `config/settings.toml`。
3. 设置 `[runtime].mode = "gray"`，在独立灰度环境文件中设置 `TELEGRAM_BOT_TOKEN`，并在配置中使用 `[telegram].token = "env:TELEGRAM_BOT_TOKEN"`。
4. 执行：

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build -p rmiobot-bin --release
target/release/rmiobot --check-config
```

5. 在测试群验证文字回复、续聊、广告处置、群管命令和 BotGuard。

6. 完成以下灰度验收并留存日志：

   - 文字 SSE 流式首包、长消息拆分和上游失败回退；
   - 图片理解、语音转写、模型切换和重启后模型保持；
   - WebSearch/WebFetch/群历史工具；WebFetch 内网地址必须被拒绝；
   - `/config` 默认关闭 AI 群管，开启后验证 warn/mute/kick/ban/delete；
   - 非管理员调用、处罚管理员、跨群 message/user id 均必须被拒绝；
   - `/live` 与 `/health` 返回 200，持续观察错误率和内存。

灰度与正式环境共用同一个配置字段，但必须使用不同 Bot Token。切换由 systemd
`EnvironmentFile` 完成，Token 不写入 TOML，也不依赖 sibling Python 项目的 `.env`。

## 2. 正式切换

先停止 GeminiBot，确保 SQLite WAL 已刷盘并释放正式 Telegram Token：

```bash
systemctl disable --now tmux-tg-bot.service
```

先执行只读迁移预演：

```bash
target/release/migrate_gemini ../gemini_tg_bot/data
```

确认数量合理后正式迁移；命令会先备份 RmioBot 目标库：

```bash
target/release/migrate_gemini ../gemini_tg_bot/data --apply
```

将正式 Token 写入权限为 `0600` 且被 gitignore 的 `config/secrets.env`：

```dotenv
TELEGRAM_BOT_TOKEN=正式 Bot Token
```

RmioBot 配置只保留一个引用：

```toml
[telegram]
token = "env:TELEGRAM_BOT_TOKEN"

[runtime]
mode = "production"
```

`runtime.mode` 不选择 Token；任何模式下 Token 缺失都会在启动阶段直接失败。正式切换
安全性由“停止旧服务 → 替换受权限保护的环境变量 → 离线校验 → 启动新服务”保证。

```bash
systemctl start rmiobot
curl --fail http://127.0.0.1:8080/live
curl --fail http://127.0.0.1:8080/health
```

`/live` 表示进程存活；`/health` 只有初始化、数据库和 BotGuard rearm 完成，且
Telegram polling 最近 90 秒没有连接或同 Token 抢占错误时才返回 200。

## 3. 回滚

RmioBot 的迁移器不会修改 GeminiBot 旧库。切换失败时：

```bash
systemctl stop rmiobot
systemctl enable --now tmux-tg-bot.service
```

不要让两个服务同时启动。RmioBot 的本地文件锁只防止 RmioBot 自身重复启动，无法锁住
Python GeminiBot。

## 4. systemd

`deploy/rmiobot.service.example` 是加固后的模板。部署时按实际路径修改
`WorkingDirectory`、`ExecStart`、`ReadWritePaths`，Token/API Key 放在权限为 `0600` 的
`/opt/rmiobot/config/secrets.env`，并确认该文件保持 `0600`、已被 gitignore。
