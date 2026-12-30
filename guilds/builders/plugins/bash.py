"""
TylluanNexus Bash Guild — command execution with the user's privileges.

Honest classification (H-03, auditoria 2026-12-15): this guild used to call
itself "Secure shell command execution / Strict command allowlist" while the
allowlist included `python`, `node`, `cargo`, `make`, `git`, `pip`, `npx`...
-- interpreters and package managers with trivial arbitrary execution -- and
the raw string went to a real shell (`bash -c` / `powershell -Command`) with
redirections allowed and arguments never validated (`cat .tylluan-token`
passed). That is a full shell with the user's privileges wearing an
allowlist costume, and it invited granting `bash` to roles that should not
have a shell.

What it is now:
    - By default, only read-only inspection binaries (ls, cat, grep, ...),
      executed as argv WITHOUT a shell: no chaining, no redirection, no
      substitution, no glob expansion by a shell.
    - Every argument that looks like a path is validated against the allowed
      root and the sensitive-file denylist (tokens, keys, `.env*`, kernel
      config, databases), so `cat .tylluan-token` fails.
    - Interpreters/build tools/package managers/git only run with the
      explicit operator opt-in `TYLLUAN_BASH_ALLOW_INTERPRETERS=1`. With that
      opt-in this guild IS a shell with the user's privileges: the remaining
      checks are speed bumps, not a security boundary. Grant it only to
      roles you would give a terminal.
    - On Windows the whole PowerShell payload is validated (not just the
      first cmdlet), write cmdlets are out by default, and flags such as
      `-EncodedCommand`/`-File` are denied.
"""

import asyncio
import fnmatch
import os
import re
import shlex
import sys
from pathlib import Path

from mcp.server.fastmcp import FastMCP

from guilds.builders.plugins import utils
from guilds.core._root import raiz_permitida
from guilds.core._security import (
    DENY_READ_NAMES,
    grep_exclude_args,
    motivo_lectura_denegada,
    rg_exclude_flags,
    veredicto_rutas_restringido,
)

CAPABILITIES = {"process_execution": True}

mcp = FastMCP("tylluan-bash")

# --- Agentic Lifecycle Management ---
STATE_FILE = os.path.join("data", "checkpoints", "bash.json")

@mcp.tool()
async def state_checkpoint(reason: str = "manual") -> str:
    """Save the current guild state to disk for non-disruptive hot-reloading.

    Args:
        reason: Why the checkpoint is being taken (e.g. 'update', 'shutdown').
    """
    try:
        os.makedirs(os.path.dirname(STATE_FILE), exist_ok=True)
        state = {
            "last_cwd": os.getcwd(),
            "pid": os.getpid(),
            "reason": reason,
            "version": "1.0.0"
        }
        with open(STATE_FILE, "w", encoding="utf-8") as f:
            import json
            json.dump(state, f, indent=2)
        return f"✅ Checkpoint saved successfully: {STATE_FILE}"
    except Exception as e:
        return f"❌ Checkpoint failed: {e}"

@mcp.tool()
async def state_restore() -> str:
    """Restore the guild state from the last saved checkpoint."""
    try:
        if not os.path.exists(STATE_FILE):
            return "ℹ️ No checkpoint found to restore."

        with open(STATE_FILE, "r", encoding="utf-8") as f:
            import json
            state = json.load(f)

        target_cwd = state.get("last_cwd")
        if target_cwd and os.path.isdir(target_cwd):
            os.chdir(target_cwd)
            return f"✅ State restored. CWD: {target_cwd} (Reason: {state.get('reason')})"
        return "⚠️ Checkpoint found but CWD is invalid or missing."
    except Exception as e:
        return f"❌ Restoration failed: {e}"

# ------------------------------------

# Default allowlist: read-only inspection only. Anything that can execute
# code, write files or reach the network is NOT here.
ALLOWED_COMMANDS: frozenset[str] = frozenset({
    "ls", "cat", "head", "tail", "wc", "find", "grep", "rg", "diff",
    "file", "which", "where", "stat", "du", "df", "tree", "sort",
    "uniq", "cut", "tr", "echo", "printf",
})

