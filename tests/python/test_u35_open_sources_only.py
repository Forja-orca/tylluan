"""No guild reads a search engine's result pages or leans on someone else's instance (U35).

Decision of 2026-12-01: DuckDuckGo's /html and /lite and Mojeek's /search are disallowed by their
robots.txt, and public SearXNG instances belong to third parties. Search uses published APIs.
"""

import asyncio
import json
import pathlib
import sys
import urllib.parse

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from guilds.core import _websec as W  # noqa: E402
from guilds.core import websearch as WS  # noqa: E402

WIKI_HOSTS = ("es.wikipedia.org", "en.wikipedia.org")
DDG_HOSTS = ("duckduckgo.com", "html.duckduckgo.com", "lite.duckduckgo.com")


def _host(u):
    return urllib.parse.urlparse(u).hostname or ""

FORBIDDEN = (
    "html.duckduckgo.com", "lite.duckduckgo.com", "google.com/search", "bing.com/search",
    "mojeek.com/search", "searx.be", "search.inetol.net", "priv.au", "searxng.site",
    "DDGS", "duckduckgo_search",
)
OPEN_HOSTS = {
    "es.wikipedia.org", "en.wikipedia.org", "api.openalex.org", "export.arxiv.org",
    "api.crossref.org", "api.stackexchange.com", "api.github.com", "hn.algolia.com",
}


def test_no_guild_source_mentions_a_scraped_search_page():
    hits = []
    for path in (ROOT / "guilds").rglob("*.py"):
        text = path.read_text(encoding="utf-8-sig", errors="replace")
        hits += [f"{path.relative_to(ROOT)}: {bad}" for bad in FORBIDDEN if bad in text]
    assert not hits, hits


@pytest.fixture()
def calls(monkeypatch):
    """Fake network: records every URL; Wikipedia answers, the rest fail."""
    seen = []

    class Resp:
        def __init__(self, body):
            self.status = self.code = 200
            self.headers = {}
            self._body, self._done = body.encode(), False

        def read(self, n=-1):
            if self._done:
                return b""
            self._done = True
            return self._body

        def close(self):
            pass

    def fake_fetch(url, **kw):
        seen.append((url, kw.get("headers", {})))
        if _host(url) in WIKI_HOSTS:
            return Resp(json.dumps({"query": {"search": [{"title": "Buho", "snippet": "ave"}]}}))
        raise OSError("fake network")

    monkeypatch.setattr(W, "_default_fetch", fake_fetch)
    monkeypatch.setattr(W, "_default_lookup", lambda host: ["93.184.216.34"])
    monkeypatch.setitem(W.DEFAULTS, "per_host_delay_s", 0.0)
    monkeypatch.setattr(W, "HOST_DELAYS", {})
    monkeypatch.delenv("TYLLUAN_SEARX_URLS", raising=False)
    return seen


def _hosts(calls):
    return {urllib.parse.urlsplit(u).hostname for u, _ in calls}


def test_web_search_only_calls_open_apis_and_says_its_scope(calls):
    out = WS.web_search("buho", num_results=5)
    assert _hosts(calls) and _hosts(calls) <= OPEN_HOSTS, _hosts(calls)
    assert "no toda la web" in out and "es.wikipedia.org/wiki/Buho" in out


def test_it_identifies_itself_and_not_as_a_browser(calls):
    WS.web_search("buho", num_results=3, expand=False)
    agents = {headers["User-Agent"] for _, headers in calls}
    assert len(agents) == 1
    agent = agents.pop()
    assert "Mozilla" not in agent and "github.com/Forja-orca/tylluan" in agent


def test_arxiv_gets_one_request_per_search_and_a_three_second_gap(calls):
    WS.web_search("deep learning survey paper methods", num_results=5)
    assert sum(_host(u) == "export.arxiv.org" for u, _ in calls) == 1


def test_arxiv_delay_is_declared():
    assert W.HOST_DELAYS.get("export.arxiv.org", 0) >= 3.0


def test_the_other_three_search_tools_use_the_same_open_sources(calls):
    from guilds.core import deep_web_research as deep
    from guilds.core import scrapling_web as scrapling

    asyncio.run(deep.deep_web_search("buho"))
    asyncio.run(deep.research_topic("buho", depth=1, include_content=False))
    scrapling.scrape_search("buho", engine="google")
    assert _hosts(calls) <= OPEN_HOSTS, _hosts(calls)


def test_a_searxng_is_used_only_when_the_person_declares_it(calls, monkeypatch):
    assert WS.default_engines() == WS.DEFAULT_ENGINES and "searx" not in WS.DEFAULT_ENGINES
    monkeypatch.setenv("TYLLUAN_SEARX_URLS", "http://127.0.0.1:8080")
    assert "searx" in WS.default_engines()
    assert WS.searx_instances() == ["http://127.0.0.1:8080"]


@pytest.mark.parametrize("lang", ["www.google.com/search?q=x#", "evil.tld/x", "es.evil.com", "", "../x"])
def test_lang_cannot_choose_the_host(calls, lang):
    WS.web_search("buho", engines=["wikipedia"], lang=lang)
    assert _hosts(calls) <= {"es.wikipedia.org"}, _hosts(calls)


def test_a_real_language_code_still_works(calls):
    WS.web_search("buho", engines=["wikipedia"], lang="en")
    assert _hosts(calls) == {"en.wikipedia.org"}
