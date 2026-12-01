"""
TylluanNexus Deep Web Research Guild — research over open sources without API keys.

Uses:
    - guilds.core.websearch (Wikipedia, OpenAlex, arXiv, Crossref, StackExchange; own SearXNG)
    - httpx for page fetching with HTML parsing
    - Research synthesis: search + fetch top results + structured summary

It does not read the result pages of any search engine.

Status: operational
"""

import asyncio
import html.parser
import json
import logging
import os
import re
import sys
from typing import Optional

from mcp.server.fastmcp import FastMCP

from guilds.core import websearch as open_search
from guilds.core.utils import flag_untrusted_content

mcp = FastMCP("tylluan-deep-web-research")

_MAX_RESULTS = 20


# ── HTML text extractor ─────────────────────────────────────────────────────

class _TextExtractor(html.parser.HTMLParser):
    """Strip HTML tags, extract clean text."""

    def __init__(self):
        super().__init__()
        self._text: list[str] = []
        self._skip = False

    def handle_starttag(self, tag, attrs):
        if tag in ("script", "style", "noscript"):
            self._skip = True

    def handle_endtag(self, tag):
        if tag in ("script", "style", "noscript"):
            self._skip = False
        if tag in ("p", "br", "div", "h1", "h2", "h3", "h4", "li"):
            self._text.append("\n")

    def handle_data(self, data):
        if not self._skip:
            self._text.append(data)

    def text(self) -> str:
        raw = "".join(self._text)
        return re.sub(r" {2,}", " ", raw).strip()


def _extract_html(html_content: str, max_chars: int = 6000) -> str:
    """Extract and clean text from HTML content."""
    parser = _TextExtractor()
    try:
        parser.feed(html_content)
    except Exception:  # silent-ok: parser HTML best-effort; el texto es un extra
        pass
    result = parser.text()
    # Collapse repeated newlines
    result = re.sub(r"\n{3,}", "\n\n", result)
    return result[:max_chars]


# ── Tools ───────────────────────────────────────────────────────────────────


@mcp.tool()
async def web_search(
    query: str,
    max_results: int = 8,
    region: str = "wt-wt",
    safesearch: str = "moderate",
    time_filter: str = "",
    intent: str = "",
) -> str:
    """Search open sources without API key (not the whole web).
    Use for: search web, buscar en internet, web search, find online,
    research topic, buscar noticias, find articles,
    investigar tema, buscar información web.

    Args:
        query: Search query.
        max_results: Maximum results to return (max 20).
        region: Region code; its first part picks the Wikipedia language (es-es = Spanish).
        safesearch: Accepted for compatibility; not used.
        time_filter: Accepted for compatibility; not used.
        intent: Natural language search intent.
    """
    wanted = (query or intent or "").strip()
    if not wanted:
        return "❌ Specify what to search."
    return await asyncio.to_thread(
        open_search.web_search,
        wanted,
        min(max_results, _MAX_RESULTS),
        lang=_wiki_lang(region),
    )


def _wiki_lang(region: str) -> str:
    code = (region or "").split("-")[0].lower()
    return code if len(code) == 2 and code != "wt" else "es"


