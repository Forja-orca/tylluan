"""
Filesystem guild: operations on files and directories given a path or route.
file_list lists a directory tree (crates/, docs/, src/, data/, E:/... any ruta);
file_read reads a file's lines; find_files finds files by name or extension;
file_search greps text inside files; file_write saves a file (needs approval).
Listar el contenido de una carpeta, leer un fichero, buscar ficheros por nombre o ruta.
"""

import os
import re
from pathlib import Path

from mcp.server.fastmcp import FastMCP
from guilds.core import utils
from guilds.core._security import DENY_READ_DIRS, SKIP_DIRS, SKIP_FILES, SKIP_EXTENSIONS, motivo_escritura_denegada, veredicto_rutas_restringido, motivo_credencial_ajena
from guilds.builders.plugins.utils import ruta_lectura_permitida, validate_path
from guilds.core._root import raiz_o_deniega

mcp = FastMCP("tylluan-filesystem")

MAX_READ_SIZE = 500_000  # 500KB max read
MAX_SEARCH_RESULTS = 50

# Default root — kernel CWD, overridable via env var
def _raiz() -> str | None:
    """Raiz permitida resuelta EN CADA LLAMADA (no al importar).

    Si el fallo cerrado esta activo y no hay raiz declarada, devuelve None y las tools
    responden BLOCKED: asi el guild sigue vivo en vez de quedarse caido (guild_down).
    """
    raiz, _error = raiz_o_deniega()
    return raiz


def _denegado() -> str:
    """Mensaje de BLOCKED cuando no hay raiz utilizable."""
    _raiz_ok, error = raiz_o_deniega()
    return f"🚫 {error}" if error else "🚫 BLOCKED: no hay raiz permitida configurada."

# ─── H-04 (auditoria 2026-12-15): denylist de ESCRITURA ─────────────────────
# `file_read` bloqueaba los ficheros sensibles (SKIP_FILES/SKIP_EXTENSIONS de
# `guilds/core/_security.py`) pero `file_write` solo comprobaba que la ruta
# estuviera bajo la raiz -- que por defecto es la raiz del repo/kernel. Un rol
# con `filesystem` podia sobrescribir `.tylluan-token`, `tylluan.toml`,
# `.tylluan/agents.toml` o el codigo de los guilds; la unica "proteccion" era
# que el intent contuviera palabras como "overwrite"/"save", que escribe el
# propio llamante. La escritura usa ahora la misma denylist que la lectura y
# ademas, por ser mas destructiva: config del kernel, ficheros ocultos, claves
# y el arbol de codigo (`guilds/`, `crates/`) cuando la raiz lo contiene.
# La ruta llega ya resuelta (`Path.resolve()`: symlinks y `..` normalizados
# ANTES de comprobar), asi que un enlace a un sensible se deniega por su
# destino real, no por el nombre del enlace.
# La lista vive en `_security.motivo_escritura_denegada` (una sola
# fuente, TL 2026-12-30): sensibles tambien por raiz de copia
# (identity.key.backup), ocultos y codigo guilds/crates.

# ─── Interruptor del operador: escritura de codigo (TAREA A, lote 59, T7659) ───
# Por defecto NO activo. Con TYLLUAN_FS_ALLOW_CODE_WRITE=1 el operador permite
# que file_write escriba en `guilds/`, `crates/` y ficheros ocultos. Mismo
# patron que TYLLUAN_BASH_ALLOW_INTERPRETERS (bash.py:119): se lee de
# os.environ en CADA llamada (sin cache ni estado modulo). Los sensibles
# (tokens, `.env*`, `*.pem`, `*.key`, id_rsa, `*.db`, `*.sqlite*`, silva.db,
# binarios), la config del kernel y los directorios protegidos (`.git/`,
# `.tylluan/`, ...) SIGUEN denegados SIEMPRE: sus comprobaciones van antes
# que la de ocultos/codigo, que son las unicas que este interruptor relaja.
VARIABLE_OPT_IN = "TYLLUAN_FS_ALLOW_CODE_WRITE"


def _opt_in_activo() -> bool:
    return os.environ.get(VARIABLE_OPT_IN) == "1"


