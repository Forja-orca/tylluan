"""U35b residual sobre main 696e1b6c: el guild browser no debe abrir un buscador de terceros.

U35 (decision 2026-12-01) prohibe leer paginas de resultados de buscadores; la puerta
FORBIDDEN de test_u35_open_sources_only.py lista solo html./lite.duckduckgo.com y los
paths /search, asi que el host raiz duckduckgo.com que usa browser.search_web era
invisible para ella. Estos tests cierran el hueco: se vigilan los hosts raiz de los
motores nombrados en la decision y search_web o abre la instancia SearXNG propia del
operador (TYLLUAN_SEARX_URLS) o no abre ninguna pagina de busqueda.
"""

import asyncio
import pathlib
import sys
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from guilds.core import browser as B  # noqa: E402

# Hosts raiz de los motores que la decision U35 nombra (FORBIDDEN solo cubre sus
# paths /search o html./lite., no el host desnudo).
ENGINE_ROOTS = ("duckduckgo.com", "google.com", "bing.com", "mojeek.com")


def test_u35b_gate_covers_search_engine_root_hosts():
    hits = []
    for path in (ROOT / "guilds").rglob("*.py"):
        text = path.read_text(encoding="utf-8-sig", errors="replace")
        hits += [f"{path.relative_to(ROOT)}: {bad}" for bad in ENGINE_ROOTS if bad in text]
    assert not hits, hits


def test_u35b_search_web_opens_no_search_engine_without_searx(monkeypatch):
    monkeypatch.delenv("TYLLUAN_SEARX_URLS", raising=False)
    navigated = []

    async def fake_navigate(url):
        navigated.append(url)
        return "navigated"

    monkeypatch.setattr(B, "browser_navigate", fake_navigate)
    out = asyncio.run(B.search_web("buho nocturno"))
    assert navigated == [], navigated
    assert "TYLLUAN_SEARX_URLS" in out


def test_u35b_search_web_opens_own_searxng_when_declared(monkeypatch):
    monkeypatch.setenv("TYLLUAN_SEARX_URLS", "http://127.0.0.1:32700")
    navigated = []

    async def fake_navigate(url):
        navigated.append(url)
        return "navigated"

    monkeypatch.setattr(B, "browser_navigate", fake_navigate)
    asyncio.run(B.search_web("buho nocturno"))
    assert len(navigated) == 1, navigated
    u = urllib.parse.urlsplit(navigated[0])
    assert u.hostname == "127.0.0.1" and u.port == 32700, navigated
    assert u.path == "/search", navigated
    q = urllib.parse.parse_qs(u.query)
    assert q.get("q") == ["buho nocturno"], navigated
    assert q.get("format") == ["html"], navigated
