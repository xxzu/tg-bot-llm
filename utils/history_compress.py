"""对话历史压缩：保留最近 N 条，旧消息合并为 summary。"""
from __future__ import annotations

from typing import List


def _truncate(text: str, limit: int = 120) -> str:
    text = (text or "").replace("\n", " ").strip()
    if len(text) <= limit:
        return text
    return text[: limit - 1] + "…"


def compress_messages(
    messages: List[dict],
    *,
    keep_recent: int,
) -> List[dict]:
    """
    若 messages 长度 <= keep_recent，原样返回。
    否则保留最近 keep_recent 条，更早的合并为一条 assistant 风格的摘要占位。
    """
    if len(messages) <= keep_recent:
        return list(messages)

    old = messages[: -keep_recent]
    recent = messages[-keep_recent:]

    parts: list[str] = []
    for msg in old:
        role = msg.get("role", "user")
        content = _truncate(str(msg.get("content", "")))
        if not content:
            continue
        label = "用户" if role == "user" else "喵喵"
        parts.append(f"{label}: {content}")

    if not parts:
        return list(recent)

    summary = "；".join(parts[-20:])
    if len(old) > 20:
        summary = f"（共 {len(old)} 条更早对话）" + summary

    compressed = [
        {
            "role": "assistant",
            "content": f"[此前对话摘要] {summary}",
        }
    ]
    return compressed + list(recent)
