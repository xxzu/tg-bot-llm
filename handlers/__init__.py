# Handlers module — Router 注册顺序影响匹配优先级（先注册先匹配）：
# commands → owner → group_config → quote/wordcloud/coins/slash → service_messages
# → bot_guard → agent_callbacks → callbacks → admin → messages（最后，通用 AI/spam）
from aiogram import Router

from handlers.commands import router as commands_router
from handlers.callbacks import router as callbacks_router
from handlers.messages import router as messages_router
from handlers.admin import router as admin_router
from handlers.group_config import router as group_config_router
from handlers.owner import router as owner_router
from handlers.quote import router as quote_router
from handlers.wordcloud import router as wordcloud_router
from handlers.coins import router as coins_router
from handlers.slash import router as slash_router
from handlers.service_messages import router as service_messages_router
from handlers.bot_guard import router as bot_guard_router
from handlers.agent_callbacks import router as agent_callbacks_router

# 创建主路由器
router = Router()

# 包含所有子路由器
router.include_router(commands_router)
router.include_router(owner_router)
router.include_router(group_config_router)
router.include_router(quote_router)
router.include_router(wordcloud_router)
router.include_router(coins_router)
router.include_router(slash_router)
router.include_router(service_messages_router)
router.include_router(bot_guard_router)
router.include_router(agent_callbacks_router)
router.include_router(callbacks_router)
router.include_router(admin_router)
router.include_router(messages_router)  # messages 放最后，因为它是通用处理器
