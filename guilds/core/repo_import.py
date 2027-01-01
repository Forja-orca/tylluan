"""Repo-import guild — misiones de importación de repositorios (fase 1, inerte).

U03 fase guild (alt. A de DISENO_U03_GUILD.md, GO TL T6251): expone las misiones
de importación de repos a los agentes. Fase 1 es INERTE: crear una misión solo
la deja en `cuarentena` (el kernel valida la URL fail-closed anti-SSRF y persiste
el nodo `type='repo_import'`); NUNCA se clona, descarga o ejecuta nada del repo
(ADR-033 decisión 5: el clone es fase posterior con aprobación humana).

Auth: este guild usa su token agent-class (TYLLUAN_GUILD_TOKEN, D-34).
- Lectura (list/get): GET /api/v1/repo-import es agent-class desde esta fase.
- Creación: POST /api/v1/repo-import sigue siendo clase Operador, así que
  `mission_create` no llama al REST: envía el intent «importa el repo <url>»
  por `tylluan_do` vía el MCP stateless del kernel (el handler_do intercepta el
  intent y crea la misión con la misma auditoría y el mismo id determinista).

Sólo habla con el kernel en loopback. La validación SSRF vive en el kernel
(`api_repo_import.rs`); aquí sólo se propaga el error.
"""

import json
import os
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from mcp.server.fastmcp import FastMCP

from guilds.core import kernel_auth

# sólo loopback al kernel (KERNEL_BASE)
CAPABILITIES = {
    "process_execution": False,
    "filesystem_scope": [],
    "network_hosts": [],
}

mcp = FastMCP("repo_import")

STATELESS_MCP_VERSION = "2026-07-28"


def _kernel_base() -> str:
    if "KERNEL_BASE" in os.environ:
        return os.environ["KERNEL_BASE"]
    port_file = Path(__file__).resolve().parent.parent.parent / "data" / "active_port.json"
    try:
        data = json.loads(port_file.read_text())
        port = data.get("port", 47004)
        return f"http://127.0.0.1:{port}"
    except Exception:
        return "http://127.0.0.1:47004"


KERNEL_BASE = _kernel_base()


def _get(path: str) -> dict:
    req = urllib.request.Request(f"{KERNEL_BASE}{path}", headers=kernel_auth.kernel_headers())
    with urllib.request.urlopen(req, timeout=10) as r:
        # C-05: respuesta acotada por chunks (kernel local, sin cota era OOM).
        raw = r.read(16 * 1024 * 1024 + 1)
        if len(raw) > 16 * 1024 * 1024:
            raise ValueError("kernel response exceeds 16 MiB")
        return json.loads(raw)


def _kernel_error(e: urllib.error.HTTPError) -> str:
    try:
        detail = json.loads(e.read(64 * 1024)) if e.fp else {}
        return detail.get("error") or detail.get("message") or str(detail)
    except Exception:
        return f"HTTP {e.code}"


def _mcp_call_tool(tool: str, arguments: dict) -> dict:
    """Llamada stateless al MCP del kernel (una POST autocontenida, sin sesión)."""
    # U03-FIX: sin ?token= en la URL — el kernel rechaza credenciales por query
    # (401 query_token_rejected, U67f); la cabecera Authorization ya autentica.
    url = f"{KERNEL_BASE}/mcp"
    body = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": arguments,
            "_meta": {"io.modelcontextprotocol/protocolVersion": STATELESS_MCP_VERSION},
        },
    }
    headers = kernel_auth.kernel_headers({
        "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": STATELESS_MCP_VERSION,
    })
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=30) as r:
        data = r.read(16 * 1024 * 1024 + 1)
        if len(data) > 16 * 1024 * 1024:
            raise ValueError("kernel response exceeds 16 MiB")
        raw = data.decode("utf-8", errors="replace")
    # El dialect stateless puede responder JSON o SSE; nos quedamos con el último evento JSON.
    for line in reversed(raw.splitlines()):
        line = line.strip()
        if line.startswith("data:"):
            line = line[5:].strip()
        if line.startswith("{"):
            return json.loads(line)
    return json.loads(raw)


@mcp.tool()
def mission_list(intent: str = "", query: str = "") -> str:
    """List repository-import missions (type='repo_import') known to the kernel.
    Use for: listar misiones de importacion de repos, ver imports pendientes,
    list repo import missions, que repos se han importado.
    Read-only: agent-class since the guild phase (U03). Missions in state
    'cuarentena' are inert: nothing was cloned, downloaded or executed.
    """
    # U03-FIX: sin ?limit= — repo_import_list_handler no lee Query; devuelve todas
    # las misiones (paginacion, fase posterior).
    try:
        data = _get("/api/v1/repo-import")
    except urllib.error.HTTPError as e:
        return json.dumps({"ok": False, "error": _kernel_error(e)})
    return json.dumps({"ok": True, "missions": data.get("missions", data)}, ensure_ascii=False)


@mcp.tool()
def mission_get(id: str = "", mission_id: str = "", intent: str = "") -> str:
    """Get one repository-import mission by its id (e.g. 'import-githubcom-orgrepo-a1b2c3d4').
    Use for: ver una mision de importacion de repo, estado de un import,
    get repo import mission, detalles del import.
    """
    mid = (id or mission_id or "").strip()
    if not mid:
        return json.dumps({"ok": False, "error": "missing mission id"})
    try:
        data = _get(f"/api/v1/repo-import/{urllib.parse.quote(mid, safe='')}")
    except urllib.error.HTTPError as e:
        return json.dumps({"ok": False, "error": _kernel_error(e)})
    return json.dumps({"ok": True, "mission": data}, ensure_ascii=False)


@mcp.tool()
def mission_create(url: str = "", intent: str = "", query: str = "") -> str:
    """Create a repository-import mission (phase 1: INERT — the mission is stored
    in 'cuarentena'; nothing is cloned, downloaded or executed. Cloning is a later
    phase with human approval, ADR-033 decision 5).
    Use for: importa el repo <url>, importar repositorio <url>, añade el repo <url>,
    agrega el repo <url>. The url must be https:// (the kernel rejects userinfo and,
    with allowed_hosts empty, any non-globally-routable host — anti-SSRF fail-closed).
    Creation is operator-class on REST, so this tool routes the intent through
    tylluan_do, which creates the same quarantined mission (same deterministic id).
    """
    u = (url or "").strip()
    if not u.lower().startswith("https://"):
        return json.dumps({"ok": False, "error": "url must be https:// (kernel validates anti-SSRF fail-closed)"})
    result = _mcp_call_tool("tylluan_do", {"intent": f"importa el repo {u}"})
    # U03-FIX: propagar el ok real del kernel en vez de forzar True.
    ok = bool(result.get("ok", True)) if isinstance(result, dict) else True
    return json.dumps({"ok": ok, "via": "tylluan_do intent", "result": result}, ensure_ascii=False)


if __name__ == "__main__":
    from guilds.core import utils
    utils.safe_mcp_run(mcp)
