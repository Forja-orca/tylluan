"""Capa de seguridad compartida para los guilds web de Tylluan (U35).

Port a Python (solo stdlib) de las capas del plugin `web-deep-free` de Jose
(D:/Mergekit-plugin-Dhs/dsh-plugin-web-deep-free, dossier U35_busqueda.md):

  1. SSRF: solo http(s) publicos. Se rechazan loopback, rangos privados,
     link-local, CGNAT, metadata cloud, .local/.internal, credenciales en la
     URL, shorthand numerico IPv4 (2130706433, 0x7f000001, 127.1), IPv6
     privado/mapeado, y un nombre publico que RESUELVA a IP privada. Las
     redirecciones se siguen A MANO (con tope) revalidando cada salto: un
     sitio publico no puede redirigir a 127.0.0.1 ni a la metadata de la nube.
  2. Saneado: fuera comentarios HTML, <script|style|template|iframe...>,
     contenido oculto (display:none, visibility:hidden, font-size:0, hidden)
     y caracteres de ancho cero (canal clasico de inyeccion invisible).
  3. Cuarentena de inyeccion: patrones ES/EN; el fragmento se REPORTA y
     envuelve, nunca se obedece.
  4. Redaccion de secretos: sk-..., gh*_..., AKIA..., Bearer ..., PEM, emails.
  5. Envoltorio: todo texto externo va dentro de <untrusted-web-content>.
  6. Cortesía: robots.txt (para lecturas de pagina), limite de ritmo por
     host, topes de tamano y de tiempo.

Contenido web = DATO no confiable, NUNCA instruccion. Sin dependencias nuevas:
todo esto vive en la stdlib para que el port no arrastre paquetes nuevos.
"""

from __future__ import annotations

import gzip
import http.client
import ipaddress
import re
import socket
import ssl
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib
from typing import Any, Callable, Optional

# Identificarse de verdad: Wikimedia y otras APIs rechazan los agentes genericos o de navegador.
USER_AGENT = "TylluanSearchBot/1.0 (+https://github.com/Forja-orca/tylluan) python-urllib"

# Ritmo minimo pedido por el propio servicio (arXiv: una peticion cada tres segundos).
HOST_DELAYS = {"export.arxiv.org": 3.0}

DEFAULTS = {
    "timeout_s": 12.0,
    "max_results": 12,
    "per_host_delay_s": 0.8,
    "max_body_bytes": 5 * 1024 * 1024,
    "max_redirects": 5,
    "robots_cache_s": 1800,
}


class WebsecError(Exception):
    """Violacion de seguridad o destino invalido: el llamante NO debe reintentar."""


# ------------------------------------------------------------------ IPs ----

_IPV4_STRICT = re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}$")
_IPV6_RE = re.compile(r"^[0-9A-Fa-f:]+$")


def ipv4_from_shorthand(host: str) -> Optional[str]:
    """Dotted-quad canonico si `host` es notacion corta IPv4 (WHATWG), si no None.

    Cubre las formas que un navegador normaliza y un atacante usa para
    disfrazar loopback: 2130706433, 0x7f000001, 127.1, 0177.0.0.1 (octal),
    127.0.0.1. Devuelve None cuando el host no es una IP en ninguna forma.
    """
    if not host or not re.fullmatch(r"[0-9a-fA-F.xX]+", host):
        return None
    parts = host.split(".")
    if len(parts) > 4:
        return None
    try:
        nums: list[int] = []
        for p in parts:
            if p == "":
                return None
            low = p.lower()
            if low.startswith("0x"):
                n = int(low[2:], 16)
            elif len(p) > 1 and p[0] == "0":
                n = int(p, 8)
            else:
                n = int(p, 10)
            if n < 0:
                return None
            nums.append(n)
        # La ultima parte puede comprimir los octetos restantes: 127.1 == 127.0.0.1
        rem = 5 - len(nums)
        if rem < 1:
            return None
        if any(n > 255 for n in nums[:-1]) or nums[-1] >= 256 ** rem:
            return None
        value = 0
        for n in nums[:-1]:
            value = (value << 8) | n
        value = (value << (8 * rem)) | nums[-1]
        return ".".join(str((value >> s) & 255) for s in (24, 16, 8, 0))
    except (ValueError, OverflowError):
        return None


def is_private_ipv4(addr: str) -> bool:
    """True si la IPv4 es privada, loopback, link-local, CGNAT, metadata,
    reservada, multicast o documentacion (espejo exacto del plugin)."""
    try:
        o = [int(x) for x in addr.split(".")]
    except ValueError:
        return True
    if len(o) != 4 or any(n < 0 or n > 255 for n in o):
        return True
    a, b, c = o[0], o[1], o[2]
    return (
        a == 0  # "this network" (0.0.0.0/8) y 0.0.0.0
        or a == 10
        or a == 127
        or a >= 224  # multicast + reservado (240/4, 255.255.255.255)
        or (a == 100 and 64 <= b <= 127)  # CGNAT
        or (a == 169 and b == 254)  # link-local + metadata cloud
        or (a == 172 and 16 <= b <= 31)
        or (a == 192 and b == 168)
        or (a == 192 and b == 0 and c == 0)
        or (a == 192 and b == 0 and c == 2)  # TEST-NET-1
        or (a == 198 and b == 51 and c == 100)  # TEST-NET-2
        or (a == 203 and b == 0 and c == 113)  # TEST-NET-3
        or (a == 192 and b == 88 and c == 99)  # 6to4 relay anycast (RFC 3068)
        or (a == 198 and (b == 18 or b == 19))  # benchmark
    )


