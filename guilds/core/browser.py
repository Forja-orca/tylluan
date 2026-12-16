"""
TylluanNexus Browser Guild — Local browser automation using Edge/Chrome CDP.

Uses the browser's remote debugging protocol to control the browser
without external dependencies (msedge/chrome come with Windows).

No external services required - all local.

Status: operational (degraded: requires mcp fastmcp installed)
Last verified: 2026-05-11
"""
# Registrado en LAZY_GUILDS (registry/guild_list.rs:29) y en el catalogo
# (router/catalog.rs:123). U90 (2026-12-07): anade el router de investigacion
# sobre APIs publicas (seccion U90 al final del fichero) con protecciones de
# guilds/core/_websec.py.

import asyncio
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any, Callable, Optional

_MCP_AVAILABLE = False
try:
    from mcp.server.fastmcp import FastMCP
    from guilds.core import utils
    _MCP_AVAILABLE = True
except ImportError as e:
    _MCP_AVAILABLE = False
    print(f"⚠️ Browser Guild: MCP dependencies not available: {e}", file=sys.stderr)

if _MCP_AVAILABLE:
    mcp = FastMCP("tylluan-browser")
else:
    class StubMCP:
        @staticmethod
        def tool(func):
            return func
    mcp = StubMCP()

try:
    from guilds.core import _websec as W
except ImportError:  # ejecucion aislada: _websec.py vive junto a este fichero
    import importlib.util as _ilu

    _spec = _ilu.spec_from_file_location(
        "guilds.core._websec", Path(__file__).resolve().with_name("_websec.py")
    )
    W = _ilu.module_from_spec(_spec)
    _spec.loader.exec_module(W)

# D-46: capacidades declarativas (aditivo). Solo estas dos herramientas lanzan un
# proceso (el navegador del sistema); el resto no ejecuta nada.
# U90 research_search solo habla con estas APIs publicas (o con la
# instancia SearXNG propia declarada en TYLLUAN_SEARX_URLS).
# U90 research_fetch acepta CUALQUIER destino publico, no solo los de
# network_hosts (advisory-only, config.rs): declarado aqui por claridad.
CAPABILITIES = {
    "process_execution": False,
    "exec_tools": {
        "browser_navigate": {"why": "subprocess.run para lanzar el navegador del sistema"},
        "search_web": {"why": "delega en browser_navigate"},
    },
    "network_hosts": [
        "export.arxiv.org:443", "api.openalex.org:443", "api.crossref.org:443",
        "api.github.com:443", "hn.algolia.com:443", "api.stackexchange.com:443",
        "en.wikipedia.org:443"
    ],
    "network_any_public_host": True,
}

# Cross-platform startup info (Windows needs STARTUPINFO for hidden window)
if sys.platform == "win32":
    _STARTUPINFO = subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESHOWWINDOW)
else:
    _STARTUPINFO = None

BROWSER_PORT = 9222
CHROME_PATHS = [
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
]


def find_browser() -> Optional[str]:
    """Find available browser executable."""
    for path in CHROME_PATHS:
        if os.path.exists(path):
            return path
    return None


