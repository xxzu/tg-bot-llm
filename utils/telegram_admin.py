"""群管共享：目标解析、权限检查、展示格式化。"""
from __future__ import annotations

from typing import Optional, Tuple

from aiogram import Bot
from aiogram.types import Message, User

from utils.command_parse import split_command, target_from_reply


async def fetch_chat_member_user(
    bot: Bot, chat_id: int, uid: int
) -> Optional[User]:
    """尝试拿到完整 User 对象（含 is_bot）；拿不到返回 None。"""
    try:
        member = await bot.get_chat_member(chat_id, uid)
        return member.user
    except Exception:
        return None


async def resolve_user_target(
    bot: Bot,
    chat_id: int,
    token: str,
    *,
    allow_reply_hint: bool = True,
) -> Tuple[Optional[int], Optional[User], Optional[str]]:
    """
    解析 user_id 或 @username 目标。
    返回 (target_id, user_or_None, error_text_or_None)。
    """
    token = token.strip()

    if token.startswith("@"):
        try:
            chat = await bot.get_chat(token)
        except Exception:
            hint = (
                "请改为<b>回复该用户的消息</b>，或使用数字 <code>user_id</code>。"
                if allow_reply_hint
                else "请改用数字 <code>user_id</code>。"
            )
            return None, None, (
                f"⚠️ 无法解析用户名 {token}（该用户可能从未与机器人交互，"
                f"Telegram 无法由 @用户名直接定位 id）。\n{hint}"
            )
        uid = chat.id
        return uid, await fetch_chat_member_user(bot, chat_id, uid), None

    raw = token.lstrip("+")
    if raw.isdigit() or (raw.startswith("-") and raw[1:].isdigit()):
        uid = int(raw)
        return uid, await fetch_chat_member_user(bot, chat_id, uid), None

    return None, None, (
        f"⚠️ 无法识别目标「{token}」。\n"
        "用法：回复消息后执行命令，或使用 <code>user_id</code> / <code>@username</code>。"
    )


async def resolve_command_target(
    bot: Bot,
    message: Message,
    token: str | None = None,
    *,
    allow_reply_hint: bool = True,
) -> Tuple[Optional[int], Optional[User], Optional[str]]:
    """优先回复消息，否则解析 token。"""
    uid, user = target_from_reply(message)
    if uid is not None:
        return uid, user, None
    if token:
        return await resolve_user_target(
            bot, message.chat.id, token, allow_reply_hint=allow_reply_hint
        )
    return None, None, None


def format_target_label(user: User | None, uid: int) -> str:
    """统一展示封禁/禁言对象（区分真人/机器人）。"""
    if user is not None:
        name = user.username or user.first_name or str(uid)
        prefix = "🤖 机器人 " if user.is_bot else "👤 "
        display = f"@{name}" if user.username else name
        return f"{prefix}{display}（<code>{uid}</code>）"
    return f"用户 <code>{uid}</code>"


async def require_group_admin(
    bot: Bot,
    group_admin,
    message: Message,
    *,
    deny_text: str = "❌ 您没有管理员权限",
) -> bool:
    """检查发送者是否为群管理员；否时自动回复并返回 False。"""
    chat_id = message.chat.id
    user_id = message.from_user.id if message.from_user else 0
    if not await group_admin.is_admin(bot, chat_id, user_id):
        await message.reply(deny_text)
        return False
    return True


async def require_bot_admin(
    bot: Bot,
    group_admin,
    message: Message,
    *,
    deny_text: str = "❌ 机器人不是群管理员，无法执行此操作。请先授予机器人相应权限。",
) -> bool:
    """检查机器人是否为群管理员；否时自动回复并返回 False。"""
    chat_id = message.chat.id
    if not await group_admin.is_bot_admin(bot, chat_id):
        await message.reply(deny_text)
        return False
    return True


async def ensure_group_admin_db(group_admin) -> None:
    """懒初始化 group_admin 数据库（handler 内常用）。"""
    if not group_admin.async_init_done:
        await group_admin.init_db()


def parse_command(message: Message) -> Tuple[str, list[str]]:
    """从 Message 提取 command 与 args。"""
    return split_command(message.text)