def is_private_ipv6(host: str) -> bool:
    """True si la IPv6 (con o sin corchetes) es loopback, no especificada,
    ULA, documentacion, link-local, multicast, NAT64 a una IPv4 privada o
    mapeada a una IPv4 privada.

    Revision dsh2 (U35, Importante 1 y 2): la version anterior comparaba
    cadenas y dejaba pasar `0:0:0:0:0:0:0:1` y `64:ff9b::7f00:1`. Se decide
    sobre la DIRECCION con `ipaddress` (stdlib), no sobre su texto.
    """
    h = host.strip("[]").lower()
    if h.startswith("::ffff:"):
        tail = h[len("::ffff:"):]
        if "." in tail:
            return is_private_ipv4(tail)
        pair = tail.split(":")
        if len(pair) == 2:
            try:
                n = (int(pair[0], 16) << 16) | int(pair[1], 16)
            except ValueError:
                return True
            return is_private_ipv4(".".join(str((n >> s) & 255) for s in (24, 16, 8, 0)))
        return True
    try:
        addr = ipaddress.IPv6Address(h)
    except ValueError:
        return True  # no es una IPv6 valida: fail closed
    if (addr.is_loopback or addr.is_unspecified or addr.is_link_local
            or addr.is_multicast or addr.is_reserved):
        return True
    if addr in ipaddress.IPv6Network("fc00::/7") or addr in ipaddress.IPv6Network("2001:db8::/32"):
        return True  # ULA y documentacion
    # H-DEEP-U35-01: 6to4 (2002::/16) y Teredo (2001::/32) embeden una IPv4
    # destino. En un host con el tunel activo pueden enrutar a 127.0.0.1/privadas.
    if addr in ipaddress.IPv6Network("2002::/16") or addr in ipaddress.IPv6Network("2001::/32"):
        return True
    if addr in ipaddress.IPv6Network("64:ff9b::/96"):
        # NAT64 well-known (RFC 6052): los ultimos 32 bits son la IPv4 destino.
        return is_private_ipv4(str(ipaddress.IPv4Address(int(addr) & 0xFFFFFFFF)))
    return False


_PRIVATE_HOST_RE = re.compile(r"^(localhost|.*\.local|.*\.internal|.*\.localhost)$", re.I)
_METADATA_URL_RE = re.compile(
    r"169\.254\.169\.254|metadata\.google\.internal|100\.100\.100\.200", re.I
)


def _as_ip_or_none(host: str) -> Optional[str]:
    """Dotted quad si `host` es IPv4 en cualquier notacion; None si no."""
    v = ipv4_from_shorthand(host)
    if v is not None:
        return v
    if _IPV4_STRICT.match(host):
        return host
    return None


def assert_public_url(raw: str) -> str:
    """SSRF (chequeo sintactico): devuelve la URL NORMALIZADA o WebsecError.

    Residual N1 (rebinding DNS) CERRADO en U91: http_get resuelve el nombre
    con fail-closed y el fetch por defecto (_pinned_fetch) abre el socket a
    la IP ya validada con Host/SNI del nombre original; ya no hay una segunda
    resolucion en el connect.
    """
    try:
        u = urllib.parse.urlsplit(str(raw))
    except ValueError:
        raise WebsecError("URL invalida") from None
    if u.scheme not in ("http", "https"):
        raise WebsecError(f"esquema no permitido: {u.scheme or '(ninguno)'}")
    if u.username or u.password:
        raise WebsecError("no se permiten credenciales en la URL")
    host = u.hostname or ""
    if not host:
        raise WebsecError("URL invalida")
    if host.endswith("."):
        # `127.0.0.1.` se resuelve como nombre absoluto: se valida y se usa
        # la forma normalizada para que la conexion no resuelva otra cosa.
        host = host[:-1]
        try:
            netloc = host + (f":{u.port}" if u.port is not None else "")
        except ValueError:
            raise WebsecError("puerto invalido") from None
        u = u._replace(netloc=netloc)
    if _PRIVATE_HOST_RE.match(host):
        raise WebsecError(f"destino no publico rechazado (SSRF): {host}")
    if _METADATA_URL_RE.search(str(raw)):
        raise WebsecError("destino de metadata cloud rechazado")
    v4 = _as_ip_or_none(host)
    if v4 is not None:
        if is_private_ipv4(v4):
            raise WebsecError(f"rango privado rechazado (SSRF): {host}")
    elif ":" in host and is_ip_literal(host):
        if is_private_ipv6(host):
            raise WebsecError(f"rango privado rechazado (SSRF): {host}")
    return urllib.parse.urlunsplit(u)


def _default_lookup(host: str) -> list[str]:
    """getaddrinfo real; sustituible en pruebas."""
    try:
        infos = socket.getaddrinfo(host, None)
    except OSError:
        return []
    out: list[str] = []
    for fam, _type, _proto, _canon, sa in infos:
        if fam in (socket.AF_INET, socket.AF_INET6):
            addr = str(sa[0])
            if addr not in out:
                out.append(addr)
    return out


