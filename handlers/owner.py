"""Owner-only maintenance commands."""
from __future__ import annotations

from aiogram import Router
from aiogram.filters import Command
from aiogram.types import Message

from config.reload import reload_runtime_settings
from config.settings import OWNER_ID

router = Router()


@router.message(Command("reload"))
async def reload_command(message: Message):
    if message.from_user.id not in OWNER_ID:
        await message.answer("抱歉，您没有访问此机器人的权限。")
        return
    reloaded = reload_runtime_settings()
    if reloaded:
        await message.answer(
            "✅ 已热重载配置模块：\n" + "\n".join(f"• {m}" for m in reloaded)
            + "\n\n（TG_BOT_TOKEN 不会重载；部分已导入常量可能需重启才完全生效。）"
        )
    else:
        await message.answer("❌ 热重载失败，请查看日志。")
