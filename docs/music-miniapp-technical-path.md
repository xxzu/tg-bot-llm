# Rmio Music 极简版技术路径

## 1. 统计口径

- `play_start`：用户打开播放器并开始播放。
- **有效播放**：同一播放会话累计播放至少 10 秒。
- **完播**：累计播放达到歌曲时长的 80%。
- **独立听众**：按 `chat_id + song_id + telegram_user_id` 去重。
- 同一用户、同一首歌在 30 秒内重新打开，合并为一个播放会话。
- Telegram 原生音频按钮的播放无法被 Bot 感知，不计入统计；消息浏览数也不等于播放数。

## 2. 首版用户流程

1. Bot 收到或发送一条 `audio` 消息，使用 `file_unique_id` 建立歌曲记录。
2. Bot 在歌曲卡片下附加 `▶ 在播放器中收听` Web App 按钮。
3. Mini App 从启动参数取得 `chat_id`、`song_id`，把 Telegram `initData` 交给后端校验。
4. 播放器每 10 秒发送一次心跳，暂停、切歌、关闭和播放结束时补发最终进度。
5. `/musicstats` 展示群排行榜；回复歌曲使用 `/songstats` 查看单曲统计。

## 3. 服务结构

```text
Telegram
  └─ RmioBot / teloxide
       ├─ 注册歌曲、生成 Web App 按钮
       └─ /musicstats、/songstats

HTTPS
  ├─ /music/                 Mini App 静态页面
  ├─ /api/music/session      创建播放会话并校验 initData
  ├─ /api/music/progress     上报累计播放时间
  ├─ /api/music/stats        群榜/单曲统计
  └─ /api/music/audio/:id    鉴权后的音频流，支持 Range

SQLite
  ├─ music_songs
  ├─ music_play_sessions
  └─ music_daily_stats（数据增长后再增加）
```

首版可直接复用 RmioBot 服务器、Tokio 运行时和 SQLite。静态页面由 Caddy 或 Nginx
托管，Rust 进程只提供 API 和音频代理。

## 4. 最小数据表

### `music_songs`

`id, telegram_file_id, file_unique_id, title, performer, duration_sec, created_at`

### `music_play_sessions`

`id, chat_id, song_id, user_id, started_at, last_seen_at, listened_sec, completed`

对 `(chat_id, song_id, user_id, started_at)` 建索引；所有排行榜必须带 `chat_id`
过滤，防止不同群的数据串在一起。

## 5. 安全与真实性

- 后端必须验证 Telegram Mini App `initData` 的 HMAC 和有效期，不能相信前端传来的
  `user_id`。
- `listened_sec` 只能累加服务端认可的心跳间隔，单次增量设置上限。
- 会话 token 短时有效并绑定用户、群和歌曲，防止直接伪造统计 API。
- 音频接口支持 HTTP Range，否则拖动进度条和移动网络续传体验会很差。
- 管理员可删除异常记录，但排行榜查询只返回汇总数据，默认不公开个人逐次播放日志。

## 6. 分阶段落地

1. **原型阶段**：静态播放器、模拟歌曲和排行榜，不接真实 Telegram 文件。
2. **MVP**：歌曲注册、initData 校验、播放心跳、两条统计命令。
3. **上线阶段**：域名与 HTTPS、BotFather Web App 域名、音频 Range、限流和日志。
4. **后续增强**：个人周报、收藏、歌单；不在首版加入评论和推荐算法。

## 7. 预计工作量

- 静态可点击原型：0.5 天。
- MVP 后端与数据库：1–2 天。
- Telegram 接线、HTTPS、音频 Range 与部署验证：1–2 天。

小群首版不需要对象存储或独立数据库；只有服务器出口流量明显增长后，再把音频迁移到
兼容 S3 的对象存储。
