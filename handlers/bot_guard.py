"""群内机器人管控 handler（极薄）：检测新机器人入群 + /allowbot /unallowbot /listbots。

入群检测使用 ChatMemberUpdated（chat_member 更新），它独立于消息流，
不受「删除服务消息」影响，并能顺带捕获「被设为管理员」以提前取消计时。
注意：要收到 chat_member 更新，机器人必须是群管理员，且 allowed_updates 含
"chat_member"（由 dp.resolve_used_update_types() 因本 handler 自动包含）。
"""
from __future__ import annotations

import logging

from aiogram import Router
from aiogram.filters import Command
from aiogram.types import ChatMemberUpdated, Message

from config.settings import bot
from services.group_admin import group_admin
from services.group_admin.bot_guard import STATUS_PROMOTED, bot_guard
from utils.bot_cache import get_bot_info
from utils.command_parse import split_command
from utils.telegram_admin import require_group_admin, resolve_user_target

router = Router()
logger = logging.getLogger(__name__)

_ADMIN_STATUSES = ("administrator", "creator")
_PRESENT_STATUSES = ("member", "restricted")


@router.chat_member()
async def on_chat_member_update(event: ChatMemberUpdated):
    """检测机器人入群 / 被设为管理员 / 退群。"""
    chat = event.chat
    if chat.type not in ("group", "supergroup"):
        return

    new = event.new_chat_member
    user = new.user
    if not user.is_bot:
        return

    try:
        me = await get_bot_info(bot)
        if user.id == me.id:
            return  # 自身状态变化走 my_chat_member，不在此处理
    except Exception:
        pass

    old_status = event.old_chat_member.status
    new_status = new.status

    # 被设为管理员 → 提前放行
    if new_status in _ADMIN_STATUSES:
        await bot_guard.cancel_pending(chat.id, user.id, status=STATUS_PROMOTED)
        return

    # 退群 / 被移出 → 取消计时
    if new_status in ("left", "kicked"):
        await bot_guard.cancel_pending(chat.id, user.id, status="left")
        return

    # 新机器人入群（之前不在群 → 现在在群）
    if old_status in ("left", "kicked") and new_status in _PRESENT_STATUSES:
        username = user.username or user.first_name or ""
        await bot_guard.record_join(bot, chat.id, user.id, username)


# ----------------------------------------------------------- 命令辅助

async def _resolve_bot_target(message: Message, token: str):
    """解析机器人目标（数字 id 或 @username）。返回 (bot_id, username, err)。"""
    uid, user, err = await resolve_user_target(
        bot, message.chat.id, token, allow_reply_hint=False
    )
    if err:
        return None, None, (
            err.replace("该用户", "该机器人")
            .replace("user_id", "bot_id")
        )
    username = (user.username if user else None) or token.lstrip("@")
    return uid, username, None


@router.message(Command("allowbot"))
async def allowbot_command(message: Message):
    """将机器人加入本群白名单（永不自动禁言）。仅群管理员。"""
    chat_id = message.chat.id
    user_id = message.from_user.id
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("⚠️ 该命令仅在群组中可用。")
        return
    if not await require_group_admin(
        bot, group_admin, message, deny_text="❌ 仅群管理员可使用 /allowbot"
    ):
        return

    _cmd, parts = split_command(message.text)
    bot_id = None
    username = None
    if message.reply_to_message and message.reply_to_message.from_user:
        ru = message.reply_to_message.from_user
        bot_id = ru.id
        username = ru.username or ru.first_name
        if not ru.is_bot:
            await message.reply("⚠️ 回复的目标不是机器人。")
            return
    elif len(parts) > 1:
        bot_id, username, err = await _resolve_bot_target(message, parts[1])
        if err:
            await message.reply(err)
            return
    else:
        await message.reply(
            "用法：回复某机器人的消息后 <code>/allowbot</code>，或\n"
            "<code>/allowbot &lt;bot_id&gt;</code> / <code>/allowbot @username</code>"
        )
        return

    await bot_guard.add_whitelist(chat_id, bot_id, username or "", added_by=user_id)
    await bot_guard.cancel_pending(chat_id, bot_id, status="cleared")
    label = f"@{username}" if username and not str(username).isdigit() else f"<code>{bot_id}</code>"
    await message.reply(f"✅ 已将机器人 {label} 加入本群白名单，不再自动禁言。")