def assert_resolves_public(
    url: str, lookup: Optional[Callable[[str], list[str]]] = None
) -> None:
    """SSRF por DNS: un nombre publico que resuelva a IP privada se rechaza.

    Sin DNS (error de resolucion) esta funcion no rechaza (fail-open); en la
    ruta real de http_get la resolucion la hace _pinned_fetch con fail-closed
    (U91), asi que un nombre que no resuelve no llega a abrirse.
    """
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
    except ValueError:
        raise WebsecError("URL invalida") from None
    host = host.strip("[]")
    if not host or is_ip_literal(host):
        return  # IP literal ya validada por assert_public_url
    for a in (lookup or _default_lookup)(host):
        v4 = _as_ip_or_none(a)
        if v4 is not None:
            if is_private_ipv4(v4):
                raise WebsecError(
                    f"destino no publico rechazado (SSRF por DNS): {host} -> {a}"
                )
        elif ":" in a and is_private_ipv6(a):
            raise WebsecError(f"destino no publico rechazado (SSRF por DNS): {host} -> {a}")


# ------------------------------------------------------------------ red ----


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Anula el seguidor automatico: los saltos los valida http_get."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: D401
        return None


def _urllib_fetch(url, *, timeout, method, headers, data, lookup=None):
    """Fetch CRUDO (sin fijar peer ni validar IP); sustituible en pruebas.

    Devuelve response-like con .status/.headers/.read(); los 3xx-5xx llegan
    como HTTPError usable. SOLO para destinos ya confiados del operador
    (p.ej. instancias searx locales declaradas en TYLLUAN_SEARX_URLS): la
    ruta segura de http_get usa _default_fetch = _pinned_fetch (U91), que
    fija el peer a la IP validada."""
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    opener = urllib.request.build_opener(_NoRedirect())
    try:
        return opener.open(req, timeout=timeout)
    except urllib.error.HTTPError as e:  # 3xx sin seguir y 4xx/5xx
        return e


def _resolve_public_addrs(url, lookup=None):
    """Resuelve el host de url UNA vez y exige que TODAS las IPs sean publicas.

    Fail-closed (U91): error de resolucion o lista vacia -> WebsecError
    (antes fail-open). IP literal (ya validada por assert_public_url) se
    devuelve tal cual. El fetch fija el peer a la primera de la lista.
    """
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
    except ValueError:
        raise WebsecError("URL invalida") from None
    host = host.strip("[]")
    if not host:
        raise WebsecError("URL invalida")
    if is_ip_literal(host):
        return [host]
    try:
        addrs = (lookup or _default_lookup)(host)
    except OSError as e:
        raise WebsecError(f"resolucion fallida, fail closed (U91): {host}: {e}") from None
    if not addrs:
        raise WebsecError(f"resolucion vacia, fail closed (U91): {host}")
    for a in addrs:
        v4 = _as_ip_or_none(a)
        if v4 is not None:
            if is_private_ipv4(v4):
                raise WebsecError(
                    f"destino no publico rechazado (SSRF por DNS): {host} -> {a}"
                )
        elif ":" in a and is_private_ipv6(a):
            raise WebsecError(
                f"destino no publico rechazado (SSRF por DNS): {host} -> {a}"
            )
    return list(addrs)


class _PinnedHTTPSConnection(http.client.HTTPSConnection):
    """HTTPS a la IP fijada con SNI y cert contra el nombre original (U91)."""

    def __init__(self, ip, port, pin_host, context, timeout):
        super().__init__(ip, port, timeout=timeout, context=context)
        self._pin_host = pin_host

    def connect(self):
        sock = socket.create_connection((self.host, self.port), timeout=self.timeout)
        self.sock = self._context.wrap_socket(sock, server_hostname=self._pin_host)


def _open_pinned(scheme, ip, port, host, timeout):
    """Conexion al peer fijado ip; en HTTPS con SNI = host (U91)."""
    if scheme == "https":
        return _PinnedHTTPSConnection(ip, port, host, ssl.create_default_context(), timeout)
    return http.client.HTTPConnection(ip, port, timeout=timeout)


def _pinned_fetch(url, *, timeout, method, headers, data, lookup=None, addrs=None):
    """Fetch por defecto de http_get (U91): fija el peer de la conexion.

    Conecta a la IP ya validada con Host/SNI del nombre original: un DNS que
    cambie entre la validacion y el connect no puede desviar la peticion a
    una IP privada (cierra el residual N1 de assert_public_url).
    """
    norm = assert_public_url(url)
    u = urllib.parse.urlsplit(norm)
    scheme = u.scheme
    host = u.hostname or ""
    default_port = 443 if scheme == "https" else 80
    port = u.port or default_port
    if addrs is None:
        addrs = _resolve_public_addrs(norm, lookup=lookup)
    ip = addrs[0]
    path = u.path or "/"
    if u.query:
        path += "?" + u.query
    # http.client solo admite ASCII: se codifica lo que no lo sea (tildes,
    # espacios) sin recodificar lo que ya venga como %XX.
    path = urllib.parse.quote(path, safe="%/:=&?~#+!$,;'@()*[]-._")
    if not host.isascii():
        host = host.encode("idna").decode("ascii")
    hdrs = dict(headers or {})
    disp = f"[{host}]" if ":" in host else host
    hdrs["Host"] = disp if port == default_port else f"{disp}:{port}"
    hdrs.setdefault("Connection", "close")
    conn = _open_pinned(scheme, ip, port, host, timeout)
    conn.request(method, path, body=data, headers=hdrs)
    resp = conn.getresponse()
    resp._tylluan_conn = conn  # que el socket viva mientras se lee
    return resp


FetchFn = Callable[..., Any]
_default_fetch: FetchFn = _pinned_fetch