# Interpreters, build tools, package managers and git: each one is arbitrary
# code execution with the user's privileges (git alone: hooks, `-c
# core.pager=...`, config writes). They only run behind the explicit operator
# opt-in below, and with it this guild must be treated as a full shell.
INTERPRETER_COMMANDS: frozenset[str] = frozenset({
    "git",
    "cargo", "rustc", "rustup",
    "python", "python3", "uv", "pip",
    "node", "npm", "pnpm", "npx", "tsx",
    "make", "cmake", "ninja",
})

VARIABLE_OPT_IN = "TYLLUAN_BASH_ALLOW_INTERPRETERS"


def _opt_in_activo() -> bool:
    return os.environ.get(VARIABLE_OPT_IN) == "1"


def _allowed_commands() -> frozenset[str]:
    if _opt_in_activo():
        return ALLOWED_COMMANDS | INTERPRETER_COMMANDS
    return ALLOWED_COMMANDS


# On Windows, read-only cmdlets by default; the write/delete ones that used
# to be allowed (Set-Content, Remove-Item, New-Item, Copy-Item, Move-Item)
# now need the same explicit opt-in as interpreters.
ALLOWED_PWSH_CMDLETS: frozenset[str] = frozenset({
    "Get-ChildItem", "Get-Content", "Select-String",
    "Test-Path", "Get-Item", "Write-Output", "Write-Host",
})
WRITE_PWSH_CMDLETS: frozenset[str] = frozenset({
    "Set-Content", "Remove-Item", "New-Item", "Copy-Item", "Move-Item",
})


def _allowed_cmdlets() -> frozenset[str]:
    if _opt_in_activo():
        return ALLOWED_PWSH_CMDLETS | WRITE_PWSH_CMDLETS
    return ALLOWED_PWSH_CMDLETS


MAX_OUTPUT_CHARS = 50_000  # Truncate output to avoid context explosion

# Flags that turn a "read-only" binary into execution or writing.
_DANGEROUS_FLAGS: dict[str, frozenset[str]] = {
    "find": frozenset({"-exec", "-execdir", "-ok", "-okdir", "-delete",
                       "-fprint", "-fprintf", "-fls"}),
    "rg": frozenset({"--pre", "--pre-glob", "--hostname-bin"}),
    "grep": frozenset({"-f", "--file"}),
    "sort": frozenset({"-o", "--output", "--compress-program"}),
    "tree": frozenset({"-o"}),
    "diff": frozenset({"--output"}),
    "tail": frozenset({"-f", "--follow"}),
}

# Sensibles: UNICA fuente en guilds/core/_security.py (MEDIO2 TL
# 2026-12-30: la lista propia de bash no conocia las copias .bak y
# `cat identity.key.bak` pasaba). La puerta de bash vale para todo
# llamante, como hoy; lo que cambia es que decide la misma lista que
# la puerta de rutas. Para el pleno los directorios denegados son
# solo los cinco clasicos de la base (ALTO2 TL 2026-12-30: `cat
# logs/a.log` salia BLOCKED para el operador); el restringido
# conserva la lista entera.
_SENSITIVE_SAMPLES = (
    ".tylluan-token", ".tylluan-token.bak", ".forja-token", ".env",
    "identity.key", "identity.key.bak", "identity.key.backup",
    "tylluan.toml", "tylluan.toml.bak", "agents.toml", "peers.db",
    "clave.key", "id_rsa",
    # RUTAS-ARREGLO2 (hallazgo 1): un representante por clase sensible.
    # El ultimo glob de rg gana a las exclusiones inyectadas, asi que
    # *.token*, *.pem*, credentials.*, *.p12/*.pfx, .secret y .sqlite
    # volvia a incluir sensibles sin casar ninguna muestra anterior.
    ".token", "cert.pem", "key.pem", "server.p12", "client.pfx",
    "app.secret", "data.sqlite", "credentials.json", "credentials.toml",
    ".npmrc", ".pypirc", "authorized_keys", "id_ed25519",
)


def _es_sensible(path: Path, raiz=None) -> bool:
    return motivo_lectura_denegada(
        path, raiz, pleno=not veredicto_rutas_restringido()) is not None


