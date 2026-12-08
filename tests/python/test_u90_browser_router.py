"""U90 — port del router de investigacion a guilds/core/browser.py.

Sin red real: las fuentes se inyectan como funciones falsas y el fetch/DNS de
_websec se sustituye. Cada proteccion tiene su test; las mutaciones que deben
ponerlos en rojo estan marcadas en los propios tests (verificadas en la entrega:
quitar el filtro de URLs o el tope de lectura deja el test en rojo).
"""
import asyncio
import io
import json
import sys
import tempfile
import urllib.parse
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from guilds.core import _websec as W  # noqa: E402
from guilds.core import browser as B  # noqa: E402

AHORA = [1000.0]
LLAMADAS = []


def fuente(nombre, falla=None, urls=("http://93.184.216.34/a",)):
    def f(consulta, n):
        LLAMADAS.append((nombre, n))
        if falla:
            raise B._U90Limitada(falla if falla != "sin_dato" else None)
        return [{"titulo": nombre, "url": u} for u in urls]
    return f


def nuevo(fuentes, dir_=None):
    LLAMADAS.clear()
    d = Path(dir_ or tempfile.mkdtemp())
    return B.ResearchRouter(fuentes, d / "estado.json", reloj=lambda: AHORA[0])


def test_salta_a_la_siguiente_si_una_limita():
    x = nuevo({"a": fuente("a", falla=60), "b": fuente("b", urls=("http://93.184.216.34/b",))})
    assert [i["url"] for i in x.buscar("q", ["a", "b"])] == ["http://93.184.216.34/b"]


def test_no_vuelve_a_llamar_hasta_cumplir_el_enfriamiento():
    x = nuevo({"a": fuente("a", falla=60)})
    x.buscar("q", ["a"])
    AHORA[0] += 59
    x.buscar("q2", ["a"])
    assert [ll[0] for ll in LLAMADAS] == ["a"]
    AHORA[0] += 2
    x.buscar("q3", ["a"])
    assert [ll[0] for ll in LLAMADAS] == ["a", "a"]


def test_sin_dato_la_pausa_se_dobla():
    x = nuevo({"a": fuente("a", falla="sin_dato")})
    x.buscar("q", ["a"])
    primera = x.pausa_de("a")
    AHORA[0] += primera + 1
    x.buscar("q2", ["a"])
    assert x.pausa_de("a") == primera * 2


def test_el_enfriamiento_sobrevive_al_reinicio():
    d = tempfile.mkdtemp()
    nuevo({"a": fuente("a", falla=600)}, d).buscar("q", ["a"])
    x = nuevo({"a": fuente("a")}, d)
    x.buscar("q", ["a"])
    assert LLAMADAS == []


def test_quita_repetidos():
    x = nuevo({
        "a": fuente("a", urls=("http://93.184.216.34/x/", "http://93.184.216.34/y")),
        "b": fuente("b", urls=("https://93.184.216.34/x", "http://93.184.216.34/z")),
    })
    assert len(x.buscar("q", ["a", "b"])) == 3


def test_un_error_cualquiera_tampoco_tumba_la_busqueda():
    def rota(c, n):
        raise OSError("sin red")
    x = nuevo({"a": rota, "b": fuente("b")})
    assert len(x.buscar("q", ["a", "b"])) == 1 and x.pausa_de("a") > 0


def test_las_urls_privadas_no_salen_del_buscador():
    # MUTACION: quitar el filtro W.assert_public_url/assert_resolves_public en
    # buscar() deja este test en ROJO (la URL privada se cuela en la salida).
    hostiles = (
        "http://192.168.0.1/admin",
        "http://127.0.0.1:47004/health",
        "http://10.0.0.5/x",
        "http://[::1]/",
        "http://169.254.169.254/latest/meta-data",
        "ftp://example.org/f",
        "file:///etc/passwd",
        "http://localhost/",
    )
    x = nuevo({"a": fuente("a", urls=hostiles + ("http://93.184.216.34/ok",))})
    assert [i["url"] for i in x.buscar("q", ["a"])] == ["http://93.184.216.34/ok"]