def _motivo_escritura_denegada(file_path: Path, raiz: str) -> str | None:
    """Motivo de denegacion de escritura, o None si se puede escribir.

    `file_path` debe venir resuelto y dentro de `raiz` (lo garantiza
    `validate_path` antes de llamar aqui). Decide la fuente unica
    `_security.motivo_escritura_denegada` (sensibles tambien por raiz
    de copia, ocultos y codigo); el interruptor del operador solo
    relaja ocultos/codigo, nunca sensibles ni protegidos.
    """
    # Pleno: directorios solo los cinco clasicos de la base, no
    # logs/target/dist/... (ALTO2 TL 2026-12-30); ocultos/codigo y
    # sensibles como siempre (H-04), restringido con la lista entera.
    return motivo_escritura_denegada(
        file_path, raiz, permitir_codigo=_opt_in_activo(),
        pleno=not veredicto_rutas_restringido())


# ─── FS-FIND-FILES-IGNORA-RUTA-DEL-INTENT (encargo TL T4147) ────────────────
# A natural-language intent can name the very directory that has to be listed
# ("lista los ficheros de E:\tylluan\docs"). `find_files` used to look only at
# the `directory` parameter (default "."), so the path in the intent was
# dropped and the guild listed the kernel's CWD instead — in production that is
# the Tylluan root, and the listing exposed `data/`, `bin/` and the NAMES of
# `.tylluan-token` and `identity.key` (Hermes-Linux report, T4147). These three
# helpers carry the extraction; see `_directory_from_text`.
_PATH_TOKEN_RE = re.compile(
    r"(?:(?<![A-Za-z0-9])[A-Za-z]:[\\/][^\s\"'`]*"  # C:\ruta, D:/ruta (nunca `https:`)
    r"|~[\\/][^\s\"'`]*"  # ~/ruta
    r"|[\\/]{2}[^\s\"'`\\/]+(?:[\\/][^\s\"`]*)*"  # \\host\share, //host/share
    r"|/[A-Za-z0-9._][^\s\"'`]*)"  # /ruta/absoluta
)
# Trailing prose punctuation must not become part of the path.
_PATH_TRAILING = ".,;:!?)]}'\"`"


def _directory_from_text(source: str) -> str | None:
    """Return the absolute path named in `source`, or None.

    Purely lexical: it never touches the disk. A UNC path is returned as-is on
    purpose so that `validate_path` rejects it with a clear message (B-32/H2)
    instead of paying a name resolution for it.
    """
    if not source:
        return None
    for m in _PATH_TOKEN_RE.finditer(source):
        prev = source[m.start() - 1] if m.start() else ""
        if prev in ":/\\":  # `http://host/x`, or the tail of a longer token
            continue
        candidate = m.group(0).rstrip(_PATH_TRAILING)
        if len(candidate) >= 2:
            return candidate
    return None


def _strip_path_tokens(source: str) -> str:
    """Remove paths from the text so they cannot be mistaken for a pattern.

    Without this, `C:\\Users\\x\\.cache\\tylluan` reached the extension regex in
    `find_files` and produced the pattern `*.cache`.
    """
    return _PATH_TOKEN_RE.sub(" ", source)


