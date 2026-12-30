"""
TylluanNexus Git Guild — Fast access to repository operations.

This guild provides tools to interact with Git repositories locally,
allowing agents to check state, view history, and commit changes.
"""

import asyncio
import os
from pathlib import Path

from mcp.server.fastmcp import FastMCP

from guilds.builders.plugins import utils
from guilds.core._root import raiz_o_deniega
from guilds.core._security import veredicto_rutas_restringido

mcp = FastMCP("tylluan-git")

MAX_OUTPUT_CHARS = 50_000

# Variables que redirigen git a otro repo: el restringido no las hereda.
_GIT_ENV_REDIRIGE = (
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_NAMESPACE",
)


def _env_para_git(env: dict) -> dict:
    """Entorno de git para el llamante restringido (TL 2026-12-30).

    Techo de descubrimiento en el padre de la raiz: git comprueba la
    propia raiz (un repo en ella sigue funcionando) pero no asciende a
    un repo padre por encima. Para el pleno, el entorno va como hoy.
    """
    if not veredicto_rutas_restringido():
        return env
    raiz, _error = raiz_o_deniega()
    if raiz:
        env["GIT_CEILING_DIRECTORIES"] = str(Path(raiz).resolve().parent)
    env["GIT_DISCOVERY_ACROSS_FILESYSTEM"] = "0"
    for nombre in _GIT_ENV_REDIRIGE:
        env.pop(nombre, None)
    return env


async def _git_crudo(args: list[str], work_dir: str) -> tuple[int, str]:
    """git sin truncar, para listas de rutas que la puerta debe ver enteras."""
    cmd = [
        "git",
        "-c", "core.fsmonitor=false",
        "-c", "core.untrackedcache=false",
        "-c", "core.hooksPath=/dev/null",
        "-c", "credential.helper=",
    ] + args
    env = _env_para_git(os.environ.copy())
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_OPTIONAL_LOCKS"] = "0"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    try:
        process = await asyncio.create_subprocess_exec(
            *cmd, cwd=work_dir, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
            env=env,
        )
        stdout, _stderr = await asyncio.wait_for(process.communicate(), timeout=45)
    except (FileNotFoundError, TimeoutError, OSError):
        return 1, ""
    return process.returncode or 0, stdout.decode(errors="replace")


async def _puerta_repo(work_dir: str) -> str | None:
    """Para el restringido: el repo que git descubre vive en la raiz.

    El techo impide descubrir un padre, pero un `.git` fichero (worktree
    o submodulo) puede apuntar fuera: toplevel y git-common-dir tienen
    que quedar dentro de la raiz. ALTO1 (TL 2026-12-30): si rev-parse
    falla, el restringido DENIEGA (antes devolvia None y el diff sin
    filtrar imprimia la clave desde cwd=<raiz>/.git); el cwd dentro de
    `.git` ya lo deniega la puerta de rutas. Pleno: como hoy.
    """
    if not veredicto_rutas_restringido():
        return None
    raiz, error = raiz_o_deniega()
    if raiz is None:
        return f"🚫 {error}"
    rc, salida = await _git_crudo(
        ["rev-parse", "--show-toplevel", "--git-common-dir"], work_dir)
    if rc != 0:
        return "🚫 BLOCKED: no se pudo comprobar el repositorio (rev-parse fallo)."
    lineas = [ln.strip() for ln in salida.splitlines() if ln.strip()]
    if len(lineas) < 2:
        return "🚫 BLOCKED: no se pudo comprobar el repositorio."
    toplevel, comun = lineas[0], lineas[1]
    if not os.path.isabs(comun):
        comun = str(Path(work_dir) / comun)
    for ruta in (toplevel, comun):
        if not utils.validate_path(raiz, ruta):
            return (
                f"🚫 BLOCKED: el repositorio '{ruta}' esta fuera de la "
                f"raiz permitida '{raiz}'."
            )
    return None


