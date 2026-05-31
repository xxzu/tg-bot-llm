"""Wordcloud from recent cached group messages."""
from __future__ import annotations

import io
import re
from collections import Counter

from aiogram import Router
from aiogram.filters import Command
from aiogram.types import BufferedInputFile, Message

from middleware.message_cache import get_recent_messages

router = Router()

_STOP = frozenset(
    "的 了 是 在 我 有 和 就 不 人 都 一 一个 上 也 很 到 说 要 去 你 会 着 没有 看 好 自己 这".split()
)


def _tokenize(text: str) -> list[str]:
    text = re.sub(r"https?://\S+", "", text)
    text = re.sub(r"@\w+", "", text)
    words = re.findall(r"[\u4e00-\u9fff]{2,}|[a-zA-Z]{3,}", text)
    return [w for w in words if w not in _STOP]


def _freq_text(counter: Counter, top_n: int = 30) -> str:
    lines = ["<b>词频 Top {}</b>".format(top_n)]
    for word, cnt in counter.most_common(top_n):
        lines.append(f"{word}: {cnt}")
    return "\n".join(lines)


async def _render_wordcloud(counter: Counter) -> bytes | None:
    try:
        from wordcloud import WordCloud
    except ImportError:
        return None
    if not counter:
        return None
    wc = WordCloud(
        width=800,
        height=400,
        background_color="white",
        font_path=None,
        max_words=80,
    )
    img = wc.generate_from_frequencies(dict(counter))
    buf = io.BytesIO()
    img.to_image().save(buf, format="PNG")
    return buf.getvalue()


@router.message(Command("wordcloud"))
async def wordcloud_command(message: Message):
    if message.chat.type not in ("group", "supergroup"):
        await message.reply("此命令仅在群组中使用。")
        return
    rows = await get_recent_messages(message.chat.id, limit=200)
    if not rows:
        await message.reply("暂无足够消息缓存，请先让群友聊几句。")
        return
    counter: Counter = Counter()
    for row in rows:
        counter.update(_tokenize(row.get("text") or ""))
    if not counter:
        await message.reply("最近消息中没有可统计的词语。")
        return
    png = await _render_wordcloud(counter)
    if png:
        await message.answer_photo(
            BufferedInputFile(png, filename="wordcloud.png"),
            caption="最近 200 条消息词云",
        )
    await message.answer(_freq_text(counter))