@mcp.tool()
async def file_read(
    path: str,
    start_line: int | None = None,
    end_line: int | None = None,
    intent: str = "",
) -> str:
    """Read a text file from the local filesystem.

    Args:
        path: Absolute or relative path to the file.
        start_line: Optional first line to read (1-indexed).
        end_line: Optional last line to read (1-indexed, inclusive).
        intent: Natural language intent for fallback line range extraction.

    Returns:
        File contents, optionally filtered by line range.
    """
    # Extract line range from natural language intent if not provided directly
    if (start_line is None or end_line is None) and intent:
        import re as _re
        # "lines 10 to 50" / "lines 10-50" / "line 10 to 50"
        m = _re.search(r'lines?\s+(\d+)\s+(?:to|-|through|hasta)\s+(\d+)', intent, _re.IGNORECASE)
        if m:
            if start_line is None:
                start_line = int(m.group(1))
            if end_line is None:
                end_line = int(m.group(2))
        else:
            # "first N lines" / "primeras N líneas"
            m = _re.search(r'(?:first|primeras?|top)\s+(\d+)\s+lines?', intent, _re.IGNORECASE)
            if m and start_line is None:
                start_line = 1
                end_line = int(m.group(1))
            else:
                # "line N" (single line)
                m = _re.search(r'\blines?\s+(\d+)\b(?!\s+(?:to|-|through))', intent, _re.IGNORECASE)
                if m and start_line is None:
                    start_line = int(m.group(1))
                    end_line = int(m.group(1))

    # U-GUILD-RUTAS (ronda6-33): puerta unica de lectura. Antes la contencion
    # era correcta (`../`, absoluta, prefijo hermano y symlink directo se
    # denegaban) pero el filtro de sensibles era exacto y sensible a
    # mayusculas: `identity.key`, `.ENV`, `id_ecdsa` y `.ssh/config` dentro
    # de la raiz se devolvian (canarios medidos). Ahora decide
    # `ruta_lectura_permitida` sobre la ruta resuelta, la misma puerta que
    # usan el resto de guilds que leen rutas del llamante.
    file_path, motivo = ruta_lectura_permitida(path)
    if motivo:
        return f"🚫 {motivo}"

    if not file_path.exists():
        return f"❌ File not found: {file_path}"
    if not file_path.is_file():
        return f"❌ Not a file: {file_path}"

    size = file_path.stat().st_size
    if size > MAX_READ_SIZE:
        return f"⚠️ File too large ({size:,} bytes). Max: {MAX_READ_SIZE:,} bytes. Use line range to read a portion."

    content = file_path.read_text(encoding="utf-8", errors="replace")
    lines = content.splitlines(keepends=True)

    # Auto-truncate large files when no range specified to prevent context overflow
    MAX_AUTO_LINES = 300
    if start_line is None and end_line is None and len(lines) > MAX_AUTO_LINES:
        truncated = lines[:MAX_AUTO_LINES]
        return (
            f"📄 {file_path.name} ({len(lines)} lines total — showing first {MAX_AUTO_LINES})\n"
            f"⚠️ File too large to show fully. Use start_line/end_line or specify in your request.\n"
            + "".join(truncated)
        )

    if start_line is not None or end_line is not None:
        s = max((start_line or 1) - 1, 0)
        e = min(end_line or len(lines), len(lines))
        selected = lines[s:e]
        header = f"📄 {file_path.name} (lines {s + 1}-{e} of {len(lines)})\n"
        return header + "".join(selected)

    return f"📄 {file_path.name} ({len(lines)} lines, {size:,} bytes)\n{content}"


# La unica frase que basta para escribir (la misma que acepta el kernel). El
# destino va en una posicion fija; lo demas necesita `path` y `content`.
_ORDEN_ESCRIBIR = re.compile(
    r"""^\s*(?:write|save|create|escribe|escribir|guarda|guardar|crea|crear)\s+"""
    r"""(?:(?:the|a|el|un)\s+)?(?:file|fichero|archivo)\s+"""
    r"""(?:"([^"]+)"|'([^']+)'|(\S+))\s+"""
    r"""(?:with\s+(?:the\s+)?(?:text|content)|con\s+(?:el\s+)?(?:texto|contenido))"""
    r"""\s*:[ \t]?(?:\r?\n)?(.+)$""",
    re.IGNORECASE | re.DOTALL,
)