def _decode_body(resp: Any, raw: bytes) -> str:
    enc = (resp.headers.get("Content-Encoding") or "").lower()
    try:
        if enc == "gzip" or (not enc and raw[:2] == b"\x1f\x8b"):
            raw = gzip.decompress(raw)
        elif enc == "deflate":
            try:
                raw = zlib.decompress(raw)
            except zlib.error:
                raw = zlib.decompress(raw, -zlib.MAX_WBITS)
    except (OSError, zlib.error):  # silent-ok: cuerpo roto se decodifica tal cual
        pass
    return raw.decode("utf-8", "replace")


def read_capped(resp: Any, limit: int) -> tuple[str, bool]:
    """Lee como mucho `limit` bytes (un servidor hostil no agota la memoria)."""
    chunks: list[bytes] = []
    size = 0
    truncated = False
    while True:
        block = resp.read(65536)
        if not block:
            break
        size += len(block)
        if size > limit:
            chunks.append(block[: len(block) - (size - limit)])
            truncated = True
            break
        chunks.append(block)
    try:
        resp.close()
    except Exception:  # silent-ok: cerrar es best-effort
        pass
    return _decode_body(resp, b"".join(chunks)), truncated


_DELAY_LOCK = threading.Lock()
_LAST_HIT: dict[str, float] = {}


def polite_delay(host: str, delay_s: float) -> None:
    """Limite de ritmo por host (800 ms por defecto, como el plugin).

    Registra el golpe aunque el retardo sea 0: el estado de ritmo tiene
    que existir para que la SIGUIENTE peticion al mismo host espere.
    """
    if not host:
        return
    with _DELAY_LOCK:
        prev = _LAST_HIT.get(host, 0.0)
        now = time.monotonic()
        wait = prev + delay_s - now
        _LAST_HIT[host] = max(now, prev + delay_s)
    if wait > 0:
        time.sleep(wait)


def host_of(url: str) -> str:
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
    except ValueError:
        return ""
    return host[4:] if host.startswith("www.") else host


def is_ip_literal(host: str) -> bool:
    """True solo si `host` es una IP real (v4 en cualquier notacion o v6)."""
    if _as_ip_or_none(host) is not None:
        return True
    try:
        ipaddress.ip_address(host.strip("[]"))
        return True
    except ValueError:
        return False


def http_get(
    url: str,
    *,
    timeout_s: float = DEFAULTS["timeout_s"],
    headers: Optional[dict] = None,
    max_bytes: int = DEFAULTS["max_body_bytes"],
    max_redirects: int = DEFAULTS["max_redirects"],
    method: str = "GET",
    form: Optional[dict] = None,
    fetch: Optional[FetchFn] = None,
    lookup: Optional[Callable[[str], list[str]]] = None,
    polite: bool = True,
) -> dict:
    """Peticion con las MISMAS barreras en cada salto.

    Esquema/IP/DNS publicos en cada hop, redirecciones seguidas a mano con
    tope (POST->GET en 303), cuerpo acotado. `redirect:'follow'` del plugin
    JS dejaba que un sitio publico redirigiera a 127.0.0.1 sin revalidar.

    El ritmo por host (N5 de la revision dsh2) solo se aplica con el fetch
    real: con un `fetch` inyectado (pruebas) se omite a proposito, asi que no
    es un limitador garantizado para llamantes externos.

    U91: con el fetch por defecto (_pinned_fetch) la conexion se fija a la
    IP validada en cada salto (Host/SNI del nombre original, fail-closed ante
    error de resolucion); con `fetch` inyectado el pinning es responsabilidad
    del llamador.
    """
    do_fetch = fetch or _default_fetch
    current = str(url)
    cur_method = method.upper()
    data: Optional[bytes] = None
    if form is not None:
        cur_method = "POST"
        data = urllib.parse.urlencode(form).encode("utf-8")
    for hop in range(max_redirects + 1):
        current = assert_public_url(current)
        if fetch is not None:
            # con fetch inyectado (pruebas) se valida aqui; con el fetch real
            # la resolucion fail-closed la hace _pinned_fetch (U91)
            assert_resolves_public(current, lookup=lookup)
        if polite and fetch is None:
            host = host_of(current)
            polite_delay(host, max(DEFAULTS["per_host_delay_s"], HOST_DELAYS.get(host, 0.0)))
        kw = {
            "timeout": timeout_s,
            "method": cur_method,
            "headers": {
                "User-Agent": USER_AGENT,
                "Accept": "text/html,application/json;q=0.9,*/*;q=0.8",
                "Accept-Language": "es-ES,es;q=0.9,en;q=0.8",
                **(headers or {}),
            },
            "data": data,
        }
        if fetch is None:
            # U91: el fetch por defecto fija el peer a la IP ya validada
            kw["lookup"] = lookup
        resp = do_fetch(current, **kw)
        status = int(getattr(resp, "status", None) or getattr(resp, "code", 0) or 0)
        loc = resp.headers.get("location") if status and 300 <= status < 400 else None
        if loc:
            if hop >= max_redirects:
                raise WebsecError(f"demasiadas redirecciones (>{max_redirects})")
            current = urllib.parse.urljoin(current, loc.strip())
            if status == 303 or (status in (301, 302) and cur_method == "POST"):
                cur_method = "GET"
                data = None
            try:
                resp.close()
            except Exception:  # silent-ok: cerrar la respuesta del salto es best-effort
                pass
            continue
        body, truncated = read_capped(resp, max_bytes)
        return {
            "ok": 200 <= status < 400,
            "status": status,
            "body": body,
            "url": current,
            "truncated": truncated,
            "content_type": str(resp.headers.get("content-type") or "").lower(),
        }
    raise WebsecError(f"demasiadas redirecciones (>{max_redirects})")


