# RmioBot 生产切换

RmioBot 与 GeminiBot 使用同一个 Telegram Token 时不能同时长轮询。正式切换必须遵循
“测试 Token 灰度 → 停旧服务 → 数据迁移 → 启新服务 → 健康验证”的顺序。

## 1. 灰度准备

1. 使用独立测试 Bot Token 运行 RmioBot，禁止提前填入正式 Token。
2. 复制 `config/settings.example.toml` 为 `config/settings.toml`。
3. 设置 `[runtime].mode = "gray"`，保持 `use_production_token = false`，使用独立灰度 Token。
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

程序对正式 Token 有硬门：灰度阶段只填写 `token`。未完成上述验收时，
`production_token`、`use_production_token` 和 `gray_validation_receipt` 必须保持默认值。

## 2. 正式切换

先停止 GeminiBot，确保 SQLite WAL 已刷盘并释放正式 Telegram Token：

```bash
systemctl stop gemini-tg-bot
```

先执行只读迁移预演：

```bash
target/release/migrate_gemini ../gemini_tg_bot/data
```

确认数量合理后正式迁移；命令会先备份 RmioBot 目标库：

```bash
target/release/migrate_gemini ../gemini_tg_bot/data --apply
```

随后启动 RmioBot：

```toml
production_token = "正式 Bot Token"

[runtime]
mode = "production"
use_production_token = true
gray_validation_receipt = "GRAY_VALIDATED"
```

只有同时满足生产模式、正式 Token 非空、验收凭据精确匹配时进程才会使用正式 Token；
否则启动阶段直接失败。

```bash
systemctl start rmiobot
curl --fail http://127.0.0.1:8080/live
curl --fail http://127.0.0.1:8080/health
```

`/live` 表示进程存活；`/health` 只有初始化、数据库和 BotGuard rearm 完成后才返回 200。

## 3. 回滚

RmioBot 的迁移器不会修改 GeminiBot 旧库。切换失败时：

```bash
systemctl stop rmiobot
systemctl start gemini-tg-bot
```

不要让两个服务同时启动。RmioBot 的本地文件锁只防止 RmioBot 自身重复启动，无法锁住
Python GeminiBot。

## 4. systemd

`deploy/rmiobot.service.example` 是加固后的模板。部署时按实际路径修改
`WorkingDirectory`、`ExecStart`、`ReadWritePaths`，Token/API Key 放在权限为 `0600` 的
`/etc/rmiobot/rmiobot.env`，不要写入仓库或 systemd unit。