def test_la_pausa_y_el_n_tienen_tope():
    visto = []

    def gr(c, n):
        visto.append(n)
        raise B._U90Limitada(10**12)

    x = nuevo({"a": gr})
    x.buscar("q", ["a"], n=10**6)
    assert x.pausa_de("a") <= B._U90_PAUSA_MAX
    assert visto == [B._U90_N_MAX]




def test_estado_nunca_es_relativo_al_cwd(monkeypatch, tmp_path):
    # Nit 1 de REV-U90: sin TYLLUAN_DATA_DIR el estado cae bajo el temporal
    # del SO (ruta absoluta), nunca en un data/ relativo al cwd.
    monkeypatch.delenv("TYLLUAN_DATA_DIR", raising=False)
    p = B._u90_estado_path()
    assert p.is_absolute() and p.name == "browser_router_estado.json"
    monkeypatch.setenv("TYLLUAN_DATA_DIR", str(tmp_path))
    assert B._u90_estado_path() == tmp_path / "browser_router_estado.json"

def test_estado_corrupto_no_tumba():
    d = Path(tempfile.mkdtemp())
    (d / "estado.json").write_text("{no", encoding="utf-8")
    x = nuevo({"a": fuente("a", urls=("http://93.184.216.34/",))}, d)
    assert len(x.buscar("q", ["a"])) == 1


def test_searx_se_salta_sin_instancias_declaradas(monkeypatch):
    monkeypatch.delenv("TYLLUAN_SEARX_URLS", raising=False)
    x = nuevo({"searx": fuente("searx")})
    assert x.buscar("q", ["searx"]) == []
    assert LLAMADAS == []

class _Resp:
    """Response-like minimo para fetch falso (status, headers, body)."""

    def __init__(self, status, body=b"", headers=None):
        self.status = status
        self._body = io.BytesIO(body)
        self.headers = headers or {}

    def read(self, n=-1):
        return self._body.read(n)

    def close(self):
        pass


def test_searx_usa_fetch_crudo_pero_el_default_sigue_si_ser_publico(monkeypatch):
    # La instancia searx puede ser local: su fetch crudo NO pasa por la
    # validacion de IP publica (W._urllib_fetch); las URLs que devuelve si.
    monkeypatch.setenv("TYLLUAN_SEARX_URLS", "http://127.0.0.1:8888")
    usados = []
    def raw(url, **kw):
        usados.append(url)
        return _Resp(200, json.dumps({"results": []}).encode())
    def default(url, **kw):
        raise AssertionError("el default publico no debe usarse para searx")
    monkeypatch.setattr(B.W, "_urllib_fetch", raw)
    monkeypatch.setattr(B.W, "_default_fetch", default)
    assert B._u90_searx("q", 5) == []
    assert usados and usados[0].startswith("http://127.0.0.1:8888/search?")

def test_searx_opt_in_filtra_urls_de_resultado(monkeypatch):
    # La instancia es opt-in del operador (puede ser local) y se llama sin
    # validacion de IP publica, pero las URLs que DEVUELVE pasan por el filtro
    # de buscar(): la hostil (metadata cloud) no sale.
    monkeypatch.setenv("TYLLUAN_SEARX_URLS", "http://127.0.0.1:8888")
    payload = json.dumps({"results": [
        {"title": "ok", "url": "http://93.184.216.34/pagina"},
        {"title": "hostil", "url": "http://169.254.169.254/latest"},
    ]}).encode("utf-8")

    def fake_fetch(url, **kw):
        assert url.startswith("http://127.0.0.1:8888/search?")
        assert "format=json" in url
        return _Resp(200, payload)

    fuentes = {"searx": lambda c, n: B._u90_searx(c, n, fetch=fake_fetch)}
    x = nuevo(fuentes)
    out = x.buscar("consulta", ["searx"])
    assert [r["url"] for r in out] == ["http://93.184.216.34/pagina"]
    assert out[0]["fuente"] == "searx"