@router.message(Command("unallowbot"))
async def unallowbot_command(message: Message):
    """将机器人移出本群白名单。仅群管理员。"""
    chat_id = message.chat.id
    user_id = message.from_user.id
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("⚠️ 该命令仅在群组中可用。")
        return
    if not await require_group_admin(
        bot, group_admin, message, deny_text="❌ 仅群管理员可使用 /unallowbot"
    ):
        return

    _cmd, parts = split_command(message.text)
    bot_id = None
    if message.reply_to_message and message.reply_to_message.from_user:
        bot_id = message.reply_to_message.from_user.id
    elif len(parts) > 1:
        bot_id, _username, err = await _resolve_bot_target(message, parts[1])
        if err:
            await message.reply(err)
            return
    else:
        await message.reply(
            "用法：回复某机器人的消息后 <code>/unallowbot</code>，或\n"
            "<code>/unallowbot &lt;bot_id&gt;</code> / <code>/unallowbot @username</code>"
        )
        return

    removed = await bot_guard.remove_whitelist(chat_id, bot_id)
    if removed:
        await message.reply(f"✅ 已将机器人 <code>{bot_id}</code> 移出白名单。")
    else:
        await message.reply(f"ℹ️ 机器人 <code>{bot_id}</code> 不在白名单中。")


@router.message(Command("listbots"))
async def listbots_command(message: Message):
    """列出本群已知机器人及其状态（管理员？禁言？白名单？入群时间）。仅群管理员。"""
    chat_id = message.chat.id
    user_id = message.from_user.id
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("⚠️ 该命令仅在群组中可用。")
        return
    if not await group_admin.is_admin(bot, chat_id, user_id):
        await message.reply("❌ 仅群管理员可使用 /listbots")
        return

    # 汇总来源：管理员中的机器人 + 我们追踪过的入群机器人 + 白名单
    bot_ids: dict[int, dict] = {}

    try:
        admins = await bot.get_chat_administrators(chat_id)
    except Exception:
        admins = []
    for adm in admins:
        u = adm.user
        if u.is_bot:
            bot_ids.setdefault(u.id, {})["username"] = u.username or u.first_name

    whitelist = bot_guard.list_whitelist(chat_id)
    for bid, name in whitelist.items():
        bot_ids.setdefault(bid, {}).setdefault("username", name)
        bot_ids[bid]["whitelisted"] = True

    tracked = await bot_guard.list_pending_rows(chat_id)
    for row in tracked:
        bid = row["bot_id"]
        bot_ids.setdefault(bid, {})
        bot_ids[bid].setdefault("username", row["username"])
        bot_ids[bid]["join_time"] = row["join_time"]
        bot_ids[bid]["track_status"] = row["status"]

    if not bot_ids:
        await message.reply(
            "📭 暂未发现本群机器人。\n"
            "（注：Telegram 不提供「列出所有成员」接口，本列表仅含"
            "<b>管理员机器人</b>、<b>我见过入群的机器人</b>与<b>白名单</b>。）"
        )
        return

    me = await get_bot_info(bot)
    lines = [f"<b>🤖 本群机器人（{len(bot_ids)}）</b>\n"]
    for bid, info in bot_ids.items():
        name = info.get("username") or str(bid)
        label = f"@{name}" if name and not str(name).isdigit() else str(bid)
        flags = []
        if bid == me.id:
            flags.append("本机器人")
        # 实时成员状态
        try:
            member = await bot.get_chat_member(chat_id, bid)
            st = getattr(member, "status", "")
            if st in ("administrator", "creator"):
                flags.append("👑 管理员")
            elif st == "restricted" and not getattr(member, "can_send_messages", True):
                flags.append("🔇 已禁言")
            elif st in ("left", "kicked"):
                flags.append("已离群")
            else:
                flags.append("成员")
        except Exception:
            flags.append("状态未知")
        if info.get("whitelisted"):
            flags.append("✅ 白名单")
        jt = info.get("join_time")
        extra = f"，入群 {jt}" if jt else ""
        lines.append(f"• {label}（<code>{bid}</code>）：{' / '.join(flags)}{extra}")

    lines.append(
        "\n白名单：<code>/allowbot &lt;id|@user&gt;</code>；"
        "解禁：回复其消息或 <code>/unmute &lt;id&gt;</code>"
    )
    await message.reply("\n".join(lines), parse_mode="HTML")