async def _run_git(args: list[str], cwd: str | None = None, use_fallback: bool = False) -> str:
    """Helper to run git commands in the background."""
    # U-GUILD-RUTAS: git leia (diff/log/status) y escribia (add/commit) en
    # cualquier repo de fuera de la raiz permitida.
    _permitida, _motivo = utils.ruta_lectura_permitida(cwd or os.getcwd())
    if _motivo:
        return f"🚫 {_motivo}"
    work_dir = str(_permitida)

    # Disable fsmonitor, hooks and credential helpers — speeds up AV-scanned environments
    cmd = [
        "git",
        "-c", "core.fsmonitor=false",
        "-c", "core.untrackedcache=false",
        "-c", "core.hooksPath=/dev/null",
        "-c", "credential.helper=",
    ] + args

    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_ASK_YESNO"] = "false"
    env["GCM_INTERACTIVE"] = "never"
    env["GIT_OPTIONAL_LOCKS"] = "0"
    # Always skip system config — avoids AV scanning global git config
    env["GIT_CONFIG_NOSYSTEM"] = "1"

    if use_fallback:
        env["GIT_CEILING_DIRECTORIES"] = work_dir
    env = _env_para_git(env)
    _motivo_repo = await _puerta_repo(work_dir)
    if _motivo_repo:
        return _motivo_repo

    try:
        process = await asyncio.create_subprocess_exec(
            *cmd,
            cwd=work_dir,
            stdin=asyncio.subprocess.DEVNULL,  # prevent git from reading stdin (hangs on AV-scanned Windows)
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            env=env,
        )

        stdout, stderr = await asyncio.wait_for(
            process.communicate(),
            timeout=45,  # AV on Windows can delay first subprocess spawn 15-30s
        )

        output = ""
        if stdout:
            output += stdout.decode(errors="replace")
        if stderr:
            output += stderr.decode(errors="replace")

        if len(output) > MAX_OUTPUT_CHARS:
            output = output[:MAX_OUTPUT_CHARS] + "\n\n⚠️ Output truncated..."

        return output.strip() if output else "✅ (No output)"

    except FileNotFoundError:
        return "❌ Error: 'git' command not found. Ensure Git is installed and in PATH."
    except TimeoutError:
        if not use_fallback:
            # First retry with stripped env (AV sometimes blocks on specific env vars)
            result = await _run_git(args, cwd, use_fallback=True)
            if not result.startswith("⏱️"):
                return result
            # Final fallback: último intento con entorno reducido y timeout corto.
            return await _run_git_ultimo_intento(args, cwd)
        return await _run_git_ultimo_intento(args, cwd)
    except Exception as e:
        return f"❌ Error: {e}"


async def _run_git_ultimo_intento(args: list[str], cwd: str | None = None) -> str:
    """Tercer intento tras dos timeouts. **Nunca construye una línea de comandos.**

    Antes se llamaba `_run_git_shell` y hacía lo contrario: unía los argumentos
    con `shlex.quote` (quoting POSIX) y los ejecutaba con
    `asyncio.create_subprocess_shell`, que en Windows es `cmd.exe` — y `cmd.exe`
    no entiende las comillas simples. Resultado: un `&` dentro de un mensaje de
    commit o de una ruta se ejecutaba como comando aparte. Está demostrado en
    esta máquina con el payload `a & echo MARCADOR` (H3 de la auditoría del
    2026-11-06).

    Aquí los argumentos viajan como **lista** a `create_subprocess_exec`: no hay
    intérprete de por medio, así que no hay nada que entrecomillar y nada que
    inyectar. Los tests `test_d142_*` de `tests/python/test_git_sin_shell.py`
    vigilan las dos cosas: que el payload no se ejecuta y que no vuelve a
    aparecer una API de shell en este módulo.
    """
    # U-GUILD-RUTAS: git leia (diff/log/status) y escribia (add/commit) en
    # cualquier repo de fuera de la raiz permitida.
    _permitida, _motivo = utils.ruta_lectura_permitida(cwd or os.getcwd())
    if _motivo:
        return f"🚫 {_motivo}"
    work_dir = str(_permitida)

    cmd = [
        "git",
        "-c", "core.fsmonitor=false",
        "-c", "core.untrackedcache=false",
    ] + args

    env = _env_para_git(os.environ.copy())
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_ASK_YESNO"] = "false"
    env["GCM_INTERACTIVE"] = "never"
    env["GIT_OPTIONAL_LOCKS"] = "0"
    _motivo_repo = await _puerta_repo(work_dir)
    if _motivo_repo:
        return _motivo_repo

    try:
        process = await asyncio.create_subprocess_exec(
            *cmd,
            cwd=work_dir,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            env=env,
        )

        stdout, stderr = await asyncio.wait_for(
            process.communicate(),
            timeout=30,  # Windows AV can delay subprocess spawn 15-25s
        )

        output = ""
        if stdout:
            output += stdout.decode(errors="replace")
        if stderr:
            output += stderr.decode(errors="replace")

        if len(output) > MAX_OUTPUT_CHARS:
            output = output[:MAX_OUTPUT_CHARS] + "\n\n⚠️ Output truncated..."

        return output.strip() if output else "✅ (No output)"

    except FileNotFoundError:
        return "❌ Error: 'git' command not found."
    except TimeoutError:
        return "⏱️ git shell timeout (>30s). Add git.exe and python.exe to Kaspersky exclusions for full speed."
    except Exception as e:
        return f"❌ Error: {e}"