def test_baja_rechaza_redirect_a_red_local():
    # MUTACION: si http_get siguiera redirects sin revalidar, este test no
    # existiria; el salto a 192.168.0.1 debe lanzar WebsecError.
    def fake_fetch(url, **kw):
        if url == "http://93.184.216.34/start":
            return _Resp(302, b"", {"location": "http://192.168.0.1/"})
        raise AssertionError("no deberia llegar al segundo fetch")

    with pytest.raises(W.WebsecError):
        B._u90_baja("http://93.184.216.34/start", fetch=fake_fetch)


def test_baja_rechaza_esquema_no_web_y_metadata():
    with pytest.raises(W.WebsecError):
        B._u90_baja("file:///etc/passwd", fetch=lambda url, **kw: _Resp(200, b""))
    with pytest.raises(W.WebsecError):
        B._u90_baja(
            "http://169.254.169.254/latest/meta-data",
            fetch=lambda url, **kw: _Resp(200, b""),
        )


def test_baja_cota_el_cuerpo(monkeypatch):
    # MUTACION: quitar max_bytes (cuerpo sin cota) deja este test en ROJO.
    monkeypatch.setattr(B, "_U90_BYTES_MAX", 1000)

    def fake_fetch(url, **kw):
        return _Resp(200, b"x" * 5000)

    body = B._u90_baja("http://93.184.216.34/big", fetch=fake_fetch)
    assert len(body) <= 1000


def test_baja_honra_retry_after():
    def fake_fetch(url, **kw):
        B._U90Headers.last = {"Retry-After": "60"}
        return _Resp(429, b"", {"Retry-After": "60"})

    with pytest.raises(B._U90Limitada) as ei:
        B._u90_baja("http://93.184.216.34/limited", fetch=fake_fetch)
    assert ei.value.segundos == 60


def test_baja_429_sin_retry_after_pausa_doblada_en_router():
    def fake_fetch(url, **kw):
        B._U90Headers.last = {}
        return _Resp(429, b"")

    fuentes = {"a": lambda c, n: B._u90_baja("http://93.184.216.34/api", fetch=fake_fetch)}
    x = nuevo(fuentes)
    assert x.buscar("q", ["a"]) == []
    assert x.pausa_de("a") == B._U90_PAUSA_BASE


def test_las_tools_u90_existen_y_responden_error_en_tipo_desconocido():
    assert callable(B.research_search)
    assert callable(B.research_fetch)
    out = json.loads(asyncio.run(B.research_search("q", kind="nope")))
    assert "error" in out and "paper" in out["tipos"]


def test_research_search_filtra_hostiles_y_devuelve_fuente(monkeypatch, tmp_path):
    monkeypatch.setattr(B, "_u90_estado_path", lambda: tmp_path / "estado.json")
    monkeypatch.setitem(
        B._U90_FUENTES, "arxiv",
        fuente("arxiv", urls=("http://192.168.0.1/x", "http://93.184.216.34/ok")),
    )
    monkeypatch.setitem(B._U90_FUENTES, "openalex", fuente("openalex"))
    monkeypatch.setitem(B._U90_FUENTES, "crossref", fuente("crossref"))
    out = json.loads(asyncio.run(B.research_search("q", kind="paper", n=3)))
    urls = [r["url"] for r in out["resultados"]]
    assert "http://93.184.216.34/ok" in urls
    assert "http://192.168.0.1/x" not in urls
    assert all(r["fuente"] in ("arxiv", "openalex", "crossref") for r in out["resultados"])


def test_research_fetch_rechaza_destino_no_publico():
    out = json.loads(asyncio.run(B.research_fetch("http://127.0.0.1:47004/health")))
    assert "error" in out and "no permitido" in out["error"]
