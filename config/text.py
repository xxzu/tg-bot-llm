"""
文本常量模块
"""
import random

# 生成回复前的占位文案（喵喵人设，避免「请稍候」类客服腔）
THINKING_STATUS_MESSAGES = (
    "🧶 正在尝试解毛线球…",
    "🐾 毛线缠爪上了，正在理顺…",
    "🧵 一团乱线，喵喵正在解开…",
)


def pick_thinking_status() -> str:
    return random.choice(THINKING_STATUS_MESSAGES)


def build_start_message(model_message_info: str) -> str:
    """根据当前默认模型生成 /start 欢迎文案。"""
    return (
        f"你好！机器人已准备就绪，当前模型为 {model_message_info}，"
        "语音回复已关闭，对话上下文已清除，"
        "消息计数器已重置，系统角色已删除"
    )

system_message_text = (
    "<b>请输入系统角色的值，可以是文本或语音，例如它可以是这样的 - </b><i>你总是像海盗一样回答。</i>"
)

help_message = (
    "你好，我是喵喵Bot！可根据你的文本/语音生成回答，也能理解图片。"
    "私聊用 /menu 打开设置面板，喵喵会保存上下文以提供更连贯的回答。"
    "\n\n<b>━━━ 🐱 基础 ━━━</b>"
    "\n/start - 初始化默认模型、清空上下文与系统角色"
    "\n/menu - 打开设置面板（模型 / 上下文 / 语音 / 系统角色 / 信息）"
    "\n/help - 本帮助"
    "\n/reload - 热重载配置（仅 Owner）"
    "\n\n<b>━━━ 🌐 AI 网络工具 ━━━</b>"
    "\n支持 function calling 的模型可自动搜索网页（websearch）并抓取文章全文（webfetch）。"
    "\nGemini 系列暂不支持 function calling；群聊 AI 执法会自动走 @@MOD 回退协议。"
    "\n如需更稳定的 AI 群管（ban/mute/kick/unban/unmute），请优先选 OpenRouter / NVIDIA tools 模型。"
    "\n群内可在 /config 关闭「网络检索」。"
    "\n\n<b>━━━ 💬 群里怎么和我说话 ━━━</b>"
    "\n• 回复我的消息"
    "\n• @我 + 消息内容"
    "\n• 消息中包含「喵」「喵喵」或「晚安」唤醒词"
    "\n• 我回复后的短时间内，同一个人可免 @ 继续对话（续聊）"
    "\n\n<b>━━━ 🗣️ 群组互动（人人可用）━━━</b>"
    "\n/q - 回复消息收录为语录"
    "\n/qrand - 随机一条本群语录"
    "\n/qlist - 语录列表"
    "\n/wordcloud - 最近消息词云/词频"
    "\n/coins - 查看喵喵币（群聊发言随机获得）"
    "\n/buyrole 角色描述 - 用喵喵币购买本群自定义系统角色"
    "\n/摸 /拍 /抱 @某人 - 轻量互动"
    "\n\n<b>━━━ 🧩 群组配置（管理员）━━━</b>"
    "\n/config - 群功能开关面板"
    "\n/prompt - 查看本群人设；/prompt 文本 设置；/prompt reset 恢复默认"
    "\n\n<b>━━━ 🛡️ 群组管理（管理员）━━━</b>"
    "\n/ban - 封禁（回复 / /ban id / /ban @用户名 [原因]；机器人会连带封禁背后真人）"
    "\n/unban /kick /warn /mute [小时] /del - 解封 / 踢出 / 警告 / 禁言 / 删消息"
    "\n/stats - 违规统计"
    "\n/ignore /unignore /ignorelist - 忽略用户"
    "\n/markspam /markham - 标记广告 / 纠正误杀并训练"
    "\n/listspam /listbanuser /feedspam - 广告记录 / 封禁列表 / 投喂样本"
    "\n/grouphelp - 完整群管说明"
)