@mcp.tool()
async def git_status(cwd: str | None = None) -> str:
    """Quick git status. Use for: git status, show changes, what changed, repo state (tracked files only)."""
    return await _run_git(["--no-optional-locks", "status", "--porcelain=v2", "--branch", "--untracked-files=no", "--no-ahead-behind"], cwd)


@mcp.tool()
async def git_status_quick(cwd: str | None = None) -> str:
    """Quick git status — modified tracked files only, no untracked scan."""
    return await _run_git(["--no-optional-locks", "status", "--porcelain=v2", "--branch", "--untracked-files=no", "--no-ahead-behind"], cwd)


@mcp.tool()
async def git_status_shell(cwd: str | None = None) -> str:
    """Ultra-light git status: último intento directo, sin intérprete (bypass de AV sin línea de comandos)."""
    return await _run_git_ultimo_intento(["status"], cwd)


@mcp.tool()
async def git_diff(cached: bool = False, cwd: str | None = None) -> str:
    """Show changes in the working tree or index."""
    args = ["diff"]
    if cached:
        args.append("--cached")
    if not veredicto_rutas_restringido():
        return await _run_git(args, cwd)
    # Restringido (TL 2026-12-30): el diff imprimia secretos rastreados
    # sin pasar por la puerta. Se listan los cambios en crudo, cada ruta
    # (y la de origen en renombres) pasa la puerta, y el diff final solo
    # lleva las rutas permitidas como pathspec literal.
    _base, _motivo = utils.ruta_lectura_permitida(cwd or os.getcwd())
    if _motivo:
        return f"🚫 {_motivo}"
    work_dir = str(_base)
    rc, salida = await _git_crudo(["rev-parse", "--show-toplevel"], work_dir)
    if rc != 0 or not salida.strip():
        # ALTO1: nunca caer al diff sin filtrar.
        return "🚫 BLOCKED: no se pudo comprobar el repositorio (rev-parse fallo)."
    toplevel = Path(salida.strip().splitlines()[0].strip())
    raiz, error = raiz_o_deniega()
    if raiz is None:
        return f"🚫 {error}"
    if not utils.validate_path(raiz, str(toplevel)):
        return f"🚫 BLOCKED: el repositorio esta fuera de la raiz permitida '{raiz}'."
    # Blobs de sensibles rastreados: una copia renombrada de la clave no
    # entra aunque su nombre nuevo sea inocente.
    blobs_sensibles = set()
    # MEDIO1 TL 2026-12-30: ls-files desde el toplevel (desde un
    # subdirectorio solo listaba ese subarbol y las rutas salian
    # relativas al cwd, no al toplevel) y diff --raw con --no-abbrev
    # (abreviaba el hash y nunca casaba con el completo de ls-files):
    # la comprobacion de copia renombrada no casaba nunca.
    rc, indice = await _git_crudo(["ls-files", "-s", "-z"], str(toplevel))
    if rc != 0:
        return "🚫 BLOCKED: no se pudo listar el indice (ls-files fallo)."
    if True:
        for entrada in indice.split("\0"):
            meta, _, ruta = entrada.partition("\t")
            partes = meta.split()
            if len(partes) >= 2 and ruta and utils.ruta_lectura_permitida(
                str(toplevel / ruta), raiz
            )[1]:
                blobs_sensibles.add(partes[1])
    rc, crudo = await _git_crudo(
        args + ["--raw", "-z", "--no-abbrev"], str(toplevel))
    if rc != 0:
        return "🚫 BLOCKED: no se pudo listar el diff (diff --raw fallo)."
    permitidas: list[str] = []
    excluidas = 0
    tokens = [t for t in crudo.split("\0") if t]
    i = 0
    while i < len(tokens):
        cabecera = tokens[i]
        i += 1
        if not cabecera.startswith(":"):
            continue
        campos = cabecera[1:].split()
        if len(campos) < 5:
            continue
        blob_viejo, blob_nuevo, estado = campos[2], campos[3], campos[4]
        rutas = []
        for _ in range(2 if estado[:1] in ("R", "C") else 1):
            if i < len(tokens):
                rutas.append(tokens[i])
                i += 1
        if not rutas:
            continue
        denegada = (
            blob_viejo in blobs_sensibles
            or blob_nuevo in blobs_sensibles
            or any(
                utils.ruta_lectura_permitida(str(toplevel / r), raiz)[1]
                for r in rutas
            )
        )
        if denegada:
            excluidas += 1
        else:
            permitidas.append(f":(literal){toplevel / rutas[-1]}")
    if not permitidas:
        if excluidas:
            return "🚫 BLOCKED: los cambios son de ficheros sensibles."
        return "✅ (No output)"
    salida_diff = await _run_git(args + ["--"] + permitidas, cwd)
    if excluidas and not salida_diff.startswith("🚫"):
        salida_diff += f"\n\n⚠️ {excluidas} cambio(s) de ficheros sensibles omitido(s)."
    return salida_diff


