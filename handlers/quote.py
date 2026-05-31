"""Quote commands: /q, /qrand, /qlist."""
from __future__ import annotations

from aiogram import Router
from aiogram.filters import Command
from aiogram.types import Message

from services.quotes import add_quote, list_quotes_brief, quote_count, random_quote

router = Router()


@router.message(Command("q"))
async def save_quote_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        return
    reply = message.reply_to_message
    if not reply:
        await message.reply("请回复要收录的消息，再发送 /q")
        return
    text = (reply.text or reply.caption or "").strip()
    if not text:
        await message.reply("该消息没有可收录的文本。")
        return
    author = reply.from_user
    qid = await add_quote(
        message.chat.id,
        text,
        author_id=author.id if author else None,
        author_name=(author.first_name or author.username or "") if author else "",
    )
    await message.reply(f"✅ 已收录语录 #{qid}")


@router.message(Command("qrand"))
async def random_quote_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        return
    q = await random_quote(message.chat.id)
    if not q:
        await message.reply("本群还没有语录，用 /q 回复消息收录吧。")
        return
    author = q.get("author_name") or "匿名"
    await message.reply(f"📜 <b>{author}</b>\n\n{q['text']}")


@router.message(Command("qlist"))
async def list_quotes_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        return
    total = await quote_count(message.chat.id)
    if total == 0:
        await message.reply("本群还没有语录。")
        return
    recent = await list_quotes_brief(message.chat.id, limit=5)
    lines = [f"本群共 {total} 条语录，最近 {len(recent)} 条："]
    for item in recent:
        preview = (item["text"] or "")[:40]
        if len(item["text"] or "") > 40:
            preview += "…"
        author = item.get("author_name") or "匿名"
        lines.append(f"#{item['id']} {author}: {preview}")
    await message.reply("\n".join(lines))
