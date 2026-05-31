"""
对话性能相关配置（可通过 .env 覆盖）
"""
import os

# 群聊短回复场景下的输出 token 上限（显著缩短生成时间）
CHAT_MAX_OUTPUT_TOKENS = int(os.getenv("CHAT_MAX_OUTPUT_TOKENS", "768"))

# OpenRouter 专用（免费模型排队/限流时更宜压低；默认 512）
OPENROUTER_MAX_OUTPUT_TOKENS = int(
    os.getenv("OPENROUTER_MAX_OUTPUT_TOKENS", "512")
)
# OpenRouter 路由：latency | throughput | price（见 openrouter.ai 文档）
OPENROUTER_PROVIDER_SORT = os.getenv("OPENROUTER_PROVIDER_SORT", "latency").strip()
OPENROUTER_API_RETRIES = int(os.getenv("OPENROUTER_API_RETRIES", "2"))

# 1=关闭 NVIDIA 深度思考（群聊强烈建议开启）
NVIDIA_DISABLE_THINKING = os.getenv("NVIDIA_DISABLE_THINKING", "1").strip() not in (
    "0",
    "false",
    "False",
)

# 流式回复时编辑 Telegram 消息的最小间隔（秒）；首包不受此限制
STREAM_EDIT_INTERVAL_SEC = float(os.getenv("STREAM_EDIT_INTERVAL_SEC", "0.35"))

# LLM 硬超时：非流式 chat 整体超时；流式仅约束等待「首个 token」的时长
CHAT_TIMEOUT_SEC = float(os.getenv("CHAT_TIMEOUT_SEC", "45"))
STREAM_FIRST_TOKEN_TIMEOUT_SEC = float(os.getenv("STREAM_FIRST_TOKEN_TIMEOUT_SEC", "20"))
# 工具调用（function calling）通常更慢，单独给更宽松的超时
CHAT_TOOLS_TIMEOUT_SEC = float(os.getenv("CHAT_TOOLS_TIMEOUT_SEC", "60"))

# 限流：同一用户两次 handler 最小间隔（秒）
THROTTLE_SPIN_SEC = float(os.getenv("THROTTLE_SPIN_SEC", "1.0"))

# Follow-up 续聊：bot 回复后窗口内同用户可免 @ 续聊
FOLLOW_UP_WINDOW_SEC = float(os.getenv("FOLLOW_UP_WINDOW_SEC", "300"))
FOLLOW_UP_MAX_USER_TURNS = int(os.getenv("FOLLOW_UP_MAX_USER_TURNS", "3"))

# 小模型相关性判断（续聊收紧器，默认关闭）
SMALL_MODEL_ID = os.getenv("SMALL_MODEL_ID", "")  # 空=回退主模型
SMALL_MODEL_TIMEOUT_SEC = float(os.getenv("SMALL_MODEL_TIMEOUT_SEC", "6"))
FOLLOW_UP_LLM_JUDGE = os.getenv("FOLLOW_UP_LLM_JUDGE", "0").strip() not in (
    "0",
    "false",
    "False",
)

