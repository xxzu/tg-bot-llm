"""Fetch URL content as markdown for agent webfetch tool."""
from __future__ import annotations

import logging
import re
from typing import Any, Dict, Optional
from urllib.parse import urlparse

import httpx

from config.performance import (
    AGENT_CRAWL_API_TIMEOUT,
    AGENT_CRAWL_API_TOKEN,
    AGENT_CRAWL_API_URL,
    WEBFETCH_MAX_CHARS,
    WEBFETCH_STATIC_MIN_CHARS,
    WEBFETCH_TIMEOUT_SEC,
)

logger = logging.getLogger(__name__)

_BLOCKED_SCHEMES = frozenset({"file", "javascript", "data", "ftp"})
_SPA_HINT_RE = re.compile(r"#/|/__next|/_next/|/app/|angular|vue\.js|_nuxt", re.I)
_DEFAULT_UA = (
    "Mozilla/5.0 (compatible; GeminiTGBot/1.0; +https://github.com/)"
)


def _validate_url(url: str) -> tuple[str, Optional[str]]:
    raw = (url or "").strip()
    if not raw:
        return raw, "URL 为空"
    parsed = urlparse(raw)
    scheme = (parsed.scheme or "").lower()
    if scheme in _BLOCKED_SCHEMES:
        return raw, f"不允许的 URL scheme: {scheme}"
    if scheme not in ("http", "https"):
        return raw, "URL 必须以 http:// 或 https:// 开头"
    if not parsed.netloc:
        return raw, "URL 缺少主机名"
    return raw, None


def _is_telegram_url(url: str) -> bool:
    host = (urlparse(url).netloc or "").lower()
    return host in ("t.me", "telegram.me", "www.t.me", "www.telegram.me")


def _looks_spa_heavy(url: str) -> bool:
    if "#" in url and not url.rstrip("/").endswith("#"):
        return True
    return bool(_SPA_HINT_RE.search(url))


def _truncate(text: str) -> str:
    if len(text) <= WEBFETCH_MAX_CHARS:
        return text
    return text[:WEBFETCH_MAX_CHARS] + "\n\n[内容已截断]"


def _extract_static(html: str, url: str) -> tuple[str, str]:
    title = ""
    content = ""
    try:
        import trafilatura

        metadata = trafilatura.extract_metadata(html)
        if metadata and metadata.title:
            title = metadata.title.strip()
        extracted = trafilatura.extract(
            html,
            url=url,
            include_comments=False,
            include_tables=True,
            output_format="markdown",
        )
        if extracted:
            content = extracted.strip()
    except ImportError:
        logger.warning("trafilatura not installed, using bs4 fallback")
    except Exception:
        logger.exception("trafilatura extract failed for %s", url)

    if len(content) >= WEBFETCH_STATIC_MIN_CHARS:
        return title, content

    try:
        from bs4 import BeautifulSoup

        soup = BeautifulSoup(html, "html.parser")
        if not title and soup.title and soup.title.string:
            title = soup.title.string.strip()
        for tag in soup(["script", "style", "nav", "footer", "aside", "noscript"]):
            tag.decompose()
        main = soup.find("main") or soup.find("article") or soup.body
        if main:
            fallback = main.get_text("\n", strip=True)
        else:
            fallback = soup.get_text("\n", strip=True)
        if len(fallback) > len(content):
            content = fallback
    except ImportError:
        if not content:
            content = re.sub(r"<[^>]+>", " ", html)
            content = re.sub(r"\s+", " ", content).strip()
    except Exception:
        logger.exception("bs4 fallback failed for %s", url)

    return title, content.strip()


async def _fetch_static(url: str) -> Dict[str, Any]:
    headers = {"User-Agent": _DEFAULT_UA, "Accept": "text/html,application/xhtml+xml"}
    try:
        async with httpx.AsyncClient(
            timeout=WEBFETCH_TIMEOUT_SEC,
            follow_redirects=True,
        ) as client:
            resp = await client.get(url, headers=headers)
    except httpx.TimeoutException:
        return {"url": url, "title": "", "content": "", "method": "static", "error": "请求超时"}
    except httpx.HTTPError as e:
        return {"url": url, "title": "", "content": "", "method": "static", "error": str(e)}

    if resp.status_code == 403:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "static",
            "error": "HTTP 403 禁止访问",
        }
    if resp.status_code >= 400:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "static",
            "error": f"HTTP {resp.status_code}",
        }

    ctype = (resp.headers.get("content-type") or "").lower()
    if "text/html" not in ctype and "application/xhtml" not in ctype and ctype:
        snippet = resp.text[:2000] if resp.text else ""
        return {
            "url": url,
            "title": "",
            "content": _truncate(snippet),
            "method": "static",
            "error": None,
        }

    title, content = _extract_static(resp.text, url)
    return {
        "url": str(resp.url),
        "title": title,
        "content": _truncate(content),
        "method": "static",
        "error": None if content else "未能提取正文",
    }