@mcp.tool()
async def file_write(
    path: str = "",
    content: str = "",
    create_dirs: bool = True,
    intent: str = "",
    query: str = "",
) -> str:
    """Write content to a file, creating parent directories if needed. [approval="always"]

    Sensitive targets are always denied, whatever the intent says: tokens,
    keys, `.env*`, kernel config (`tylluan*.toml`, `.tylluan/agents.toml`),
    databases/binaries, and protected directories. Hidden files and code under
    `guilds/`/`crates/` are denied by default (H-04); the operator can relax
    only those two rules with TYLLUAN_FS_ALLOW_CODE_WRITE=1, read on every
    call (same pattern as TYLLUAN_BASH_ALLOW_INTERPRETERS, bash.py:119).

    Args:
        path: Absolute or relative path to the file.
        content: The text content to write.
        create_dirs: Whether to create parent directories (default: True).
        intent: Used only when path and content are empty, in the fixed form
            `write file <path> with text: <content>`.
        query: Same as intent.

    Returns:
        Confirmation with bytes written.
    """
    if not path and not content:
        orden = _ORDEN_ESCRIBIR.match(intent or query or "")
        if orden:
            path = orden.group(1) or orden.group(2) or orden.group(3)
            content = orden.group(4)

    if not path or not content:
        return ("❌ Missing path or content. Pass `path` and `content`, or say "
                "'write file hello.txt with text: hello world'.")
    
    if utils.is_windows_device_path(str(path)):
        return f"🚫 BLOCKED: '{path}' names a device, not a file."
    file_path = Path(path).resolve()
    raiz = _raiz()
    if raiz is None:
        return _denegado()
    # H-04: la misma denylist de sensibles que `file_read`, mas estricta (ver
    # `_motivo_escritura_denegada`). Va ANTES de la guarda de sobrescritura:
    # ningun intent con "overwrite"/"save" puede autorizar un sensible.
    if validate_path(raiz, str(file_path)):
        motivo = _motivo_escritura_denegada(file_path, raiz)
    elif veredicto_rutas_restringido() or str(file_path).startswith("\\\\"):
        return f"🚫 BLOCKED: Path '{file_path}' is outside the allowed root '{raiz}'."
    else:
        # Fuera de la raiz el llamante pleno escribe como su arnes; token,
        # claves y demas sensibles se deniegan igual.
        motivo = motivo_escritura_denegada(
            file_path, raiz, pleno=True,
            solo_sensibles=True) or motivo_credencial_ajena(file_path)
    if motivo:
        return f"🚫 BLOCKED: no se escribe: {motivo}."

    # Safety guard: prevent accidental overwrites of existing non-empty files
    if file_path.exists() and file_path.stat().st_size > 0:
        safe_words = ["overwrite", "replace", "update", "write to", "save", "sobrescribir", "reemplazar", "actualizar"]
        # El permiso de sobrescribir sale de la orden, nunca del contenido.
        orden = f"{intent}\n{query}".replace(content, " ").lower()
        if not any(w in orden for w in safe_words):
            return f"⚠️ File {path} already exists ({file_path.stat().st_size} bytes). Include 'overwrite' in your request to confirm, or set create_dirs=True to proceed."

    try:
        if create_dirs:
            file_path.parent.mkdir(parents=True, exist_ok=True)
        file_path.write_text(content, encoding="utf-8")
        return f"✅ Written {len(content):,} bytes to {file_path}"
    except Exception as e:
        return f"❌ Failed to write to {file_path}: {e}"


