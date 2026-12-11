"""U91 — http_get fija el peer de la conexión (cierra el residual N1 de DNS
rebinding declarado en assert_public_url).

Comportamiento exigido: por cada salto se resuelve el nombre, se validan
TODAS las IPs devueltas (fail-closed ante error o lista vacía de resolución),
y la conexión se abre a la IP ya validada con Host/SNI del nombre original.
Así un DNS que alterne respuestas entre la validación y el connect no puede
desviar la petición a una IP privada.

Sin red real: W._open_pinned se sustituye por un doble que registra
(scheme, ip, puerto, host) y devuelve respuestas en cola; el DNS se inyecta
con lookup=. Las mutaciones que deben poner estos tests en rojo están
marcadas en los propios tests (verificar en la entrega: conectar por nombre
en vez de por IP, o fail-open ante resolución vacía, deja el test en rojo).
"""
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from guilds.core import _websec as W  # noqa: E402

PUBLICA = "93.184.216.34"
PUBLICA2 = "93.184.216.35"


class Resp:
    def __init__(self, status=200, body=b"", headers=None):
        self.status = status
        self._body = body
        self.headers = headers or {}
        self._off = 0

    def read(self, n=-1):
        if n is None or n < 0:
            n = len(self._body) - self._off
        chunk = self._body[self._off:self._off + n]
        self._off += len(chunk)
        return chunk

    def close(self):
        pass


class Conn:
    def __init__(self, cola):
        self.cola = cola  # compartida: cada salto saca su respuesta
        self.requests = []

    def request(self, method, path, body=None, headers=None):
        self.requests.append((method, path, headers or {}))

    def getresponse(self):
        return self.cola.pop(0)


def instalar(monkeypatch, respuestas):
    """Sustituye W._open_pinned; devuelve la lista de conexiones pedidas."""
    pedidos = []
    cola = list(respuestas)

    def fake_open(scheme, ip, port, host, timeout):
        conn = Conn(cola)
        pedidos.append((scheme, ip, port, host, conn))
        return conn

    monkeypatch.setattr(W, "_open_pinned", fake_open, raising=False)
    return pedidos


def test_rebinding_el_connect_usa_la_ip_validada_no_otra_resolucion(monkeypatch):
    # MUTACION: si _pinned_fetch conectara por NOMBRE (sin fijar peer), el
    # exchange recibiría "rebind.test" en vez de la IP pública y este test
    # quedaría en ROJO.
    pedidos = instalar(monkeypatch, [Resp(200, b"ok")])
    llamadas = []

    def lookup(host):
        llamadas.append(host)
        # cualquier resolución EXTRA (la que haría el connect sin pinning)
        # devolvería la privada: con pinning no debe existir
        return [PUBLICA] if len(llamadas) <= 2 else ["127.0.0.1"]

    res = W.http_get("http://rebind.test/x", lookup=lookup, polite=False, timeout_s=5)
    assert res["ok"] and res["body"] == "ok"
    assert len(llamadas) <= 2  # validación + fetch; NUNCA una tercera en el connect
    assert pedidos[0][0] == "http"
    assert pedidos[0][1] == PUBLICA  # peer fijado a la IP validada
    assert pedidos[0][2] == 80 and pedidos[0][3] == "rebind.test"


def test_resolucion_fallida_o_vacia_es_fail_closed(monkeypatch):
    # MUTACION: fail-open ante error/vacío de resolución -> ROJO.
    pedidos = instalar(monkeypatch, [Resp(200, b"x")])

    def lookup_error(host):
        raise OSError("NXDOMAIN")

    with pytest.raises(W.WebsecError):
        W.http_get("http://rebind.test/x", lookup=lookup_error, polite=False, timeout_s=5)
    assert pedidos == []  # no se abrió conexión

    with pytest.raises(W.WebsecError):
        W.http_get("http://rebind.test/x", lookup=lambda h: [], polite=False, timeout_s=5)
    assert pedidos == []


def test_todas_las_ips_resueltas_se_validan(monkeypatch):
    pedidos = instalar(monkeypatch, [Resp(200, b"x")])
    with pytest.raises(W.WebsecError):
        W.http_get("http://a.test/", lookup=lambda h: ["192.168.1.1"], polite=False)
    with pytest.raises(W.WebsecError):
        W.http_get("http://a.test/", lookup=lambda h: [PUBLICA, "10.0.0.1"], polite=False)
    assert pedidos == []


def test_ip_literal_no_necesita_dns_y_respeta_puerto(monkeypatch):
    pedidos = instalar(monkeypatch, [Resp(200, b"ok")])
    llamadas = []
    res = W.http_get(
        "http://" + PUBLICA + ":8080/x",
        lookup=lambda h: llamadas.append(h) or [PUBLICA],
        polite=False,
    )
    assert res["ok"]
    assert llamadas == []  # IP literal: no hay resolución
    assert pedidos[0][1] == PUBLICA and pedidos[0][2] == 8080
    # Host header con puerto no por defecto
    assert pedidos[0][4].requests[0][2]["Host"] == PUBLICA + ":8080"


