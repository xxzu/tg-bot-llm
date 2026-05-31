"""
限流中间件模块
"""
import time
from collections import defaultdict

from aiogram import BaseMiddleware
from aiogram.types import TelegramObject


class ThrottlingMiddleware(BaseMiddleware):
    """消息限流中间件"""
    
    def __init__(self, spin: float = 1.0):
        self.spin = spin
        self.last_time = defaultdict(float)

    async def __call__(
        self,
        handler,
        event: TelegramObject,
        data: dict,
    ):
        # 仅对显式声明了 throttling_key 标志的处理器限流，
        # 避免误伤正常的连续命令调用。
        throttling_key = None
        wrapped = data.get("handler")
        if wrapped is not None and getattr(wrapped, "flags", None):
            throttling_key = wrapped.flags.get("throttling_key")
        if throttling_key is None:
            return await handler(event, data)

        user_id = event.from_user.id if hasattr(event, "from_user") else None
        if user_id:
            key = (throttling_key, user_id)
            current_time = time.time()
            if current_time - self.last_time[key] < self.spin:
                return
            self.last_time[key] = current_time
        return await handler(event, data)