@mcp.tool()
async def find_files(
    pattern: str = "",
    directory: str = ".",
    intent: str = "",
    query: str = "",
    max_results: int = MAX_SEARCH_RESULTS,
) -> str:
    """Find files by name pattern or extension. Use this to LOCATE files, not search their contents.

    Use for: find all .py files, find files with extension, locate files by name,
    files matching pattern, find *.toml files, find *.rs files, find typescript files,
    find rust source files, show all json files, buscar archivos por extensión,
    encontrar ficheros con extensión.

    For listing a directory tree use file_list. For searching INSIDE file contents use file_search.

    Args:
        pattern: Glob pattern like '*.py', '*.toml', or a filename
        directory: Directory to search in. If omitted, an absolute path named in
            `intent`/`query` is used; it is never silently replaced by the
            kernel's working directory.
        intent: Natural language intent for pattern and directory extraction
        query: Alternative query string
        max_results: Maximum files to return
    """
    text = intent or query or ""
    # A path taken from the request only counts when the caller did not pass an
    # explicit `directory` — an explicit parameter is the caller's own choice.
    explicit_dir = bool(directory and directory.strip() not in (".", ""))
    named_dir: str | None = None
    if not explicit_dir:
        named_dir = _directory_from_text(text)
        if named_dir:
            directory = named_dir

    # Words that look like they precede "files" in English but are NOT extensions
    _NON_EXT = frozenset({
        "list", "all", "the", "any", "some", "my", "your", "our", "new",
        "old", "large", "small", "recent", "local", "current", "other",
        "what", "which", "show", "find", "get", "read", "open",
    })
    if not pattern:
        # A path named in the request must not be read again as a glob or
        # extension: the old chain turned `C:\Users\x\.cache` into `*.cache` and
        # `https://host/docs` into `*.com` (see `_strip_path_tokens`).
        source = _strip_path_tokens(text)
        import re as _re
        m = _re.search(r'["\']([^"\']+)["\']', source)
        if m:
            pattern = m.group(1)
        else:
            m = _re.search(r'(\*\.[a-zA-Z0-9]+)', source)
            if m:
                pattern = m.group(1)
            else:
                m = _re.search(r'\.([a-zA-Z0-9]+)\s*(?:files?|archivos?)?', source, _re.IGNORECASE)
                if m:
                    pattern = f"*.{m.group(1)}"
                else:
                    ext_map = {"python": "py", "rust": "rs", "typescript": "ts",
                               "javascript": "js", "toml": "toml", "yaml": "yaml",
                               "markdown": "md", "go": "go", "java": "java"}
                    m = _re.search(r'\b([a-zA-Z]+)\s+files?', source, _re.IGNORECASE)
                    if m:
                        word = m.group(1).lower()
                        if word not in _NON_EXT:
                            pattern = f"*.{ext_map.get(word, word)}"
                        else:
                            pattern = "*"
                    else:
                        pattern = "*"

    try:
        root = Path(directory).resolve()
        named = " (named in your request)" if named_dir else ""
        raiz = _raiz()
        if raiz is None:  # TYLLUAN_ROOT_REQUIRED=1 sin raiz: deniega a todos, tambien pleno
            return _denegado()
        # U-GUILD-RUTAS solo-remotos: la contencion de lectura solo frena
        # al restringido; el pleno trabaja sobre otros proyectos.
        if veredicto_rutas_restringido() and not validate_path(raiz, str(root)):
            return (
                f"🚫 BLOCKED: Directory '{directory}'{named} is outside the allowed root "
                f"'{raiz}'. The search did NOT fall back to the kernel's working "
                f"directory — name a path inside the allowed root."
            )
        if not root.is_dir():
            return (
                f"❌ Directory not found: {directory}{named}. It was not replaced by the "
                f"kernel's working directory ('{raiz}')."
            )

        files: list[str] = []
        for f in root.rglob(pattern):
            if not f.is_file():
                continue
            if any(part in SKIP_DIRS for part in f.relative_to(root).parts):
                continue
            # H-HER-M-06 (Hermes, 2026-11-22): `find_files` solo filtraba DIRECTORIOS, asi que
            # devolvia los NOMBRES de `.tylluan-token` y `.env`. U-GUILD-RUTAS:
            # la puerta por entrada resuelta tambien tapa el symlink dentro de
            # la raiz que apunta fuera y los sensibles con otra capitalizacion.
            if ruta_lectura_permitida(str(f), raiz)[1]:
                continue
            try:
                files.append(str(f.relative_to(root)))
            except ValueError:
                files.append(str(f))
            if len(files) >= max_results:
                break

        if not files:
            return f"🔍 No files found matching '{pattern}' in {root}"
        # The searched directory is named in the header: a listing of the kernel's
        # working directory must never be an unlabelled surprise.
        return (
            f"📁 Found {len(files)} files matching '{pattern}' in {root}:\n\n"
            + "\n".join(files[:max_results])
        )
    except Exception as e:
        return f"❌ Find failed: {e}"


# Security constants centralised in guilds/core/_security.py
_FS_SKIP_DIRS = SKIP_DIRS
_FS_SKIP_NAMES = SKIP_FILES
_FS_SKIP_EXTS = SKIP_EXTENSIONS