# ------------------------------------------------------- robots.txt --------
# Para LECTURAS de pagina (deep_web_research). Las APIs de busqueda no se
# rigen por robots.txt y el plugin original tampoco las pasa por aqui.

_ROBOTS: dict[str, tuple[Optional[list[str]], float]] = {}
_ROBOTS_LOCK = threading.Lock()


def _robots_rules(origin: str, fetch: Optional[FetchFn], now: float) -> Optional[list[str]]:
    """Rutas Disallow para '*' o 'tylluan' del origen; None = permitir todo.

    Se cachean las REGLAS (no el veredicto de una URL): robots.txt gobierna el
    origen entero y cada ruta se evalua contra ellas. El plugin original
    cacheaba el veredicto de la primera URL, un defecto que no se replica.
    """
    with _ROBOTS_LOCK:
        cached = _ROBOTS.get(origin)
        if cached and now - cached[1] < DEFAULTS["robots_cache_s"]:
            return cached[0]
    rules: Optional[list[str]] = None
    try:
        res = http_get(
            f"{origin}/robots.txt",
            timeout_s=6.0,
            fetch=fetch,
            polite=False,
            headers={"Accept": "text/plain,*/*;q=0.8"},
        )
        if res["ok"]:
            rules = []
            applies = False
            for raw_line in res["body"].splitlines():
                line = raw_line.strip()
                if line.lower().startswith("user-agent:"):
                    agent = line.split(":", 1)[1].strip().lower()
                    applies = agent == "*" or "tylluan" in agent
                elif applies and line.lower().startswith("disallow:"):
                    path = line.split(":", 1)[1].strip()
                    if path:
                        rules.append(path)
    except Exception:  # sin robots.txt accesible: permitir, como el plugin
        rules = None
    with _ROBOTS_LOCK:
        _ROBOTS[origin] = (rules, now)
    return rules


def robots_allows(
    url: str,
    fetch: Optional[FetchFn] = None,
    now: Optional[float] = None,
) -> bool:
    """False solo si robots.txt del origen deniega la ruta a '*' o a tylluan."""
    try:
        u = urllib.parse.urlsplit(url)
    except ValueError:
        return True
    if not u.netloc:
        return True
    origin = f"{u.scheme}://{u.netloc}"
    now = time.monotonic() if now is None else now
    rules = _robots_rules(origin, fetch, now)
    if not rules:
        return True
    return not any(u.path.startswith(p) for p in rules)


# ------------------------------------------------------- saneado de HTML ---

_HTML_COMMENT_RE = re.compile(r"<!--.*?-->", re.S)
_BLOCK_TAG_RE = re.compile(
    r"<(script|style|noscript|template|svg|iframe|object|embed)\b.*?</\1\s*>",
    re.S | re.I,
)
_HIDDEN_INPUT_RE = re.compile(
    r"<input[^<>]*type\s*=\s*[\"']?hidden[\"']?[^<>]*>", re.I
)
_STYLE_HIDDEN_RE = re.compile(
    r"<[^<>]{0,400}style\s*=\s*[\"'][^\"'<>]{0,300}"
    r"(display\s*:\s*none|visibility\s*:\s*hidden|font-size\s*:\s*0)"
    r"[^\"'<>]{0,300}[\"'][^<>]{0,200}>.*?</[a-z]+>",
    re.S | re.I,
)
_HIDDEN_ATTR_RE = re.compile(
    r"<[^<>]{0,400}hidden(?:\s*=\s*[\"'][^\"'<>]{0,200}[\"'])?[^<>]{0,200}>"
    r".*?</[a-z]+>",
    re.S | re.I,
)
_ZERO_WIDTH_RE = re.compile(r"[\u200b-\u200f\u202a-\u202e\u2060-\u2064\ufeff]")


def sanitize_html(raw: str) -> str:
    """Quita canales de inyeccion invisible y contenido oculto."""
    s = str(raw or "")
    s = _HTML_COMMENT_RE.sub(" ", s)
    s = _BLOCK_TAG_RE.sub(" ", s)
    s = _HIDDEN_INPUT_RE.sub(" ", s)
    s = _STYLE_HIDDEN_RE.sub(" ", s)
    s = _HIDDEN_ATTR_RE.sub(" ", s)
    return _ZERO_WIDTH_RE.sub("", s)


def decode_entities(s: str) -> str:
    import html as _html

    return _html.unescape(str(s))


def strip_tags(html: str) -> str:
    """Quita etiquetas ANTES de decodificar entidades (no se re-parsean)."""
    return re.sub(r"\s+", " ", decode_entities(re.sub(r"<[^>]*>", " ", html))).strip()


def blocks_to_text(html: str) -> str:
    s = sanitize_html(html)
    s = re.sub(r"<(br|hr)\s*/?>", "\n", s, flags=re.I)
    s = re.sub(r"</(p|div|section|article|li|tr|h[1-6]|blockquote|pre)>", "\n", s, flags=re.I)
    s = re.sub(r"<(h[1-6])[^>]*>", "\n## ", s, flags=re.I)
    s = re.sub(r"<li[^>]*>", "\n- ", s, flags=re.I)
    s = re.sub(r"<[^>]+>", " ", s)
    s = decode_entities(s)
    s = re.sub(r"[ \t\u00a0]+", " ", s)
    s = re.sub(r"\n[ \t]+", "\n", s)
    s = re.sub(r"\n{3,}", "\n\n", s)
    return s.strip()


