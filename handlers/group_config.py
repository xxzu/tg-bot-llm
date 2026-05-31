"""Group /config inline panel for feature toggles."""
from __future__ import annotations

from aiogram import F, Router
from aiogram.filters import Command, CommandObject
from aiogram.types import CallbackQuery, InlineKeyboardButton, InlineKeyboardMarkup, Message

from config.settings import bot
from models.database import (
    get_or_create_user_data,
    model_storage_ids,
    save_user_data,
)
from models.group_config import (
    FEATURE_KEYS,
    FEATURE_LABELS,
    get_group_config,
    toggle_feature,
)
from services.group_admin import group_admin

router = Router()

# /prompt 清空人设的关键字
_PROMPT_RESET_WORDS = ("reset", "清空", "默认", "default")


def _config_keyboard(cfg) -> InlineKeyboardMarkup:
    rows = []
    for key in FEATURE_KEYS:
        val = getattr(cfg, key)
        icon = "✅" if val else "❌"
        label = FEATURE_LABELS.get(key, key)
        rows.append(
            [
                InlineKeyboardButton(
                    text=f"{icon} {label}",
                    callback_data=f"gcfg:{key}",
                )
            ]
        )
    return InlineKeyboardMarkup(inline_keyboard=rows)


def _config_text(cfg) -> str:
    lines = ["<b>本群功能配置</b>（仅群管理员可改）", ""]
    for key in FEATURE_KEYS:
        val = getattr(cfg, key)
        icon = "开启" if val else "关闭"
        lines.append(f"• {FEATURE_LABELS[key]}：{icon}")
    lines.append("\n点击按钮切换开关。")
    return "\n".join(lines)


@router.message(Command("config"))
async def config_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("此命令仅在群组中使用。")
        return
    chat_id = message.chat.id
    user_id = message.from_user.id
    if not await group_admin.is_admin(bot, chat_id, user_id):
        await message.reply("❌ 仅群管理员可使用 /config")
        return
    cfg = await get_group_config(chat_id)
    await message.answer(_config_text(cfg), reply_markup=_config_keyboard(cfg))


@router.message(Command("prompt"))
async def prompt_command(message: Message, command: CommandObject):
    """设置/查看本群人设（system_message）。仅群管理员可改。"""
    chat_type = message.chat.type
    if chat_type not in ("group", "supergroup"):
        await message.reply(
            "该命令用于设置「本群人设」，仅在群组中可用。\n"
            "私聊请使用 /menu 调整系统角色。"
        )
        return

    chat_id = message.chat.id
    user_id = message.from_user.id
    args = (command.args or "").strip()

    sid, scid = model_storage_ids(user_id, chat_id, chat_type)
    settings = await get_or_create_user_data(sid, scid)

    if not args:
        current = (settings.system_message or "").strip()
        if current:
            await message.reply(
                f"<b>本群当前人设：</b>\n<i>{current}</i>\n\n"
                "群管理员可用 <code>/prompt 新的人设</code> 修改，"
                "或 <code>/prompt reset</code> 恢复默认人设。"
            )
        else:
            await message.reply(
                "本群当前为<b>默认人设</b>。\n"
                "群管理员可用 <code>/prompt 新的人设</code> 自定义，"
                "或 <code>/prompt reset</code> 恢复默认。"
            )
        return

    # 修改人设需要群管理员权限
    if not await group_admin.is_admin(bot, chat_id, user_id):
        await message.reply("❌ 仅群管理员可修改本群人设。")
        return

    if args.lower() in _PROMPT_RESET_WORDS:
        settings.system_message = ""
        await save_user_data(sid, scid)
        await message.reply("✅ 已恢复本群<b>默认人设</b>。")
        return

    settings.system_message = args
    await save_user_data(sid, scid)
    await message.reply(f"✅ 本群人设已更新为：\n<i>{args}</i>")


@router.callback_query(F.data.startswith("gcfg:"))
async def config_toggle_callback(callback: CallbackQuery):
    if not callback.message:
        await callback.answer("无效操作", show_alert=True)
        return
    chat_id = callback.message.chat.id
    user_id = callback.from_user.id
    if callback.message.chat.type not in ("group", "supergroup"):
        await callback.answer("仅群组可用", show_alert=True)
        return
    if not await group_admin.is_admin(bot, chat_id, user_id):
        await callback.answer("需要群管理员权限", show_alert=True)
        return
    key = callback.data.split(":", 1)[1]
    if key not in FEATURE_KEYS:
        await callback.answer("未知配置项", show_alert=True)
        return
    cfg = await toggle_feature(chat_id, key)
    await callback.message.edit_text(
        _config_text(cfg),
        reply_markup=_config_keyboard(cfg),
    )
    await callback.answer(f"{FEATURE_LABELS[key]} 已{'开启' if getattr(cfg, key) else '关闭'}")