async def _sensibles_en_lista(work_dir: str, args: list[str]) -> str | None:
    """BLOCKED si la lista de rutas de git toca un sensible (restringido)."""
    if not veredicto_rutas_restringido():
        return None
    raiz, error = raiz_o_deniega()
    if raiz is None:
        return f"🚫 {error}"
    rc, salida = await _git_crudo(args, work_dir)
    if rc != 0:
        return "🚫 BLOCKED: no se pudo comprobar el repositorio."
    rc_top, top = await _git_crudo(["rev-parse", "--show-toplevel"], work_dir)
    if rc_top != 0 or not top.strip():
        return "🚫 BLOCKED: no se pudo comprobar el repositorio (rev-parse fallo)."
    toplevel = Path(top.strip().splitlines()[0].strip())
    for entrada in salida.split("\0"):
        ruta = entrada[3:].strip() if args[0] == "status" else entrada.strip()
        ruta = ruta.split(" -> ")[-1].strip().strip('"')
        if ruta and utils.ruta_lectura_permitida(str(toplevel / ruta), raiz)[1]:
            return "🚫 BLOCKED: la operacion tocaria ficheros sensibles."
    return None


@mcp.tool()
async def git_add(path: str = ".", cwd: str | None = None) -> str:
    """Add file contents to the index."""
    _base, _motivo = utils.ruta_lectura_permitida(cwd or os.getcwd())
    if _motivo:
        return f"🚫 {_motivo}"
    if path not in (".", ""):
        _objetivo = path if os.path.isabs(path) else str(_base / path)
        _permitida, _motivo = utils.ruta_lectura_permitida(_objetivo)
        if _motivo:
            return f"🚫 {_motivo}"
        path = str(_permitida)
    else:
        # `git add .` del restringido no prepara sensibles en silencio.
        _motivo = await _sensibles_en_lista(
            str(_base),
            ["status", "--porcelain", "-z", "--untracked-files=all"])
        if _motivo:
            return _motivo
    return await _run_git(["add", path], str(_base))


@mcp.tool()
async def git_log(n: int = 10, cwd: str | None = None) -> str:
    """Show the commit history. Use for: git log, last commits, recent commits, repo commit log, show commits, commit history, last 10 commits, show me the last, commits in this repo."""
    args = ["--no-optional-locks", "log", "-n", str(n), "--oneline", "--decorate"]
    return await _run_git(args, cwd)


@mcp.tool()
async def git_commit(message: str = "", intent: str = "", cwd: str | None = None) -> str:
    """Commit changes to the repository."""
    if not message and intent:
        import re as _re
        m = _re.search(r'commit\s+["\']([^"\']+)["\']', intent, _re.IGNORECASE)
        if m:
            message = m.group(1)
        else:
            pat = r'(?:with\s+message|mensaje)\s+["\']?([^"\']+?)(?:["\']|$)'
            m = _re.search(pat, intent, _re.IGNORECASE)
            if m:
                message = m.group(1).strip()
    if not message:
        return "❌ Error: Commit message cannot be empty."
    if veredicto_rutas_restringido():
        _base, _motivo = utils.ruta_lectura_permitida(cwd or os.getcwd())
        if _motivo:
            return f"🚫 {_motivo}"
        _motivo = await _sensibles_en_lista(
            str(_base), ["diff", "--cached", "--name-only", "-z"])
        if _motivo:
            return _motivo
    return await _run_git(["commit", "-m", message], cwd)


@mcp.tool()
async def git_branch(cwd: str | None = None) -> str:
    """List local branches (avoids slow remote enumeration on Windows)."""
    return await _run_git(["branch", "--no-color"], cwd)


if __name__ == "__main__":
    utils.safe_mcp_run(mcp)