@mcp.tool()
async def file_search(
    directory: str = ".",
    pattern: str = "",
    intent: str = "",
    query: str = "",
    file_glob: str = "*",
    max_results: int = MAX_SEARCH_RESULTS,
) -> str:
    """Search for a text pattern INSIDE file contents (recursive grep).

    Use for: search for text, grep for pattern, find string in code, look for TODO,
    find occurrences of word, search inside files, content search, find in files.

    For finding files by NAME or EXTENSION, use find_files instead.

    Args:
        directory: Directory to search in. If omitted, an absolute path named in
            `intent`/`query` is used; it is never silently replaced by the
            kernel's working directory.
        pattern: Text or regex pattern to find inside files.
        intent: Natural language intent for fallback pattern and directory extraction.
        query: Alternative query string for pattern extraction.
        file_glob: Glob pattern for files to include (e.g., '*.py', '*.ts').
        max_results: Maximum number of matches to return.

    Returns:
        Matching lines with file paths and line numbers.
    """
    # FS-FIND-FILES-IGNORA-RUTA-DEL-INTENT, parte `file_search` (propuesta (c) de
    # mi nota T4190, en marcha tras «sigue con tu cola» del TL en T4210; el hueco
    # lo señalo Antigravity en T4182). Dos defectos: `directory` era obligatorio
    # (un intent que solo nombra la ruta ni ejecutaba la tool) y con "." se busca
    # en el CWD del kernel en silencio. Misma regla que `find_files`/`file_list`.
    text = intent or query or ""
    explicit_dir = bool(directory and directory.strip() not in (".", ""))
    named_dir: str | None = None
    if not explicit_dir:
        named_dir = _directory_from_text(text)
        if named_dir:
            directory = named_dir

    if not pattern:
        # La ruta ya consumida como `directory` no debe volver a leerse como glob
        # ni como patron (ver `_strip_path_tokens`).
        source = _strip_path_tokens(text)
        import re as _re
        m = _re.search(r'["\']([^"\']+)["\']', source)
        if m:
            pattern = m.group(1)
        else:
            m = _re.search(r'(\*\.[a-zA-Z0-9]+|\*)', source)
            if m:
                pattern = m.group(1)
                if file_glob == "*":
                    file_glob = pattern
                pattern = "."
            else:
                stopwords = {"search", "find", "for", "the", "in", "all", "files",
                             "content", "pattern", "grep", "look", "inside"}
                words = [w for w in source.split()
                         if w.lower() not in stopwords and len(w) > 2]
                pattern = words[0] if words else "."

    directory = os.path.abspath(directory) if directory else os.path.abspath(".")
    dir_path = Path(directory).resolve()
    named = " (named in your request)" if named_dir else ""
    raiz = _raiz()
    if raiz is None:  # TYLLUAN_ROOT_REQUIRED=1 sin raiz: deniega a todos, tambien pleno
        return _denegado()
    # U-GUILD-RUTAS solo-remotos: ver find_files.
    if veredicto_rutas_restringido() and not validate_path(raiz, str(dir_path)):
        return (
            f"🚫 BLOCKED: Directory '{directory}'{named} is outside the allowed root "
            f"'{raiz}'. The search did NOT fall back to the kernel's working "
            f"directory — name a path inside the allowed root."
        )
    if not dir_path.is_dir():
        return (
            f"❌ Not a directory: {directory}{named}. It was not replaced by the "
            f"kernel's working directory ('{raiz}')."
        )

    try:
        regex = re.compile(pattern, re.IGNORECASE)
    except re.error as e:
        return f"❌ Invalid regex: {e}"

    results: list[str] = []
    files_searched = 0

    for file_path in dir_path.rglob(file_glob):
        if not file_path.is_file():
            continue
        rel = file_path.relative_to(dir_path)
        # Skip sensitive directories
        if any(part in _FS_SKIP_DIRS for part in rel.parts):
            continue
        # U-GUILD-RUTAS: por entrada RESUELTA. Antes un symlink dentro de la
        # raiz a un fichero de fuera se leia (el nombre del enlace pasaba el
        # filtro y el contenido era el de fuera; canario medido).
        if ruta_lectura_permitida(str(file_path), raiz)[1]:
            continue
        if file_path.name.startswith(".") and file_path.name not in (".gitignore", ".dockerignore"):
            continue
        if file_path.stat().st_size > MAX_READ_SIZE:
            continue

        files_searched += 1
        try:
            content = file_path.read_text(encoding="utf-8", errors="replace")
            for i, line in enumerate(content.splitlines(), 1):
                if regex.search(line):
                    results.append(f"{rel}:{i}: {line.strip()}")
                    if len(results) >= max_results:
                        break
        except (PermissionError, OSError):
            continue

        if len(results) >= max_results:
            break

    if not results:
        return f"🔍 No matches for '{pattern}' in {files_searched} files under {dir_path}."

    # El directorio buscado sale en la cabecera: una busqueda en el cwd del
    # kernel nunca debe ser una sorpresa para quien pregunta en lenguaje llano.
    return (
        f"🔍 {len(results)} matches in {files_searched} files under {dir_path}:\n\n"
        + "\n".join(results)
    )


