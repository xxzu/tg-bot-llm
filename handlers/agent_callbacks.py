"""Callbacks for agent tools (ask_user)."""
from __future__ import annotations

from aiogram import F, Router
from aiogram.types import CallbackQuery

from services.agent_tools import resolve_ask_user_callback

router = Router()


@router.callback_query(F.data.startswith("ask:"))
async def ask_user_callback(callback: CallbackQuery):
    parts = (callback.data or "").split(":")
    if len(parts) != 3:
        await callback.answer("无效请求", show_alert=True)
        return
    _, req_id, idx_str = parts
    try:
        idx = int(idx_str)
    except ValueError:
        await callback.answer("无效选项", show_alert=True)
        return
    answer = resolve_ask_user_callback(req_id, idx, 4)
    if answer is None:
        await callback.answer("该问题已过期或已回答", show_alert=True)
        return
    label = callback.message.reply_markup.inline_keyboard[idx][0].text if callback.message else answer
    await callback.answer(f"已选择：{label}")
    if callback.message:
        await callback.message.edit_reply_markup(reply_markup=None)