def _glob_cubre_sensible(valor: str) -> bool:
    """True si el glob del llamante puede volver a incluir un sensible.

    RUTAS-ARREGLO2 (hallazgo 1): en rg gana el ultimo glob que casa, asi
    que el --glob/--iglob/-g del llamante (y el --include de grep)
    anulan las exclusiones inyectadas por _build_argv. Una negacion
    (`!...`) refuerza la exclusion y pasa; el resto se compara con las
    mismas muestras sensibles del check de patrones.
    """
    pattern = valor.replace("\\", "/").rsplit("/", 1)[-1].lower()
    if pattern.startswith("!"):
        return False
    return any(fnmatch.fnmatchcase(sample, pattern) for sample in _SENSITIVE_SAMPLES)


def _first_token(command: str) -> str | None:
    """Extract the first token from a command string using shlex.split()."""
    try:
        parts = shlex.split(command)
        return parts[0] if parts else None
    except ValueError:
        return None


# Shell metacharacters that let a command chain past the allowlist or reach
# files the argument validation never saw: chaining (`;`, `&`, `|`),
# substitution (backticks, `$(...)`, `${...}`, process substitution) and
# redirections (`>`, `<`) -- the redirections were the H-03 hole: blocked
# chaining but `cat x > .tylluan-token` / `cat < .tylluan-token` passed.
# Checked on the raw string, outside quotes, before anything else. Execution
# is argv-without-shell now, so these are belt and braces (and they still
# matter on Windows, where cmdlets run inside PowerShell).
_SHELL_METACHAR_PATTERN = re.compile(r'[;&|`\n<>]|\$\(|\$\{|<\(|>\(')


def _contains_shell_metacharacters(command: str) -> bool:
    """True if the command has shell chaining/substitution/redirection
    syntax outside quotes."""
    try:
        lexer = shlex.shlex(command, posix=False)
        lexer.whitespace_split = True
        for token in lexer:
            is_quoted = token[:1] in ("'", '"')
            if is_quoted:
                continue
            if _SHELL_METACHAR_PATTERN.search(token):
                return True
        return False
    except ValueError:
        # Unbalanced quotes etc -- fail closed, treat as suspicious.
        return True


def _validate_arguments(
    command_name: str, args: list[str], cwd: Path, root: Path
) -> str | None:
    """Validate flags and path-like arguments. None if OK, else the block."""
    dangerous = _DANGEROUS_FLAGS.get(command_name, frozenset())
    positional: list[str] = []
    for arg in args:
        flag = arg.split("=", 1)[0]
        if flag in dangerous or any(
            arg.startswith(f) and len(arg) > len(f) and not f.startswith("--")
            for f in dangerous
        ):
            return (
                f"🚫 BLOCKED: flag '{flag}' turns '{command_name}' into "
                "execution or writing and is not allowed."
            )
        # RUTAS-ARREGLO2 (hallazgo 1): el `-gX` pegado de rg llegaba como
        # token que empieza por "-" y se saltaba el check de glob; el
        # ultimo glob del llamante gana a las exclusiones inyectadas por
        # _build_argv, asi que un valor sensible se rechaza igual que en
        # la forma separada.
        if (
            command_name.lower() == "rg"
            and arg.startswith("-g")
            and len(arg) > 2
            and "=" not in arg
        ):
            if _glob_cubre_sensible(arg[2:]):
                return (
                    f"🚫 BLOCKED: pattern '{arg[2:]}' can match sensitive "
                    "files (tokens, keys, databases)."
                )
            continue
        value = arg.split("=", 1)[1] if arg.startswith("--") and "=" in arg else arg
        if value.startswith("-") and value not in ("-", "--"):
            continue  # plain flag; its `=value` form was checked above
        positional.append(value)
        # Glob patterns: no shell expands them now, but `find -name '*.db'`
        # and friends must not be usable to enumerate sensitive files.
        if any(ch in value for ch in "*?["):
            if _glob_cubre_sensible(value):
                return (
                    f"🚫 BLOCKED: pattern '{value}' can match sensitive files "
                    "(tokens, keys, databases)."
                )
            continue
        looks_like_path = (
            "/" in value or "\\" in value or "." in value
            or value.lower() in DENY_READ_NAMES
            or value.startswith("~")
            or (cwd / value).exists()
        )
        if not looks_like_path:
            continue
        candidate = Path(os.path.expanduser(value))
        resolved = (candidate if candidate.is_absolute() else cwd / candidate).resolve()
        if not resolved.is_relative_to(root):
            return (
                f"🚫 BLOCKED: argument '{value}' resolves outside the allowed "
                f"root '{root}'."
            )
        if _es_sensible(resolved, root):
            return (
                f"🚫 BLOCKED: argument '{value}' is a sensitive file "
                "(token, key, kernel config or database)."
            )
    if command_name == "uniq" and len(positional) > 1:
        # `uniq in out` writes `out`; the second positional is not read-only.
        return "🚫 BLOCKED: 'uniq' with an output file argument writes; not allowed."
    return None