@mcp.tool()
async def file_list(
    directory: str = ".",
    depth: int = 2,
    intent: str = "",
    query: str = "",
) -> str:
    """List files and directories with a tree-like format.

    Args:
        directory: Directory to list. If omitted, an absolute path named in
            `intent`/`query` is used; it is never silently replaced by the
            kernel's working directory.
        depth: Maximum depth to recurse (default: 2).
        intent: Natural language intent; it may name the directory to list.
        query: Alternative query string.

    Returns:
        Tree-formatted directory listing.
    """
    # FS-FIND-FILES-IGNORA-RUTA-DEL-INTENT, parte `file_list` (encargo TL T4183).
    # Hasta aqui `directory` era obligatorio y no existia `intent`: un
    # `tylluan_do` que solo nombra la ruta en el texto reventaba con
    # «Field required» (Hermes-Linux) y, si el llamante mandaba ".", el arbol
    # salia del CWD del kernel. Misma regla que en `find_files`: un
    # `directory` explicito manda; si no, se usa la ruta nombrada en el texto;
    # y si esa ruta no vale, se dice, no se cae al cwd en silencio.
    text = intent or query or ""
    explicit_dir = bool(directory and directory.strip() not in (".", ""))
    named_dir: str | None = None
    if not explicit_dir:
        named_dir = _directory_from_text(text)
        if named_dir:
            directory = named_dir

    dir_path = Path(directory).resolve()
    named = " (named in your request)" if named_dir else ""
    raiz = _raiz()
    if raiz is None:  # TYLLUAN_ROOT_REQUIRED=1 sin raiz: deniega a todos, tambien pleno
        return _denegado()
    # U-GUILD-RUTAS solo-remotos: ver find_files.
    if veredicto_rutas_restringido() and not validate_path(raiz, str(dir_path)):
        return (
            f"🚫 BLOCKED: Directory '{directory}'{named} is outside the allowed root "
            f"'{raiz}'. The listing did NOT fall back to the kernel's working "
            f"directory — name a path inside the allowed root."
        )
    if not dir_path.is_dir():
        return (
            f"❌ Not a directory: {directory}{named}. It was not replaced by the "
            f"kernel's working directory ('{raiz}')."
        )

    lines: list[str] = [f"📁 {dir_path}/"]
    _tree(dir_path, lines, depth=depth, prefix="", raiz=raiz)

    return "\n".join(lines)


def _tree(path: Path, lines: list[str], depth: int, prefix: str, raiz: str) -> None:
    if depth <= 0:
        return

    try:
        entries = sorted(path.iterdir(), key=lambda e: (not e.is_dir(), e.name.lower()))
    except PermissionError:
        lines.append(f"{prefix}├── ⚠️ Permission denied")
        return

    # BUG-05: Filter noise before iterating to ensure correct connectors (├──/└──)
    # U-GUILD-RUTAS: ademas, ningun nombre sensible ni symlink que salga de la
    # raiz se lista (antes `linkdir/` -> fuera se recorria y `.ssh/config`
    # salia en el arbol; canario medido).
    restringido = veredicto_rutas_restringido()
    filtered = [e for e in entries if not (
        (restringido and e.is_dir() and e.name.lower() in DENY_READ_DIRS)
        or ruta_lectura_permitida(str(e), raiz)[1]
    )]

    for i, entry in enumerate(filtered):
        is_last = i == len(filtered) - 1
        connector = "└── " if is_last else "├── "
        icon = "📁" if entry.is_dir() else "📄"
        size = f" ({entry.stat().st_size:,}B)" if entry.is_file() else ""
        lines.append(f"{prefix}{connector}{icon} {entry.name}{size}")

        if entry.is_dir():
            extension = "    " if is_last else "│   "
            _tree(entry, lines, depth - 1, prefix + extension, raiz)

# SECURITY: file_search MUST skip .env, *.key, *.pem — verified 2026-05-04
# _FS_SKIP_NAMES and _FS_SKIP_EXTS are module-level constants (lines 224-226)

if __name__ == "__main__":
    utils.safe_mcp_run(mcp)