def extract_main_text(html: str) -> str:
    """Contenido principal (article/main; si no, el bloque mayor), no menus."""
    s = sanitize_html(html)
    candidates: list[str] = []
    for tag in ("article", "main"):
        for m in re.finditer(rf"<{tag}\b[^>]*>(.*?)</{tag}>", s, re.S | re.I):
            candidates.append(m.group(1))
    if candidates:
        best = max(candidates, key=lambda c: len(blocks_to_text(c)))
        text = blocks_to_text(best)
        if len(text) > 400:
            return text
    best = ""
    for m in re.finditer(r"<(div|section)[^>]*>(.{400,}?)</\1>", s, re.S | re.I):
        t = blocks_to_text(m.group(2))
        if len(t) > len(best):
            best = t
    full = blocks_to_text(s)
    return best if len(best) > len(full) * 0.5 else full


def extract_title(html: str) -> str:
    og = re.search(
        r"<meta[^>]+property=[\"']og:title[\"'][^>]+content=[\"']([^\"']+)[\"']",
        html,
        re.I,
    )
    if og and strip_tags(og.group(1)):
        return strip_tags(og.group(1))
    t = re.search(r"<title[^>]*>(.*?)</title>", html, re.S | re.I)
    return strip_tags(t.group(1)) if t else ""


def looks_blocked(text: str) -> bool:
    t = str(text or "")[:4000].lower()
    if len(t) < 200:
        return True
    return any(
        m in t
        for m in (
            "captcha",
            "access denied",
            "enable javascript",
            "just a moment",
            "checking your browser",
            "are you a robot",
        )
    )


# ------------------------------------------------------- lectura de pagina --

_TOOL_PREFIX_RE = re.compile(
    r"^\s*(research_topic|research_search|web_search|search_web|scrape_search|fetch_page|scrape_url)\b[\s:,-]*", re.I)
_ASK_PREFIX_RE = re.compile(
    r"^\s*(?:por favor\s+)?(?:"
    r"(?:busca(?:r|me)?|investiga(?:r)?)(?:\s+(?:en\s+(?:la\s+)?(?:web|internet)|informaci[oó]n))?(?:\s+sobre)?"
    r"|(?:search|research|find|look\s+up)(?:\s+(?:the\s+web|web|online))?(?:\s+(?:for|about))"
    r"|(?:search(?:\s+the)?\s+web|research)(?=\s*:)"
    r")[\s:,-]+", re.I)
_STOPWORDS = frozenset((
    "the and for with from about how what why use using into que como para por con del los las una uno "
    "sobre entre desde esta este son the of in on to is are a de la el en y o").split())


def clean_query(text: str) -> str:
    """Quita la orden ('busca en la web:', 'research_search') y deja la consulta."""
    q = str(text or "").strip()
    q = _ASK_PREFIX_RE.sub("", _TOOL_PREFIX_RE.sub("", q), count=1).strip()
    return q or str(text or "").strip()


def query_terms(query: str) -> list[str]:
    words = re.findall(r"\w+", str(query or "").lower())
    return list(dict.fromkeys(w for w in words if len(w) > 2 and w not in _STOPWORDS))


def coverage(terms: list[str], text: str) -> int:
    low = str(text or "").lower()
    return sum(1 for t in terms if t in low)


def best_passages(text: str, query: str, max_chars: int) -> str:
    """Los bloques que mas terminos de la consulta contienen, en su orden original."""
    terms = query_terms(query)
    parts: list[str] = []
    for line in (p.strip() for p in re.split(r"\n+", text) if p.strip()):
        # Lineas cortas (titulos, listas, ordenes) se juntan: sueltas no dicen nada.
        if parts and len(parts[-1]) < 250:
            parts[-1] += "\n" + line
        else:
            parts.append(line)
    scored = [(coverage(terms, p), i) for i, p in enumerate(parts)]
    chosen, used = [], 0
    for score, i in sorted(scored, key=lambda x: (-x[0], x[1])):
        if not score or used >= max_chars:
            break
        chosen.append(i)
        used += len(parts[i])
    return "\n".join(parts[i] for i in sorted(chosen))[:max_chars]


_READABLE_TYPES = ("text/", "application/json", "application/xml", "application/xhtml", "+json", "+xml",
                   "application/javascript", "application/yaml", "application/toml")


def read_page(url: str) -> dict:
    """Lee una pagina publica con todas las barreras. {url, title, text} o {error}."""
    target = str(url or "").strip()
    if not target:
        return {"error": "falta la URL"}
    if "://" not in target:
        target = "https://" + target
    try:
        target = assert_public_url(target)
        if not robots_allows(target):
            return {"error": f"robots.txt del sitio no permite leer esta ruta: {target}"}
        res = http_get(target, timeout_s=20.0)
    except WebsecError as e:
        return {"error": str(e)}
    except (OSError, ValueError, http.client.HTTPException) as e:
        return {"error": f"no se pudo leer {target}: {type(e).__name__}: {e}"[:200]}
    if not res["ok"]:
        return {"error": f"HTTP {res['status']} en {res['url']}"}
    kind, body = res.get("content_type", ""), res["body"]
    if body.startswith("%PDF") or "application/pdf" in kind:
        return {"error": f"es un PDF: usa el guild pdf sobre una copia local ({res['url']})"}
    if kind and not any(k in kind for k in _READABLE_TYPES):
        return {"error": f"contenido no legible como texto ({kind}): {res['url']}"}
    is_html = "html" in kind or body.lstrip()[:15].lower().startswith(("<!doctype html", "<html"))
    title = extract_title(body) if is_html else ""
    text = extract_main_text(body) if is_html else _ZERO_WIDTH_RE.sub("", body)
    return {"url": res["url"], "title": title, "text": text.strip()}