def test_host_header_preserva_el_nombre_original(monkeypatch):
    pedidos = instalar(monkeypatch, [Resp(200, b"ok")])
    W.http_get("http://rebind.test/x", lookup=lambda h: [PUBLICA], polite=False)
    assert pedidos[0][4].requests[0][2]["Host"] == "rebind.test"
    pedidos2 = instalar(monkeypatch, [Resp(200, b"ok")])
    W.http_get("http://rebind.test:8080/x", lookup=lambda h: [PUBLICA], polite=False)
    assert pedidos2[0][4].requests[0][2]["Host"] == "rebind.test:8080"


def test_cada_salto_de_redirect_se_resuelve_y_fija_de_nuevo(monkeypatch):
    pedidos = instalar(monkeypatch, [
        Resp(302, b"", {"location": "http://otro.test/y"}),
        Resp(200, b"fin"),
    ])
    tabla = {"rebind.test": [PUBLICA], "otro.test": [PUBLICA2]}
    llamadas = []
    res = W.http_get(
        "http://rebind.test/x",
        lookup=lambda h: (llamadas.append(h), tabla[h])[1],
        polite=False,
    )
    assert res["ok"] and res["body"] == "fin" and res["url"].endswith("otro.test/y")
    assert [(p[1], p[3]) for p in pedidos] == [(PUBLICA, "rebind.test"), (PUBLICA2, "otro.test")]

    # redirect a red local: rechazado antes de conectar
    pedidos = instalar(monkeypatch, [Resp(302, b"", {"location": "http://127.0.0.1/f"})])
    with pytest.raises(W.WebsecError):
        W.http_get("http://rebind.test/x", lookup=lambda h: [PUBLICA], polite=False)
    assert len(pedidos) == 1  # solo el primer salto llegó a abrir conexión


def test_https_conecta_a_la_ip_con_sni_del_hostname(monkeypatch):
    cls = getattr(W, "_PinnedHTTPSConnection", None)
    assert cls is not None, "falta _PinnedHTTPSConnection (U91 sin aplicar)"
    capturado = {}

    class FakeCtx:
        def wrap_socket(self, sock, server_hostname=None):
            capturado["sni"] = server_hostname
            return sock

    def fake_create_connection(address, timeout=None):
        capturado["address"] = address
        return object()

    monkeypatch.setattr(W.socket, "create_connection", fake_create_connection)
    conn = cls(PUBLICA, 443, "rebind.test", FakeCtx(), 5)
    conn.connect()
    assert capturado["address"] == (PUBLICA, 443)  # connect a la IP fijada
    assert capturado["sni"] == "rebind.test"  # SNI/cert contra el nombre

    # end-to-end: el esquema https llega al exchange con el host original
    pedidos = instalar(monkeypatch, [Resp(200, b"ok")])
    res = W.http_get("https://rebind.test/x", lookup=lambda h: [PUBLICA], polite=False)
    assert res["ok"] and pedidos[0][0] == "https" and pedidos[0][3] == "rebind.test"


def test_respuesta_legible_y_429_sin_excepcion(monkeypatch):
    instalar(monkeypatch, [Resp(429, b"slow down", {"Retry-After": "60"})])
    res = W.http_get("http://rebind.test/x", lookup=lambda h: [PUBLICA], polite=False)
    assert res["ok"] is False and res["status"] == 429
    assert res["body"] == "slow down"


@pytest.mark.parametrize(
    "url, path, host",
    [
        ("https://es.example.org/wiki/B\u00faho", "/wiki/B%C3%BAho", "es.example.org"),
        ("https://es.example.org/wiki/B%C3%BAho?q=a%26b&r=\u00f1 x", "/wiki/B%C3%BAho?q=a%26b&r=%C3%B1%20x", "es.example.org"),
        ("https://espa\u00f1a.example/a", "/a", "xn--espaa-rta.example"),
    ],
)
def test_url_con_tildes_se_envia_en_ascii(monkeypatch, url, path, host):
    # http.client rechaza lo no ASCII: sin codificar, una direccion en
    # castellano no se podia leer. Mutacion: quitar quote() o idna.
    pedidos = instalar(monkeypatch, [Resp(200, b"ok", {"Content-Type": "text/plain"})])
    W._pinned_fetch(url, timeout=5, method="GET", headers={}, data=None, lookup=lambda h: [PUBLICA])
    _, ip, _, sni, conn = pedidos[0]
    _, enviado, cabeceras = conn.requests[0]
    assert (ip, enviado, cabeceras["Host"], sni) == (PUBLICA, path, host, host)
    assert enviado.isascii()