# 历史压缩：保留最近 N 条完整消息，更早的合并为摘要
HISTORY_KEEP_RECENT = int(os.getenv("HISTORY_KEEP_RECENT", "8"))
HISTORY_COMPRESS_ENABLED = os.getenv("HISTORY_COMPRESS_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)

# 流式长文：超过阈值时分多条发送（首条仍走占位编辑）
STREAM_SPLIT_THRESHOLD = int(os.getenv("STREAM_SPLIT_THRESHOLD", "2000"))

# typing action 保活间隔（秒）
TYPING_KEEPALIVE_INTERVAL_SEC = float(os.getenv("TYPING_KEEPALIVE_INTERVAL_SEC", "4.0"))

# 同一用户在本群累计「广告警告」达此次数后踢出/封禁（默认 3，每次命中先发警告）
SPAM_BAN_THRESHOLD = int(os.getenv("SPAM_BAN_THRESHOLD", "3"))
# 广告警告满额后的处置：kick=踢出可再加群，ban=封禁
SPAM_ESCALATE_ACTION = os.getenv("SPAM_ESCALATE_ACTION", "kick").strip().lower()

# 群聊使用 OpenAI function calling 执法（替代 @@MOD 文本协议）
GROUP_MOD_TOOLS_ENABLED = os.getenv("GROUP_MOD_TOOLS_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)

# 贝叶斯广告识别（参考 bayes_spam_sniper）
BAYES_SPAM_ENABLED = os.getenv("BAYES_SPAM_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)
BAYES_SPAM_THRESHOLD = float(os.getenv("BAYES_SPAM_THRESHOLD", "0.94"))
BAYES_CHINESE_SPACE_THRESHOLD = float(os.getenv("BAYES_CHINESE_SPACE_THRESHOLD", "0.8"))
BAYES_SHORT_MESSAGE_WORD_THRESHOLD = int(os.getenv("BAYES_SHORT_MESSAGE_WORD_THRESHOLD", "3"))

# 是否对「其他机器人」发的消息做贝叶斯删帖（需 BotFather 关闭 privacy / 允许收机器人消息）
MODERATE_OTHER_BOT_MESSAGES = os.getenv("MODERATE_OTHER_BOT_MESSAGES", "1").strip() not in (
    "0",
    "false",
    "False",
)

# 群聊 AI 回复总开关（可被 /config  per-chat 关闭）
GROUP_AI_REPLY_ENABLED = os.getenv("GROUP_AI_REPLY_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)

# Agent 通用工具（websearch / 群历史 / ask_user）
AGENT_TOOLS_ENABLED = os.getenv("AGENT_TOOLS_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)

# 消息缓存
MESSAGE_CACHE_MAX_PER_CHAT = int(os.getenv("MESSAGE_CACHE_MAX_PER_CHAT", "500"))
MESSAGE_CACHE_RETENTION_DAYS = int(os.getenv("MESSAGE_CACHE_RETENTION_DAYS", "7"))

# Help 群聊自删延迟（秒）
HELP_GROUP_DELETE_SEC = int(os.getenv("HELP_GROUP_DELETE_SEC", "120"))

# Coins
COINS_AWARD_CHANCE = float(os.getenv("COINS_AWARD_CHANCE", "0.02"))
COINS_AWARD_MIN = int(os.getenv("COINS_AWARD_MIN", "1"))
COINS_AWARD_MAX = int(os.getenv("COINS_AWARD_MAX", "3"))
COINS_BUYROLE_COST = int(os.getenv("COINS_BUYROLE_COST", "50"))
# 同一用户（按群）两次「中奖」最小间隔（秒），防刷屏 / 防通胀；默认 5 分钟一次
COINS_AWARD_COOLDOWN_SEC = float(os.getenv("COINS_AWARD_COOLDOWN_SEC", "300"))
# 中奖时是否发送轻量通知（1=开）
COINS_NOTIFY = os.getenv("COINS_NOTIFY", "1").strip() not in ("0", "false", "False")
# 中奖通知自删延迟（秒）；0=不自删
COINS_NOTICE_AUTODELETE_SEC = int(os.getenv("COINS_NOTICE_AUTODELETE_SEC", "20"))

# Agent tools
WEBSEARCH_ENABLED = os.getenv("WEBSEARCH_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)
WEBFETCH_ENABLED = os.getenv("WEBFETCH_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)
WEBSEARCH_MAX_RESULTS = int(os.getenv("WEBSEARCH_MAX_RESULTS", "5"))
ASK_USER_TIMEOUT_SEC = float(os.getenv("ASK_USER_TIMEOUT_SEC", "60"))
WEBFETCH_MAX_CHARS = int(os.getenv("WEBFETCH_MAX_CHARS", "32000"))
WEBFETCH_TIMEOUT_SEC = float(os.getenv("WEBFETCH_TIMEOUT_SEC", "20"))
WEBFETCH_STATIC_MIN_CHARS = int(os.getenv("WEBFETCH_STATIC_MIN_CHARS", "200"))
AGENT_CRAWL_API_URL = os.getenv("AGENT_CRAWL_API_URL", "").strip()
AGENT_CRAWL_API_TOKEN = os.getenv("AGENT_CRAWL_API_TOKEN", "").strip()
AGENT_CRAWL_API_TIMEOUT = float(os.getenv("AGENT_CRAWL_API_TIMEOUT", "30"))

# 群内机器人管控（anti-ad-bot）：新机器人入群后未在宽限期内被设为管理员则自动禁言
BOT_GUARD_ENABLED = os.getenv("BOT_GUARD_ENABLED", "1").strip() not in (
    "0",
    "false",
    "False",
)
# 宽限期（秒）：从机器人入群到必须被设为群管理员的时间，超时仍非管理员则禁言（默认 5 分钟）
BOT_GUARD_GRACE_SEC = int(os.getenv("BOT_GUARD_GRACE_SEC", "300"))