@mcp.tool()
async def fetch_page(
    url: str,
    max_chars: int = 6000,
    intent: str = "",
) -> str:
    """Fetch and extract clean text from a URL.
    Use for: fetch page, read url, get content from link, extract text from website,
    leer página web, obtener contenido de url, descargar página, scrape page.

    Args:
        url: Full URL to fetch.
        max_chars: Maximum characters to return (default 6000).
        intent: Natural language description of what to find.
    """
    if not url.startswith(("http://", "https://")):
        # Try to prepend https:// if missing
        url = "https://" + url

    try:
        import httpx

        async with httpx.AsyncClient(
            timeout=20,
            follow_redirects=True,
            headers={
                "User-Agent": open_search.W.USER_AGENT,
                "Accept": "text/html,application/xhtml+xml",
            },
        ) as client:
            resp = await client.get(url)
            resp.raise_for_status()

            content_type = resp.headers.get("content-type", "")
            if "text/html" not in content_type and "application/xhtml" not in content_type:
                return (
                    f"⏭️ URL returned {content_type or 'unknown content type'} — "
                    f"not HTML: {url[:100]}"
                )

            text = _extract_html(resp.text, max_chars)

            if not text.strip():
                return f"📭 Page fetched but no readable text found: {url}"

            return flag_untrusted_content(
                f"📄 **Content from:** {url}\n\n"
                f"{text}\n\n"
                f"---\n_Truncated to {max_chars} characters._",
                source="deep_web_research/fetch_page",
            )

    except httpx.TimeoutException:
        return f"⏱️ Timeout fetching {url[:100]}"
    except httpx.HTTPStatusError as e:
        return f"❌ HTTP {e.response.status_code} for {url[:100]}"
    except ImportError:
        return "❌ httpx not installed. Run: pip install httpx"
    except Exception as e:
        return f"❌ Failed to fetch {url[:100]}: {e}"


@mcp.tool()
async def research_topic(
    topic: str = "",
    depth: int = 3,
    include_content: bool = True,
    intent: str = "",
    query: str = "",
) -> str:
    """Research a topic: search + fetch top pages + return structured summary.
    Use for: research topic, investigar tema, deep research, multi-source research,
    gather information about, recopilar información sobre, investigate, analizar tema,
    understand topic, comprehensive research, estado del arte, compila un reporte,
    investiga

    Returns structured JSON with sources and combined text ready for LLM synthesis.

    Args:
        topic: Topic to research.
        depth: Number of top results to fetch fully (1-5).
        include_content: Whether to include full fetched content in output.
        intent: Natural language description of the research goal.
    """
    # Accept intent/query as fallback when topic is empty (tylluan_do routing)
    effective_topic = topic or intent or query
    if not effective_topic:
        return json.dumps({"error": "topic, intent, or query required"})

    try:
        # Phase 1: search
        data = await asyncio.to_thread(
            open_search.multi_search, effective_topic, depth * 2, open_search.default_engines()
        )
        results = data["sources"]

        if not results:
            return json.dumps({
                "topic": effective_topic,
                "error": "No search results found. " + open_search.SCOPE_NOTE,
                "sources": [],
                "combined_text": "",
            }, ensure_ascii=False, indent=2)

        # Phase 2: fetch top `depth` pages
        sources: list[dict] = []
        texts: list[str] = []
        for r in results[:depth]:
            url = r.get("href", r.get("url", "")).strip()
            title = r.get("title", "").strip()
            snippet = r.get("body", r.get("snippet", "")).strip()

            content_text = ""
            if include_content and url:
                try:
                    content_text = await fetch_page(url, max_chars=4000, intent="")
                    # Parse the response format to extract just the body
                    if content_text.startswith("📄"):
                        body_start = content_text.find("\n\n")
                        if body_start > 0:
                            content_text = content_text[body_start + 2:]
                        # Remove truncation marker
                        trunc_marker = content_text.find("\n---\n_Truncated")
                        if trunc_marker > 0:
                            content_text = content_text[:trunc_marker]
                    else:
                        # fetch failed — use snippet
                        content_text = snippet
                except Exception:
                    content_text = snippet
            else:
                content_text = snippet

            sources.append({
                "url": url,
                "title": title,
                "content_preview": (content_text or snippet)[:500],
            })
            if content_text:
                texts.append(f"--- Source: {title} ({url}) ---\n{content_text}")

        result = {
            "topic": topic,
            "scope": open_search.SCOPE_NOTE,
            "sources": sources,
            "combined_text": "\n\n".join(texts) if texts else "",
        }
        return json.dumps(result, ensure_ascii=False, indent=2)

    except Exception as e:
        return json.dumps({
            "topic": topic,
            "error": str(e),
            "sources": [],
            "combined_text": "",
        }, ensure_ascii=False)


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, stream=sys.stderr)
    from guilds.core import utils
    utils.safe_mcp_run(mcp)
