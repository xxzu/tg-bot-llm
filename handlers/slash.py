"""Light slash RP: /摸 @user."""
from __future__ import annotations

import re

from aiogram import F, Router
from aiogram.types import Message

router = Router()

_RP_TEMPLATES = {
    "摸": "{actor} 轻轻摸了摸 {target} 的头～",
}


@router.message(F.text.regexp(r"^/(摸|拍|抱)(\s|@|$)"))
async def slash_rp_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        return
    text = (message.text or "").strip()
    m = re.match(r"^/(摸|拍|抱)\s*(.*)$", text)
    if not m:
        return
    action, rest = m.group(1), (m.group(2) or "").strip()
    actor = message.from_user.first_name or "某人"
    target = rest or "空气"
    if message.entities:
        for ent in message.entities:
            if ent.type == "text_mention" and ent.user:
                target = ent.user.first_name or "TA"
                break
    if action == "摸":
        reply = _RP_TEMPLATES["摸"].format(actor=actor, target=target)
    elif action == "拍":
        reply = f"{actor} 拍了拍 {target}"
    else:
        reply = f"{actor} 抱了抱 {target} 🤗"
    await message.reply(reply)
