"""Coins commands: /coins, /buyrole."""
from __future__ import annotations

from aiogram import F, Router
from aiogram.filters import Command
from aiogram.types import Message

from config.settings import bot
from handlers.states import ChangeValueState
from models.database import get_or_create_user_data, model_storage_ids, save_user_data
from services.coins import buyrole_cost, get_balance, spend_coins

router = Router()


@router.message(Command("coins"))
async def coins_balance_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("此命令仅在群组中使用。")
        return
    bal = await get_balance(message.chat.id, message.from_user.id)
    await message.reply(f"🪙 你的喵喵币：<b>{bal}</b>")


@router.message(F.text.startswith("/buyrole"))
async def buyrole_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("此命令仅在群组中使用。")
        return
    cost = buyrole_cost()
    bal = await get_balance(message.chat.id, message.from_user.id)
    if bal < cost:
        await message.reply(f"🪙 喵喵币不足（需要 {cost}，当前 {bal}）。")
        return
    parts = (message.text or "").split(maxsplit=1)
    prompt = parts[1].strip() if len(parts) > 1 else ""
    if not prompt:
        await message.reply(
            f"用法：/buyrole 你的系统角色描述\n"
            f"花费 {cost} 喵喵币，为本群设定自定义系统角色。"
        )
        return
    ok = await spend_coins(message.chat.id, message.from_user.id, cost)
    if not ok:
        await message.reply("扣款失败，请稍后再试。")
        return
    storage_uid, storage_cid = model_storage_ids(
        message.from_user.id, message.chat.id, message.chat.type
    )
    settings = await get_or_create_user_data(storage_uid, storage_cid)
    settings.system_message = prompt
    await save_user_data(storage_uid, storage_cid)
    new_bal = await get_balance(message.chat.id, message.from_user.id)
    await message.reply(
        f"✅ 已花费 {cost} 喵喵币设定系统角色。\n"
        f"剩余：{new_bal}\n\n<i>{prompt[:200]}</i>"
    )