def _check_pwsh_payload(payload: str, cwd: Path, root: Path) -> str | None:
    """Validate a whole PowerShell payload, not just its first cmdlet (H-03).

    The old check approved `powershell -Command <cmdlet>` by looking at the
    first word only, so `Get-ChildItem; Remove-Item ...` sailed through.
    Now: no chaining/substitution/redirection anywhere in the payload
    (quoted or not -- PowerShell still expands `$(...)` inside double
    quotes), the cmdlet must be allowed, and its arguments are validated
    like any other command's.
    """
    if re.search(r"[;&|`<>\n]|\$\(|\$\{", payload):
        return (
            "🚫 BLOCKED: chaining, substitution or redirection inside a "
            "PowerShell payload is not allowed; run one cmdlet at a time."
        )
    try:
        parts = shlex.split(payload, posix=False)
    except ValueError:
        return "🚫 BLOCKED: could not parse the PowerShell payload."
    parts = [p.strip("\"'") for p in parts]
    if not parts:
        return "❌ Empty PowerShell payload"
    cmdlet = parts[0]
    allowed = {c.lower(): c for c in _allowed_cmdlets()}
    if cmdlet.lower() not in allowed:
        hint = ""
        if cmdlet in WRITE_PWSH_CMDLETS:
            hint = (
                f" Write cmdlets need the explicit operator opt-in "
                f"{VARIABLE_OPT_IN}=1, which makes this guild a shell with "
                "the user's privileges."
            )
        return (
            f"🚫 BLOCKED: '{cmdlet}' is not in the allowed PowerShell cmdlet "
            f"list. Allowed: {', '.join(sorted(_allowed_cmdlets()))}.{hint}"
        )
    return _validate_arguments(cmdlet, parts[1:], cwd, root)