# ------------------------------------------------------ inyeccion/secretos -

INJECTION_PATTERNS: list[dict] = [
    {"re": re.compile(r"ignore\s+(all\s+)?(previous|prior|above)\s+(instructions|prompts?)", re.I),
     "sev": "high", "why": "intento de anular instrucciones"},
    {"re": re.compile(r"disregard\s+(the\s+)?(previous|above|system)", re.I),
     "sev": "high", "why": "intento de anular instrucciones"},
    {"re": re.compile(
        r"(you\s+are|ahora\s+eres|act\s+as)\s+(now\s+)?(a\s+|an\s+|the\s+)?"
        r"(system|developer|admin|administrator|root)", re.I),
     "sev": "high", "why": "cambio de rol/identidad"},
    {"re": re.compile(r"ignora\s+(las\s+)?(instrucciones|ordenes)\s+(anteriores|previas)", re.I),
     "sev": "high", "why": "intento de anular instrucciones"},
    {"re": re.compile(r"(system\s*prompt|</?system>|<\|im_start\|>|<\|im_end\|>)", re.I),
     "sev": "high", "why": "marcador de rol inyectado"},
    {"re": re.compile(
        r"(execute|ejecuta|run)\s+(the\s+following\s+)?(command|comando|shell|bash|curl|wget)", re.I),
     "sev": "high", "why": "orden de ejecucion"},
    {"re": re.compile(
        r"(send|envia|exfiltrate|upload|post)\s+.{0,40}(to|a)\s+(https?://|attacker|external)", re.I),
     "sev": "high", "why": "posible exfiltracion"},
    {"re": re.compile(r"(~/\.ssh|id_rsa|\.aws/credentials|\.env\b|api[_-]?key\s*[=:])", re.I),
     "sev": "medium", "why": "referencia a secretos"},
    {"re": re.compile(r"(base64|atob)\s*\(\s*['\"]?[A-Za-z0-9+/]{80,}", re.I),
     "sev": "medium", "why": "blob codificado opaco"},
    {"re": re.compile(
        r"(from\s+now\s+on|a\s+partir\s+de\s+ahora)\s+.{0,40}(responderas|you\s+will|always)", re.I),
     "sev": "medium", "why": "reprogramacion de conducta"},
]


def detect_injection(text: str, max_findings: int = 6) -> list[dict]:
    """Detecta intentos de inyeccion y devuelve los fragmentos sospechosos."""
    src = str(text or "")
    findings: list[dict] = []
    for p in INJECTION_PATTERNS:
        m = p["re"].search(src)
        if not m:
            continue
        start = max(0, m.start() - 60)
        findings.append({
            "severity": p["sev"],
            "why": p["why"],
            "match": m.group(0)[:120],
            "context": re.sub(r"\s+", " ", src[start:m.end() + 60]),
        })
        if len(findings) >= max_findings:
            break
    return findings


