"""Page reading and research must go through the web security layer and be usable by an agent (U-WEB1)."""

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
from guilds.core import deep_web_research as deep  # noqa: E402
from guilds.core import scrapling_web as scrapling  # noqa: E402
from guilds.core import websearch as WS  # noqa: E402

PAGE = (
    "<html><head><title>Guia Docker</title></head><body><nav>MENU-BASURA</nav><article>"
    + "".join(f"<p>Parrafo {i}: " + "relleno " * 20 + "</p>" for i in range(40))
    + "<p>El puerto interno del contenedor es 8080.</p></article></body></html>"
)


class Resp:
    def __init__(self, body, status=200, headers=None):
        self.status = self.code = status
        self.headers = headers or {"content-type": "text/html; charset=utf-8"}
        self._body, self._done = body.encode(), False

    def read(self, n=-1):
        if self._done:
            return b""
        self._done = True
        return self._body

    def close(self):
        pass


@pytest.fixture()
def net(monkeypatch):
    """Fake network: {url: Resp factory}. Records every URL actually requested."""
    pages, seen = {}, []

    def fake_fetch(url, **kw):
        seen.append(url)
        if url.endswith("/robots.txt"):
            return Resp("", 404)
        if url in pages:
            return pages[url]()
        raise OSError("fake network")

    monkeypatch.setattr(W, "_default_fetch", fake_fetch)
    monkeypatch.setattr(W, "_default_lookup", lambda host: ["93.184.216.34"])
    monkeypatch.setitem(W.DEFAULTS, "per_host_delay_s", 0.0)
    monkeypatch.setattr(W, "HOST_DELAYS", {})
    monkeypatch.delenv("TYLLUAN_SEARX_URLS", raising=False)
    W._ROBOTS.clear()
    return pages, seen


def read(**kw):
    return asyncio.run(deep.fetch_page(**kw))


PRIVATE = ["http://127.0.0.1:47004/health", "http://localhost/x", "http://192.168.0.1/",
           "http://169.254.169.254/latest/meta-data/", "http://2130706433/"]


@pytest.mark.parametrize("url", PRIVATE)
def test_neither_reader_ever_requests_a_private_address(net, url):
    _, seen = net
    first = read(url=url)
    second = scrapling.scrape_url(url=url)
    assert first.startswith("❌") and second.startswith("❌"), (first, second)
    assert not seen, seen


@pytest.mark.parametrize("tool", ["fetch_page", "scrape_url"])
def test_a_public_page_cannot_redirect_to_loopback(net, tool):
    pages, seen = net
    pages["https://ejemplo.org/salta"] = lambda: Resp("", 302, {"location": "http://127.0.0.1:47004/health"})
    out = (read(url="https://ejemplo.org/salta") if tool == "fetch_page"
           else scrapling.scrape_url(url="https://ejemplo.org/salta"))
    assert out.startswith("❌"), out
    assert not any("127.0.0.1" in u for u in seen), seen


def test_it_returns_the_article_not_the_menu_and_can_be_paged(net):
    pages, _ = net
    pages["https://ejemplo.org/guia"] = lambda: Resp(PAGE)
    first = read(url="https://ejemplo.org/guia", max_chars=1000)
    assert "Guia Docker" in first and "Parrafo 0" in first and "MENU-BASURA" not in first
    assert "untrusted-web-content" in first and "desde=1000" in first
    later = read(url="https://ejemplo.org/guia", intent="fetch_page https://ejemplo.org/guia desde=1000", max_chars=1000)
    assert "Parrafo 0:" not in later and "desde=2000" in later


def test_find_returns_the_passage_that_answers(net):
    pages, _ = net
    pages["https://ejemplo.org/guia"] = lambda: Resp(PAGE)
    out = read(url="", intent="fetch_page https://ejemplo.org/guia buscar=puerto contenedor", max_chars=600)
    assert "8080" in out and "Parrafo 0:" not in out


def test_plain_text_is_readable(net):
    pages, _ = net
    pages["https://ejemplo.org/LEEME.md"] = lambda: Resp("# Titulo\n\ncontenido en markdown", 200, {"content-type": "text/plain"})
    assert "contenido en markdown" in read(url="https://ejemplo.org/LEEME.md")


@pytest.mark.parametrize("said, meant", [
    ("busca en la web: llama.cpp server", "llama.cpp server"),
    ("research_search llama.cpp server", "llama.cpp server"),
    ("investiga sobre buhos reales", "buhos reales"),
    ("research methods in biology", "research methods in biology"),
])
def test_the_command_words_are_not_part_of_the_query(said, meant):
    assert W.clean_query(said) == meant


def test_unrelated_academic_hits_are_dropped_for_a_technical_query(monkeypatch):
    junk = [{"url": "https://doi.org/10.3403/1", "title": "Road vehicles communication interface", "snippet": "2019"}]
    good = [{"url": "https://github.com/ggml-org/llama.cpp", "title": "llama.cpp server", "snippet": "LLM server API"}]
    monkeypatch.setitem(WS.ENGINES, "crossref", lambda q, n: junk)
    monkeypatch.setitem(WS.ENGINES, "github", lambda q, n: good)
    data = WS.multi_search("llama.cpp server api", 5, ["crossref", "github"])
    assert [s["url"] for s in data["sources"]] == ["https://github.com/ggml-org/llama.cpp"]


def test_research_reads_the_sources_and_quotes_the_relevant_part(net, monkeypatch):
    pages, _ = net
    pages["https://ejemplo.org/guia"] = lambda: Resp(PAGE)
    monkeypatch.setattr(WS, "multi_search", lambda *a, **k: {
        "sources": [{"url": "https://ejemplo.org/guia", "title": "Guia", "snippet": "s"}],
        "per_engine": {}, "queries_used": []})
    out = json.loads(asyncio.run(deep.research_topic(intent="investiga sobre puerto del contenedor", depth=99)))
    assert out["topic"] == "puerto del contenedor"
    assert "8080" in out["combined_text"] and "untrusted-web-content" in out["combined_text"]
    assert len(out["combined_text"]) < 4000


def test_github_and_hackernews_are_published_apis(net):
    _, seen = net
    WS.web_search("buho", engines=["github", "hackernews"], expand=False)
    assert {urllib.parse.urlsplit(u).hostname for u in seen} == {"api.github.com", "hn.algolia.com"}
    assert {"api.github.com:443", "hn.algolia.com:443"} <= set(WS.CAPABILITIES["network_hosts"])