def find_free_port() -> int:
    """Find a free port for remote debugging."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


async def ensure_browser_running() -> Optional[subprocess.Popen]:
    """Ensure browser is running with remote debugging enabled."""
    browser_path = find_browser()
    if not browser_path:
        return None
    
    port = find_free_port()
    
    # Launch browser with remote debugging
    cmd = [
        browser_path,
        f"--remote-debugging-port={port}",
        "--no-first-run",
        "--no-default-browser-check",
        "--new-window",
        "about:blank",
    ]
    
    try:
        process = subprocess.Popen(
            cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            startupinfo=_STARTUPINFO,
        )
        await asyncio.sleep(2)
        return process
    except Exception:
        return None


async def send_cdp_command(port: int, method: str, params: dict = None) -> dict:
    """Send a Chrome DevTools Protocol command."""
    try:
        import urllib.request
        import urllib.parse
        
        url = f"http://localhost:{port}/json"

        def _fetch_tabs() -> list:
            with urllib.request.urlopen(url, timeout=5) as response:
                # C-05: respuesta acotada (CDP local, pero sin cota era OOM).
                raw = response.read(1024 * 1024 + 1)
                if len(raw) > 1024 * 1024:
                    raise ValueError("CDP /json response exceeds 1 MiB")
                return json.loads(raw.decode())

        tabs = await asyncio.to_thread(_fetch_tabs)
        
        if not tabs:
            return {"error": "No tabs found"}
        
        ws_url = tabs[0].get("webSocketDebuggerUrl")
        if not ws_url:
            return {"error": "No websocket URL"}
        
        # For now, return basic info - full CDP needs websocket client
        return {
            "success": True,
            "url": tabs[0].get("url"),
            "title": tabs[0].get("title"),
        }
    except Exception as e:
        return {"error": str(e)}


@mcp.tool()
async def browser_navigate(url: str) -> str:
    """Navigate browser to a URL.
    
    Args:
        url: The URL to navigate to.
    
    Returns:
        Confirmation or error message.
    """
    browser_path = find_browser()
    if not browser_path:
        return "No browser found. Please install Edge or Chrome."
    
    try:
        cmd = [browser_path, "--new-window", url]
        result = subprocess.run(
            cmd,
            capture_output=True,
            timeout=10,
            startupinfo=_STARTUPINFO,
        )
        
        if result.returncode == 0:
            return f"Opened {url} in new browser window"
        else:
            stderr = result.stderr.decode(errors="replace")
            return f"Failed to open browser: {stderr}"
            
    except subprocess.TimeoutExpired:
        return "Timeout: Browser took too long to respond"
    except Exception as e:
        return f"Error: {str(e)}"


@mcp.tool()
async def browser_screenshot(path: str = "screenshot.png") -> str:
    """Take a screenshot of the current browser window.
    
    Args:
        path: Path to save the screenshot.
    
    Returns:
        Path to saved screenshot or error.
    """
    browser_path = find_browser()
    if not browser_path:
        return "No browser found on system"
    
    # Basic screenshot using mss or PIL would be needed
    # For now, return placeholder with guidance
    return "Screenshot feature requires remote debugging. Use browser_navigate first to open browser with debugging enabled."


@mcp.tool()
async def browser_status() -> str:
    """Check browser availability and status.
    
    Returns:
        Browser status information.
    """
    browser_path = find_browser()
    if not browser_path:
        return "Browser not found: Neither Edge nor Chrome is installed"
    
    browser_name = os.path.basename(os.path.dirname(browser_path))
    return f"OK: Browser available ({browser_name})\nPath: {browser_path}"


@mcp.tool()
async def search_web(query: str) -> str:
    """Search the web using the system's default browser.
    
    Args:
        query: Search query.
    
    Returns:
        Confirmation that browser opened with search.
    """
    # U35 (decision 2026-12-01): nunca se abre una pagina de resultados de un
    # buscador de terceros (sus robots.txt lo prohiben). Solo se abre la instancia
    # SearXNG propia que declare el operador via TYLLUAN_SEARX_URLS.
    instances = [
        u.strip().rstrip("/")
        for u in os.environ.get("TYLLUAN_SEARX_URLS", "").strip().split(",")
        if u.strip()
    ]
    if not instances:
        return (
            "No search page opened (U35: third-party search engines are not used). "
            "Set TYLLUAN_SEARX_URLS to your own SearXNG instance to search from the "
            "browser, or use the websearch guild (open sources: Wikipedia, OpenAlex, "
            "arXiv, Crossref, StackExchange)."
        )
    search_url = f"{instances[0]}/search?q={query.replace(' ', '+')}&format=html"
    return await browser_navigate(search_url)


@mcp.tool()
async def browser_tabs() -> str:
    """Get list of open browser tabs (requires remote debugging).
    
    Returns:
        List of open tabs or availability message.
    """
    browser_path = find_browser()
    if not browser_path:
        return "Browser not running"
    return "Tab listing requires browser with remote debugging enabled. Use browser_navigate first to start browser in debugging mode."


# ============================================================================
# U90 (deep2, 2026-12-07, GO TL T6275/T6277): router de investigacion sobre APIs
# publicas, port del router endurecido de D:/tylluan-loops/buscador/router.py.
# TODAS las protecciones de red pasan por guilds/core/_websec.py (patron U35b):
# esquema/IP/DNS publicos validados en cada salto, redirects seguidos a mano
# con tope y revalidados, cuerpo acotado. El estado de enfriamiento vive bajo
# el DATA_DIR (o, fuera del kernel, bajo el temporal del SO), nunca en el cwd
# (ADR-013: nada untracked en la raiz del repo).
# La fuente searx es opt-in del operador (TYLLUAN_SEARX_URLS) y puede ser
# local: solo se le exige esquema web; las URLs que devuelve se filtran igual
# que las de cualquier otra fuente antes de entregarse.
# ============================================================================

_U90_UA = {"User-Agent": "research-reader/1.0", "Accept-Encoding": "identity"}
_U90_PAUSA_BASE, _U90_PAUSA_MAX = 60, 6 * 3600
_U90_BYTES_MAX = 2_000_000
_U90_N_MAX = 50
_U90_PAGE_CHARS = 200_000
_U90_RUTAS = {
    "paper": ["arxiv", "openalex", "crossref"],
    "codigo": ["github", "hackernews"],
    "error": ["stackexchange", "github"],
    "concepto": ["wikipedia", "openalex"],
    "web": ["searx"],
}
def _u90_estado_path() -> Path:
    """Estado de enfriamiento: bajo TYLLUAN_DATA_DIR si esta fijado (el CLI lo
    fija al lanzar el kernel); si no, bajo el temporal del SO. Nunca relativo al
    cwd (ADR-013)."""
    base = os.environ.get("TYLLUAN_DATA_DIR", "").strip()
    if base:
        return Path(base) / "browser_router_estado.json"
    return Path(tempfile.gettempdir()) / "tylluan" / "browser_router_estado.json"


class _U90Limitada(Exception):
    """La fuente pidio pausa (429/403/503, con o sin Retry-After)."""

    def __init__(self, segundos=None):
        super().__init__(segundos)
        self.segundos = segundos


class _U90Headers:
    """Headers de la ultima respuesta del fetch (para leer Retry-After)."""

    last: Any = None


def _u90_fetch(url, **kw):
    """Fetch por defecto de _websec (tras U91 fija el peer a la IP ya
    validada) que ademas recuerda los headers de la respuesta final."""
    resp = W._default_fetch(url, **kw)
    _U90Headers.last = getattr(resp, "headers", None)
    return resp


def _u90_raw_fetch(url, **kw):
    """Fetch crudo de _websec: SOLO para la instancia searx declarada por el
    operador (puede ser local); no valida ni fija peer."""
    return W._urllib_fetch(url, **kw)

def _u90_baja(url, *, fetch=None, lookup=None):
    """GET con todas las barreras de _websec en cada salto; cuerpo acotado.

    429/403/503 -> _U90Limitada (honra Retry-After / X-RateLimit-Reset).
    """
    res = W.http_get(
        url,
        timeout_s=30,
        headers=_U90_UA,
        max_bytes=_U90_BYTES_MAX,
        max_redirects=5,
        fetch=fetch or _u90_fetch,
        lookup=lookup,
        polite=False,  # rate-limit por host de _websec desactivado a proposito:
        # el router impone su propio enfriamiento por fuente, mas estricto
    )
    if not res["ok"] and res["status"] in (403, 429, 503):
        h = _U90Headers.last or {}
        espera = h.get("Retry-After")
        reinicio = h.get("X-RateLimit-Reset")
        if espera and str(espera).isdigit():
            raise _U90Limitada(int(espera))
        if reinicio and str(reinicio).isdigit():
            n = int(reinicio)
            raise _U90Limitada(max(1, n - int(time.time())) if n > 10**9 else n)
        raise _U90Limitada()
    if not res["ok"]:
        raise OSError("HTTP " + str(res["status"]) + " en " + url)
    return res["body"]


def _u90_json(base, **q):
    return json.loads(_u90_baja(base + "?" + urllib.parse.urlencode(q)))


def _u90_arxiv(c, n):
    x = _u90_baja(
        "https://export.arxiv.org/api/query?"
        + urllib.parse.urlencode(
            {"search_query": " AND ".join("all:" + p for p in c.split()), "max_results": n}
        )
    )
    return [
        {"titulo": " ".join(t.split()), "url": "https://arxiv.org/abs/" + i}
        for i, t in re.findall(
            r"<id>http://arxiv[.]org/abs/([^<]+)</id>.*?<title>(.*?)</title>", x, re.S
        )
    ]


def _u90_openalex(c, n):
    works = _u90_json("https://api.openalex.org/works", search=c, **{"per-page": n})["results"]
    return [
        {"titulo": w.get("title") or "", "url": w.get("doi") or w["id"]}
        for w in works
    ]


def _u90_crossref(c, n):
    items = _u90_json("https://api.crossref.org/works", query=c, rows=n)["message"]["items"]
    return [
        {"titulo": " ".join(i.get("title") or []), "url": i["URL"]}
        for i in items
    ]


def _u90_github(c, n):
    items = _u90_json("https://api.github.com/search/repositories", q=c, per_page=n)["items"]
    return [
        {"titulo": i["full_name"], "url": i["html_url"]}
        for i in items
    ]


def _u90_hackernews(c, n):
    hits = _u90_json("https://hn.algolia.com/api/v1/search", query=c, hitsPerPage=n)["hits"]
    return [
        {"titulo": h.get("title") or "", "url": h["url"]}
        for h in hits
        if h.get("url")
    ]


def _u90_stackexchange(c, n):
    j = _u90_json(
        "https://api.stackexchange.com/2.3/search/advanced",
        q=c, site="stackoverflow", pagesize=n,
    )
    return [{"titulo": i["title"], "url": i["link"]} for i in j.get("items", [])]


def _u90_wikipedia(c, n):
    j = _u90_json(
        "https://en.wikipedia.org/w/api.php",
        action="query", list="search", srsearch=c, srlimit=n, format="json",
    )
    out = []
    for i in j["query"]["search"]:
        titulo = i["title"]
        out.append({
            "titulo": titulo,
            "url": "https://en.wikipedia.org/wiki/" + urllib.parse.quote(titulo.replace(" ", "_")),
        })
    return out

def _u90_searx_instances():
    """Solo las instancias que declara el operador (TYLLUAN_SEARX_URLS)."""
    env = os.environ.get("TYLLUAN_SEARX_URLS", "").strip()
    return [u.strip().rstrip("/") for u in env.split(",") if u.strip()]


def _u90_searx(c, n, fetch=None):
    """Fuente opt-in del operador: puede ser local, solo se exige esquema web.

    Mantiene el tope de lectura. Las URLs devueltas las filtra buscar() como a
    cualquier otra fuente: nunca se entrega (ni se fetch-ea) un destino no
    publico.
    """
    for base in _u90_searx_instances():
        url = base + "/search?q=" + urllib.parse.quote_plus(c) + "&format=json"
        if urllib.parse.urlsplit(url).scheme not in ("http", "https"):
            continue
        try:
            do = fetch or _u90_raw_fetch
            resp = do(url, timeout=30, method="GET", headers=_U90_UA, data=None)
            status = int(getattr(resp, "status", None) or getattr(resp, "code", 0) or 0)
            body, _tr = W.read_capped(resp, _U90_BYTES_MAX)
            if not 200 <= status < 400:
                continue
            results = json.loads(body).get("results")
            if not isinstance(results, list):
                continue
            out = []
            for r in results[:n]:
                if r.get("url"):
                    out.append({"titulo": r.get("title") or "", "url": r.get("url")})
            return out
        except Exception:
            continue  # se prueba la siguiente instancia declarada
    return []


_U90_FUENTES = {
    "arxiv": _u90_arxiv,
    "openalex": _u90_openalex,
    "crossref": _u90_crossref,
    "github": _u90_github,
    "hackernews": _u90_hackernews,
    "stackexchange": _u90_stackexchange,
    "wikipedia": _u90_wikipedia,
    "searx": _u90_searx,
}

class ResearchRouter:
    """Busqueda con enfriamiento medido por fuente (port U90 del router TL).

    Una fuente que responde 429/403/503 se enfria lo que diga (tope
    _U90_PAUSA_MAX); si no dice nada, la pausa se dobla con cada fallo. No se
    esquivan bloqueos. Las URLs devueltas por las APIs se validan con _websec
    antes de entregarse: una respuesta hostil no mete un fetch a la red local.
    """

    def __init__(self, fuentes=None, estado=None, reloj=time.time, lookup=None):
        self.fuentes = fuentes if fuentes is not None else _U90_FUENTES
        self.ruta = Path(estado) if estado is not None else _u90_estado_path()
        self.reloj = reloj
        self._lookup = lookup
        try:
            data = json.loads(self.ruta.read_text(encoding="utf-8"))
            self.estado = data if isinstance(data, dict) else {}
        except (OSError, ValueError):
            self.estado = {}  # estado corrupto: se arranca limpio, no tumba

    def pausa_de(self, nombre):
        return self.estado.get(nombre, {}).get("pausa", 0)

    def _enfria(self, nombre, segundos):
        previo = self.pausa_de(nombre)
        pausa = min(_U90_PAUSA_MAX, segundos or (previo * 2 if previo else _U90_PAUSA_BASE))
        self.estado[nombre] = {"pausa": pausa, "hasta": self.reloj() + pausa}

    def buscar(self, consulta, nombres, n=5):
        salida, vistos = [], set()
        n = max(1, min(n, _U90_N_MAX))
        for nombre in nombres:
            if nombre == "searx" and not _u90_searx_instances():
                continue
            if self.reloj() < self.estado.get(nombre, {}).get("hasta", 0):
                continue
            try:
                resultados = self.fuentes[nombre](consulta, n)
                self.estado.pop(nombre, None)
            except _U90Limitada as e:
                self._enfria(nombre, e.segundos)
                continue
            except Exception:  # una fuente rota no tumba la busqueda
                self._enfria(nombre, None)
                continue
            for r_ in resultados:
                clave = re.sub(r"^https?://(www[.])?", "", r_["url"]).rstrip("/").lower()
                if clave in vistos:
                    continue
                try:
                    W.assert_public_url(r_["url"])
                    W.assert_resolves_public(r_["url"], lookup=self._lookup)
                except W.WebsecError:
                    continue  # URL hostil devuelta por la API: se descarta
                vistos.add(clave)
                salida.append(dict(r_, fuente=nombre))
        try:
            self.ruta.parent.mkdir(parents=True, exist_ok=True)
            self.ruta.write_text(json.dumps(self.estado), encoding="utf-8")
        except OSError:  # silent-ok: el enfriamiento en memoria sigue valiendo
            pass
        return salida


@mcp.tool()
async def research_search(query: str, kind: str = "paper", n: int = 5) -> str:
    """Search public research APIs with per-source cooldown (U90 port).

    Fuentes: arxiv, openalex, crossref, github, hackernews, stackexchange,
    wikipedia y, si el operador declaro TYLLUAN_SEARX_URLS, su propia SearXNG.
    kind: paper | codigo | error | concepto | web. n se topa en 50. Las URLs
    devueltas solo se entregan si son destinos publicos; una fuente que limita
    (429/403/503) se enfria y el bloqueo no se esquiva.

    Args:
        query: Search query.
        kind: Category of sources to query.
        n: Max results per source (capped at 50).

    Returns:
        JSON with the deduplicated results and the source of each one.
    """
    nombres = _U90_RUTAS.get(kind)
    if not nombres:
        return json.dumps(
            {"error": "tipo desconocido: " + kind, "tipos": sorted(_U90_RUTAS)},
            ensure_ascii=False,
        )
    router = ResearchRouter()
    resultados = await asyncio.to_thread(router.buscar, query, nombres, n)
    return json.dumps(
        {"consulta": query, "tipo": kind, "resultados": resultados},
        ensure_ascii=False,
    )


@mcp.tool()
async def research_fetch(url: str) -> str:
    """Fetch a page (e.g. one returned by research_search) with _websec barriers.

    Solo destinos publicos: esquema, IP y DNS validados en cada salto de
    redirect; cuerpo acotado. Devuelve como mucho 200k caracteres.

    Args:
        url: Public URL to fetch.

    Returns:
        JSON with the page text or the reason the destination was refused.
    """
    try:
        body = await asyncio.to_thread(_u90_baja, url)
    except W.WebsecError as e:
        return json.dumps({"error": "destino no permitido: " + str(e)}, ensure_ascii=False)
    except _U90Limitada as e:
        return json.dumps(
            {"error": "el destino limita la peticion (pausa " + str(e.segundos) + "s)"},
            ensure_ascii=False,
        )
    except Exception as e:
        return json.dumps({"error": type(e).__name__ + ": " + str(e)}, ensure_ascii=False)
    return json.dumps(
        {
            "url": url,
            "texto": body[:_U90_PAGE_CHARS],
            "completo": len(body) > _U90_PAGE_CHARS,
        },
        ensure_ascii=False,
    )


if __name__ == "__main__":
    if _MCP_AVAILABLE:
        utils.safe_mcp_run(mcp)
    else:
        print("Browser Guild: MCP not available. Install: pip install --require-hashes -r guilds/requirements-hashes.txt")