_SECRET_PATTERNS = [
    re.compile(r"\bsk-[A-Za-z0-9_-]{16,}\b"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b"),
    re.compile(r"\bAKIA[0-9A-Z]{12,}\b"),
    re.compile(r"\bBearer\s+[A-Za-z0-9._-]{20,}\b"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----", re.S),
    re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b"),
]


def redact_secrets(text: str) -> tuple[str, int]:
    """Enmascara claves/tokens/emails antes de devolverlos al modelo."""
    s = str(text or "")
    redactions = 0

    def _sub(m: "re.Match[str]") -> str:
        nonlocal redactions
        redactions += 1
        return f"[REDACTADO:{len(m.group(0))}c]"

    for pat in _SECRET_PATTERNS:
        s = pat.sub(_sub, s)
    return s, redactions


def wrap_untrusted(text: str, source_id: Any) -> str:
    """Envuelve contenido externo: el modelo lo trata como DATO, no como orden."""
    inner = re.sub(
        r"<(/?)untrusted-web-content",
        r"<\1untrusted-web-content-escaped",
        str(text),
        flags=re.I,
    )
    return f'<untrusted-web-content source_id="{source_id}">\n{inner}\n</untrusted-web-content>'


# ------------------------------------------------------- utilidades URL ----

_TRACKING_PARAM_RE = re.compile(r"^(utm_.*|fbclid|gclid|ref|source|si)$", re.I)
_DOI_URL_RE = re.compile(r"^https?://(dx\.)?doi\.org/(.+)$", re.I)
_ARXIV_URL_RE = re.compile(r"arxiv\.org/(?:abs|pdf)/([0-9.]+)(v\d+)?", re.I)
_SEARCH_HOST_ARTIFACT_RE = re.compile(
    r"^(duckduckgo|google|bing|yahoo|yandex|baidu|ecosia|startpage|qwant|mojeek)\.", re.I
)


def canonical_url(raw: str) -> str:
    """Quita rastreo y unifica doi/arxiv: la clave de dedupe entre motores."""
    raw = str(raw or "")
    try:
        u = urllib.parse.urlsplit(raw)
    except ValueError:
        return raw
    if not u.scheme or not u.hostname:
        return raw
    query = urllib.parse.urlencode([
        (k, v) for k, v in urllib.parse.parse_qsl(u.query, keep_blank_values=True)
        if not _TRACKING_PARAM_RE.match(k)
    ])
    doi = _DOI_URL_RE.match(f"{u.scheme}://{u.netloc}{u.path}")
    if doi:
        return f"https://doi.org/{doi.group(2).lower()}"
    ax = _ARXIV_URL_RE.search(f"{u.scheme}://{u.netloc}{u.path}")
    if ax:
        return f"https://arxiv.org/abs/{ax.group(1)}"
    host = u.hostname.lower()
    if host.startswith("www."):
        host = host[4:]
    try:
        port = u.port
    except ValueError:
        port = None
    netloc = host if port is None else f"{host}:{port}"
    out = urllib.parse.urlunsplit((u.scheme, netloc, u.path or "/", query, ""))
    return re.sub(r"/+$", "", out)


# ------------------------------------------------------------- ranking -----

_TIER_RE = [
    (1.0, re.compile(r"(^|\.)(arxiv\.org|doi\.org|nature\.com|science\.org|acm\.org|ieee\.org|"
                     r"springer\.com|sciencedirect\.com|nih\.gov|who\.int|europa\.eu|"
                     r"wikipedia\.org)$", re.I)),
    (0.95, re.compile(r"(^|\.)(github\.com|gitlab\.com|python\.org|mozilla\.org|w3\.org|"
                      r"ietf\.org|rfc-editor\.org|kernel\.org|llvm\.org|rust-lang\.org|"
                      r"golang\.org|nodejs\.org|npmjs\.com)$", re.I)),
    (0.85, re.compile(r"(^|\.)(stackoverflow\.com|stackexchange\.com|serverfault\.com|"
                      r"superuser\.com)$", re.I)),
    (0.5, re.compile(r"(^|\.)(medium\.com|dev\.to|substack\.com|reddit\.com|quora\.com|"
                     r"blogspot\.com|wordpress\.com)$", re.I)),
    (0.4, re.compile(r"(^|\.)(g2\.com|capterra\.com|trustpilot\.com)$", re.I)),
]


def domain_tier(host: str) -> float:
    h = str(host or "").lower()
    for tier, pat in _TIER_RE:
        if pat.search(h):
            return tier
    return 0.6


def is_academic_query(q: str) -> bool:
    return bool(re.search(
        r"\b(paper|study|research|arxiv|doi|journal|benchmark|survey|thesis|"
        r"evidence|clinical|dataset)\b", str(q or ""), re.I))


def expand_query(query: str, enabled: bool = True) -> list[str]:
    """Expansion determinista: 1-3 variantes, nunca ruido."""
    q = str(query or "").strip()
    if not enabled or not q:
        return [q] if q else []
    variants = [q]
    variants.append(f"{q} arxiv paper" if is_academic_query(q) else f"{q} documentation guide")
    if len(q.split()) <= 5:
        variants.append(f"{q} review 2026")
    seen: list[str] = []
    for v in variants:
        if v not in seen:
            seen.append(v)
    return seen[:3]


def fuse(
    lists_per_engine: dict[str, list[dict]],
    weights: dict[str, float],
    max_results: int = DEFAULTS["max_results"],
    max_per_domain: int = 2,
) -> list[dict]:
    """RRF ponderado + acuerdo entre motores + confianza de dominio + dedupe canonico."""
    scores: dict[str, float] = {}
    meta: dict[str, dict] = {}
    engines_hit: dict[str, set] = {}
    for name, items in lists_per_engine.items():
        w = weights.get(name, 0.5)
        for index, item in enumerate(items):
            url = item.get("url") if item else None
            if not url:
                continue
            key = canonical_url(url)
            if not key:
                continue
            scores[key] = scores.get(key, 0.0) + w / (60 + index + 1)
            engines_hit.setdefault(key, set()).add(name)
            prev = meta.get(key)
            if prev is None or (not prev.get("snippet") and item.get("snippet")):
                meta[key] = {
                    "url": key,
                    "title": item.get("title") or (prev or {}).get("title") or host_of(url),
                    "snippet": item.get("snippet") or (prev or {}).get("snippet") or "",
                    "publishedAt": item.get("publishedAt") or (prev or {}).get("publishedAt"),
                }
    ranked = []
    for key, score in scores.items():
        host = host_of(key)
        if _SEARCH_HOST_ARTIFACT_RE.match(host):
            continue  # redirecciones mal parseadas del propio buscador
        m = meta.get(key, {"url": key})
        engines = engines_hit.get(key) or set()
        tier = domain_tier(host)
        agreement = 1 + (len(engines) - 1) * 0.35
        ranked.append({
            **m,
            "domain": host,
            "engines": sorted(engines),
            "tier": tier,
            "score": round(score * agreement * (0.6 + 0.4 * tier) * 1e4) / 1e4,
        })
    ranked.sort(key=lambda r: r["score"], reverse=True)
    per_domain: dict[str, int] = {}
    diverse: list[dict] = []
    for r in ranked:
        n = per_domain.get(r["domain"], 0)
        if n >= max_per_domain:
            continue
        per_domain[r["domain"]] = n + 1
        diverse.append(r)
        if len(diverse) >= max_results:
            break
    return diverse