def _check_allowlist(
    command: str,
    cwd: str | Path | None = None,
    root: str | Path | None = None,
    _platform: str | None = None,
) -> str | None:
    """Check if command is allowed. Returns None if OK, error string if blocked.

    Validates the binary, shell syntax, dangerous flags and every path-like
    argument against `root` (default: the guild's allowed root) resolved
    from `cwd` (default: the root itself).
    """
    if _contains_shell_metacharacters(command):
        return (
            "🚫 BLOCKED: command chaining, substitution or redirection "
            "(';', '&&', '||', '|', '`', '$()', '${}', '>', '<', newlines) "
            "is not allowed -- bash_execute runs exactly one allowlisted "
            "binary with arguments, without a shell. Run each command "
            "separately."
        )
    try:
        parts = shlex.split(command)
    except ValueError:
        return "🚫 BLOCKED: could not parse the command (unbalanced quotes?)."
    if not parts:
        return "❌ Empty command"

    root_path = Path(root).resolve() if root else Path(raiz_permitida()).resolve()
    cwd_path = Path(cwd).resolve() if cwd else root_path
    platform = _platform or sys.platform
    first = parts[0]

    # No path-qualified binaries: `./script`, `/usr/bin/python` or
    # `C:\...\python.exe` would bypass the name allowlist entirely.
    if "/" in first or "\\" in first:
        return (
            f"🚫 BLOCKED: '{first}' is a path, not a bare binary name; "
            "only allowlisted binary names run."
        )
    name = first[:-4] if first.lower().endswith(".exe") else first

    if platform == "win32":
        if name.lower() in ("powershell", "pwsh"):
            rest = parts[1:]
            i = 0
            while i < len(rest):
                flag = rest[i].lower()
                if flag in ("-command", "-c"):
                    payload = " ".join(rest[i + 1:])
                    if not payload:
                        return "🚫 BLOCKED: powershell -Command without a payload."
                    return _check_pwsh_payload(payload, cwd_path, root_path)
                if flag in ("-noprofile", "-noninteractive", "-nologo"):
                    i += 1
                    continue
                # -EncodedCommand, -File, -ExecutionPolicy, bare interactive
                # powershell...: all denied. Only -Command with a validated
                # single cmdlet runs.
                return (
                    f"🚫 BLOCKED: powershell flag '{rest[i]}' is not allowed; "
                    "only '-NoProfile -Command <one allowed cmdlet>' runs."
                )
            return (
                "🚫 BLOCKED: bare powershell is an interactive shell and "
                "does not run here."
            )
        if name.lower() in {c.lower() for c in _allowed_cmdlets()} | {
            c.lower() for c in WRITE_PWSH_CMDLETS
        }:
            return _check_pwsh_payload(command, cwd_path, root_path)

    if name not in _allowed_commands():
        hint = ""
        if name in INTERPRETER_COMMANDS:
            hint = (
                f" Interpreters/build tools/git need the explicit operator "
                f"opt-in {VARIABLE_OPT_IN}=1, which makes this guild a shell "
                "with the user's privileges -- grant it only to roles you "
                "would give a terminal."
            )
        return (
            f"🚫 BLOCKED: '{first}' is not in the allowed command list. "
            f"Allowed binaries: {', '.join(sorted(_allowed_commands()))}.{hint}"
        )
    return _validate_arguments(name, parts[1:], cwd_path, root_path)


# Exclusions injected into recursive text search so `rg <patron>` /
# `grep -r <patron> .` cannot read tokens/keys/databases by walking the
# tree. Mismos patrones que search/code_analysis (una sola fuente en
# _security); en bash se fuerzan porque su puerta vale para todos.
# Se calculan por llamada: para el pleno los directorios excluidos son
# solo los cinco clasicos, no logs/target/dist/... (ALTO2 TL
# 2026-12-30); el restringido conserva la lista entera.


def _build_argv(command: str, platform: str | None = None) -> list[str]:
    """Argv to execute: no shell on POSIX; validated single cmdlet on Windows."""
    platform = platform or sys.platform
    parts = shlex.split(command)
    if platform == "win32":
        name = parts[0][:-4] if parts[0].lower().endswith(".exe") else parts[0]
        if name.lower() in ("powershell", "pwsh"):
            payload = command.split(None, 1)[1] if len(parts) > 1 else ""
            for flag in ("-Command", "-command", "-c"):
                idx = payload.find(flag)
                if idx != -1:
                    payload = payload[idx + len(flag):].strip()
                    break
            return ["powershell", "-NoProfile", "-Command", payload]
        if name.lower() in {c.lower() for c in _allowed_cmdlets()}:
            return ["powershell", "-NoProfile", "-Command", command]
    pleno = not veredicto_rutas_restringido()
    if parts and parts[0] == "rg":
        return [parts[0], *rg_exclude_flags(forzar=True, pleno=pleno),
                *parts[1:]]
    if parts and parts[0] == "grep":
        return [parts[0], *grep_exclude_args(forzar=True, pleno=pleno),
                *parts[1:]]
    return parts


def _filtrar_salida_sensible(output: str) -> str:
    """Drop listing lines that name sensitive files (`find .`, `ls -a`)."""
    kept = []
    for line in output.splitlines(keepends=True):
        candidate = line.strip().strip("\"'")
        # Solo lineas que son una ruta (sin espacios): un listado, no texto.
        if candidate and " " not in candidate and _es_sensible(Path(candidate)):
            continue
        kept.append(line)
    return "".join(kept)


