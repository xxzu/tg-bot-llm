"""Hot-reload env-backed settings without restarting the bot."""
from __future__ import annotations

import importlib
import logging
from typing import List

logger = logging.getLogger(__name__)

# Modules that read performance via `import config.performance as perf` at runtime
_RELOAD_CHAIN = (
    "config.performance",
    "config.group_image_moderation",
)


def reload_runtime_settings() -> List[str]:
    """
    Reload performance-related modules. Does NOT touch TG_BOT_TOKEN or bot instance.
    Returns list of reloaded module names.
    """
    reloaded: List[str] = []
    for mod_name in _RELOAD_CHAIN:
        try:
            mod = importlib.import_module(mod_name)
            importlib.reload(mod)
            reloaded.append(mod_name)
        except Exception:
            logger.exception("reload failed: %s", mod_name)
    return reloaded
