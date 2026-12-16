"""U03-FIX (REV-U03-GUILD T6313/T6315): guilds/core/repo_import.py no debe poner el token
en la URL (el kernel lo rechaza 401 query_token_rejected), mission_list no debe enviar
limit (el handler REST no lo soporta), mission_create debe propagar el ok del kernel,
y el fichero debe terminar en newline. Cada test falla ANTES del fix (mutacion rojo/verde)."""
import json
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent.parent.parent))

from guilds.core import repo_import

REPO = pathlib.Path(__file__).resolve().parent.parent.parent


def _fake_urlopen(captured, body: str):
    class Resp:
        def __enter__(self):
            return self

        def __exit__(self, *a):
            return False

        def read(self, n=-1):
            # repo_import.py (A-19) llama read(n) con limite acotado; el
            # fake refleja la API real de urllib (read(n=-1)).
            return body.encode()

    def fake(req, timeout=None):
        captured.append(req)
        return Resp()

    return fake


def test_mcp_call_no_usa_query_token(monkeypatch):
    """Fix 1: solo cabecera Authorization; ?token= provoca 401 query_token_rejected."""
    captured = []
    monkeypatch.setattr(repo_import.kernel_auth, "resolve_kernel_token", lambda: "tok-secreto")
    monkeypatch.setattr(
        repo_import.kernel_auth,
        "kernel_headers",
        lambda extra=None: {"Authorization": "Bearer tok-secreto", **(extra or {})},
    )
    monkeypatch.setattr(
        repo_import.urllib.request,
        "urlopen",
        _fake_urlopen(captured, '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'),
    )
    repo_import._mcp_call_tool("tylluan_do", {"intent": "x"})
    url = captured[0].full_url
    assert "token=" not in url, f"U03-FIX 1: token en la URL -> 401 en el kernel: {url}"
    assert captured[0].get_header("Authorization") == "Bearer tok-secreto"


def test_mission_list_no_envia_limit(monkeypatch):
    """Nit: el handler REST no lee Query; el guild no debe enviar ?limit=."""
    paths = []
    monkeypatch.setattr(repo_import, "_get", lambda p: (paths.append(p), {"missions": []})[1])
    out = json.loads(repo_import.mission_list())
    assert out["ok"] is True
    assert "limit=" not in paths[0], f"U03-FIX 2a: limit enviado pero ignorado por el kernel: {paths[0]}"


def test_mission_create_propaga_ok_del_kernel(monkeypatch):
    """Nit: ok:true forzado aunque el kernel diga ok:false."""
    monkeypatch.setattr(
        repo_import, "_mcp_call_tool", lambda tool, args: {"ok": False, "error": "rechazado"}
    )
    out = json.loads(repo_import.mission_create(url="https://github.com/o/r"))
    assert out["ok"] is False, f"U03-FIX 2b: ok debe propagar el del kernel: {out}"


def test_guild_termina_en_newline():
    src = (REPO / "guilds/core/repo_import.py").read_text(encoding="utf-8")
    assert src.endswith("\n"), "U03-FIX 2c: falta newline final en repo_import.py"