async def _fetch_crawl_api(url: str) -> Dict[str, Any]:
    base = (AGENT_CRAWL_API_URL or "").rstrip("/")
    if not base:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": "未配置 AGENT_CRAWL_API_URL",
        }

    endpoint = f"{base}/crawl"
    payload = {
        "urls": [url],
        "browser_config": {"headless": True},
        "crawler_config": {
            "word_count_threshold": 10,
            "excluded_tags": ["nav", "footer", "aside", "script", "style"],
        },
    }
    headers = {"Content-Type": "application/json"}
    if AGENT_CRAWL_API_TOKEN:
        headers["Authorization"] = f"Bearer {AGENT_CRAWL_API_TOKEN}"

    try:
        async with httpx.AsyncClient(timeout=AGENT_CRAWL_API_TIMEOUT) as client:
            resp = await client.post(endpoint, json=payload, headers=headers)
    except httpx.TimeoutException:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": "Crawl API 请求超时",
        }
    except httpx.HTTPError as e:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": str(e),
        }

    if resp.status_code == 408:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": "Crawl API 超时 (408)",
        }

    try:
        data = resp.json()
    except Exception:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": f"Crawl API 返回非 JSON (HTTP {resp.status_code})",
        }

    results = data.get("results") or []
    if not data.get("success") and results:
        err = results[0].get("error_message") or data.get("error") or "Crawl API 失败"
        return {"url": url, "title": "", "content": "", "method": "crawl_api", "error": err}
    if not results:
        return {
            "url": url,
            "title": "",
            "content": "",
            "method": "crawl_api",
            "error": "Crawl API 无结果",
        }

    item = results[0]
    md = item.get("markdown") or {}
    content = (md.get("raw_markdown") or md.get("fit_markdown") or "").strip()
    title = (item.get("metadata") or {}).get("title") or ""
    if not content:
        return {
            "url": url,
            "title": title,
            "content": "",
            "method": "crawl_api",
            "error": "Crawl API 返回空内容",
        }
    return {
        "url": item.get("url") or url,
        "title": title,
        "content": _truncate(content),
        "method": "crawl_api",
        "error": None,
    }


async def fetch_url(url: str) -> Dict[str, Any]:
    """
    Fetch page content as markdown.
    Returns {url, title, content, method, error?}.
    """
    normalized, err = _validate_url(url)
    if err:
        return {"url": normalized or url, "title": "", "content": "", "method": "none", "error": err}

    if _is_telegram_url(normalized):
        return {
            "url": normalized,
            "title": "",
            "content": "",
            "method": "none",
            "error": (
                "t.me / telegram.me 链接暂不支持抓取（kmua 使用 Pyrogram 拉取消息，本 bot 未实现）。"
                "请改用 websearch 查找公开信息，或请用户提供截图/原文。"
            ),
        }

    crawl_configured = bool((AGENT_CRAWL_API_URL or "").strip())
    spa_heavy = _looks_spa_heavy(normalized)

    static_result: Optional[Dict[str, Any]] = None
    if not spa_heavy or not crawl_configured:
        static_result = await _fetch_static(normalized)
        content_len = len(static_result.get("content") or "")
        if (
            static_result.get("error") is None
            and content_len >= WEBFETCH_STATIC_MIN_CHARS
            and not spa_heavy
        ):
            return static_result

    if crawl_configured:
        crawl_result = await _fetch_crawl_api(normalized)
        crawl_len = len(crawl_result.get("content") or "")
        static_len = len((static_result or {}).get("content") or "")
        if crawl_len >= static_len and crawl_result.get("error") is None:
            return crawl_result
        if static_result and static_len > 0:
            return static_result
        return crawl_result

    if static_result:
        return static_result

    return {
        "url": normalized,
        "title": "",
        "content": "",
        "method": "static",
        "error": "抓取失败且未配置 AGENT_CRAWL_API_URL",
    }