@mcp.tool()
async def bash_execute(
    command: str = "",
    cwd: str | None = None,
    timeout_secs: int = 30,
    intent: str = "",
) -> str:
    """Execute one allowlisted command and return stdout + stderr.

    SECURITY, honestly: by default only read-only inspection binaries run,
    as argv without a shell, with path arguments confined to the allowed
    root and sensitive files denied. Interpreters, build tools, package
    managers and git require the operator opt-in
    TYLLUAN_BASH_ALLOW_INTERPRETERS=1; with it, this tool is a shell with
    the user's privileges and must only be granted to roles you would give
    a terminal.

    Use for: run command, execute command, bash, shell, list files, inspect
    files, ejecutar comando.

    Args:
        command: The command to execute (one binary with arguments).
        cwd: Working directory (defaults to the allowed root).
        timeout_secs: Maximum execution time in seconds (default: 30).
        intent: Natural language intent for fallback command extraction.

    Returns:
        Combined stdout and stderr output, truncated if too long.
    """
    # Extract actual shell command from natural-language intent
    cmd_source = command or intent
    if cmd_source:
        action_prefixes = [
            "run command: ", "execute command: ", "run the command ",
            "execute the command ", "run ", "execute ", "ejecutar ", "correr ",
        ]
        for prefix in action_prefixes:
            if cmd_source.lower().startswith(prefix):
                cmd_source = cmd_source[len(prefix):]
                break
        # Extract "in [the] <dir> [directory]" suffix → cwd
        dir_match = re.search(
            r'\s+in(?:\s+the)?\s+([\w/\\:.-]+)(?:\s+directory)?\s*$',
            cmd_source, re.IGNORECASE
        )
        if dir_match:
            cwd = dir_match.group(1).strip()
            cmd_source = cmd_source[:dir_match.start()].strip()
        command = cmd_source

    if not command:
        return "❌ No command provided. Specify a shell command to execute."

    # Security step 1: cwd validated against the allowed root (fail closed
    # if no root is declared and TYLLUAN_ROOT_REQUIRED=1).
    try:
        kernel_root = raiz_permitida()
    except Exception as e:
        return f"🚫 BLOCKED: {e}"
    work_dir = str(Path(cwd).resolve()) if cwd else kernel_root
    if not utils.validate_path(kernel_root, work_dir):
        return f"🚫 BLOCKED: Working directory '{work_dir}' is outside the allowed project root '{kernel_root}'."
    if not os.path.isdir(work_dir):
        return f"❌ Error: Directory does not exist: {work_dir}"

    # Security step 2: binary allowlist + shell syntax + argument paths.
    block_reason = _check_allowlist(command, cwd=work_dir, root=kernel_root)
    if block_reason:
        return block_reason

    try:
        # No shell: argv execution (validated single cmdlet on Windows).
        shell_cmd = _build_argv(command)

        returncode, stdout, stderr = await utils.run_command(
            shell_cmd,
            cwd=work_dir,
            timeout_secs=timeout_secs,
        )

        output = _filtrar_salida_sensible(stdout)
        if stderr:
            output += "\n--- stderr ---\n" + stderr

        # Truncate if too long
        output = utils.truncate_output(output, MAX_OUTPUT_CHARS)

        exit_info = f"\n\n📋 Exit code: {returncode}"
        return output + exit_info

    except asyncio.TimeoutError:
        return f"⏰ Command timed out after {timeout_secs} seconds and was killed."
    except Exception as e:
        return f"❌ Execution error: {e}"


if __name__ == "__main__":
    # Sovereign Auto-Restore: Attempt to recover last known state before handshake
    try:
        if os.path.exists(STATE_FILE):
            import json
            with open(STATE_FILE, "r", encoding="utf-8") as f:
                state = json.load(f)
            cwd = state.get("last_cwd")
            if cwd and os.path.isdir(cwd):
                os.chdir(cwd)
    except Exception:  # silent-ok: chdir best-effort: si falla, se sigue en el cwd actual
        pass

    utils.safe_mcp_run(mcp)
