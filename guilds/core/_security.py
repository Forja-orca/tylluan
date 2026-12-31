"""
Sovereign Security Configuration for TylluanNexus Guilds.
Centralizes exclusion patterns and safety constants.
"""
# Not a standalone guild (not registered in tylluan.toml as an MCP server) --
# imported directly as a shared utility module by filesystem.py and search.py
# for their security-exclusion constants. This is intentional, not dead code.

# Directories to skip during recursive filesystem operations
SKIP_DIRS = {
    ".git", ".venv", "__pycache__", "node_modules", "target", "dist", 
    ".pytest_cache", ".mypy_cache", ".ruff_cache", "backups", "logs",
    ".gemini", ".anthropic"
}

# Sensitive files to never read or search
SKIP_FILES = {
    "tylluan.db", "silva.db", "mailbox.db", ".env", ".tylluan-token", 
    "tylluan-nexus.pid", "Cargo.lock", "package-lock.json", "id_rsa", "id_ed25519",
    # 2026-11-21 (Deep): el token del segundo plano (.forja-token) estaba fuera de esta lista
    # y `file_read` lo devolvia en produccion, igual que el maestro.
    ".forja-token",
}

# Binary or large extensions to ignore by default
SKIP_EXTENSIONS = {
    ".exe", ".dll", ".so", ".dylib", ".bin", ".pyc", ".pyo", ".pyd",
    ".db", ".sqlite", ".tar", ".gz", ".zip", ".7z", ".png", ".jpg", ".jpeg",
    ".gif", ".svg", ".ico", ".pdf", ".docx", ".xlsx", ".pptx",
    # U-GUILD-RUTAS (ronda6-33): claves y secretos por extension. Faltaban y
    # `file_read` devolvia `identity.key` dentro de la raiz (canario medido).
    ".key", ".pem", ".p12", ".pfx", ".token", ".secret", ".sqlite3",
}

# --- U-GUILD-RUTAS (ronda6-33, rehecha solo-remotos): sensibles ------------
# La denylist anterior era exacta y sensible a mayusculas (`file_read` miraba
# `name in SKIP_FILES`): `.ENV`, `id_ecdsa`, `.ssh/config` e `identity.key`
# se leian dentro de la raiz. Esta es la unica lista que decide; la usan
# `utils.ruta_lectura_permitida` y, a traves de el, todas las tools guild que
# leen una ruta del llamante.
#
# Rechazo TL (2026-12-27): aplicar la puerta a TODOS encerraba al operador
# local (~17 guilds limitados a la raiz de Tylluan). Ahora la puerta solo
# actua para el llamante que el KERNEL marca restringido (invitado, reader,
# bypass publico, sin principal, modo menor): el veredicto viaja sellado en
# el `_meta` MCP de la llamada (`tylluan/rutas`, lo escribe el kernel en sus
# dos embudos de dispatch sobrescribiendo lo que trajera el llamante) y aqui
# se lee del contexto de la peticion FastMCP. El guild por si solo no sabe
# quien llama (subproceso longevo, env fijado al spawn, args del llamante),
# asi que ningun arg/env de la llamada vale como prueba de «local».
import os as _os
from pathlib import Path as _Path

RUTAS_META_KEY = "tylluan/rutas"


def veredicto_rutas_restringido() -> bool:
    """True si el kernel sello esta llamada como restringida.

    Sin veredicto: si el guild lo lanzo el kernel (lleva su credencial
    efimera `TYLLUAN_GUILD_TOKEN`), restringido — una llamada que pierda
    el sello no se vuelve plena en silencio. Sin kernel (guild lanzado a
    mano por el operador en su maquina), pleno: como hoy.
    """
    try:
        from mcp.server.lowlevel.server import request_ctx

        meta = request_ctx.get().meta
    except Exception:
        meta = None
    valor = None
    if meta is not None:
        extra = getattr(meta, "model_extra", None) or {}
        valor = extra.get(RUTAS_META_KEY)
        if valor is None and hasattr(meta, "model_dump"):
            valor = meta.model_dump().get(RUTAS_META_KEY)
    if valor == "restringido":
        return True
    if valor == "pleno":
        return False
    return bool(_os.environ.get("TYLLUAN_GUILD_TOKEN"))

# Nombres exactos (en minusculas; la comparacion normaliza).
DENY_READ_NAMES = frozenset(
    {n.lower() for n in SKIP_FILES}
    | {
        "tylluan.toml",
        "agents.toml",
        "identity.key",
        "authorized_keys",
        "credentials",
        ".gitconfig",
        ".netrc",
        ".tylluan-db-key",
        ".npmrc",
        ".pypirc",
    }
)
DENY_READ_EXTS = frozenset({e.lower() for e in SKIP_EXTENSIONS})
# Directorios donde nunca se lee por una tool guild: estado/config del
# kernel, credenciales y los SKIP compartidos. `.git` incluido: su `config`
# puede llevar credenciales en la URL del remoto.
DENY_READ_DIRS = frozenset(
    {d.lower() for d in SKIP_DIRS}
    | {".tylluan", ".ssh", ".gnupg", ".aws", ".azure", ".kube"}
)
# Directorios denegados tambien al pleno (ALTO2 TL 2026-12-30: la serie
# bloqueo logs/, target/, dist/, node_modules/, backups/ y .venv/ para
# TODOS, operador incluido; la base de bash solo negaba estos cinco).
# Para el no restringido se vuelve a eso; el restringido conserva
# DENY_READ_DIRS entero. Los SKIP_DIRS siguen siendo salto de escaneo
# recursivo (ruido), no bloqueo de lectura directa.
DENY_DIRS_TODOS = frozenset({".tylluan", ".git", ".ssh", ".gnupg", ".aws"})
_DENY_READ_PREFIXES = ("id_rsa", "id_ed25519", "id_ecdsa", "id_dsa")
# Copias y rotaciones de un sensible siguen siendo el sensible
# (devoluciones TL 2026-12-30: identity.key.bak, identity.key.backup,
# identity.key.bak1, tylluan.toml.bak-20261230 y «tylluan - copy.toml»
# pasaban). No es una lista cerrada de sufijos: se casa por la RAIZ
# sensible (todo prefijo/sufijo cortado en un separador) y por la
# EXTENSION INTERIOR (identity.key.txt), asi cualquier copia que un
# sistema operativo o una rotacion invente sigue denegada.
import re as _re

_SECRET_EXT_NAMES = frozenset(
    {"key", "pem", "p12", "pfx", "token", "secret", "db", "sqlite", "sqlite3"}
)
# Extensiones de codigo/estructura reconocidas (RUTAS-ARREGLO MEDIO): en
# codigo los puntos son palabras del nombre, no extensiones sensibles
# (auth.token.service.ts, user.db.ts, process.env.ts, src/api.key.ts los
# permitia la base). El check de extension interior solo se dispara si el
# final NO esta aqui. Espejo del mapa de lenguajes de utils.detect_language.
_SOURCE_EXTS = frozenset({
    ".py", ".js", ".ts", ".jsx", ".tsx", ".rs", ".go", ".java", ".c",
    ".cpp", ".h", ".cs", ".rb", ".php", ".swift", ".kt", ".sql", ".sh",
    ".ps1", ".yaml", ".yml", ".json", ".toml", ".md",
})
# Directorios de credenciales: denegados tambien como componente FINAL
# (cwd=<raiz>/.git pasaba porque solo se miraban los padres, ALTO1).
_DENY_DIR_FINAL = frozenset(
    {".git", ".tylluan", ".ssh", ".gnupg", ".aws", ".azure", ".kube"}
)
# RUTAS-ARREGLO2 (hallazgo 2): pares directorio/fichero con credenciales
# de herramientas que el pleno leia fuera de la raiz porque no estaban
# en la lista (.npmrc/.pypirc ya estaban por nombre). Se comprueban
# como sufijo de la ruta completa, para todo llamante.
_DENY_READ_PATH_SUFFIXES = (
    ".claude/.credentials.json",
    ".docker/config.json",
)
_MARCAS_COPIA = _re.compile(
    r"[\s\-_.~]*(?:copy|copia|backup|bak\d*|old|orig|save|swp|swo|tmp"
    r"|\(\d+\)|\d{8}(?:[\-_ ]\d+)?)$"
)
_PREFIJO_COPIA = _re.compile(r"^(?:copy of|copia de)[\s\-_]+")


def _variantes_sensibles(name: str):
    """El nombre y sus raices de copia: sin marcas de copia, sin
    almohadillas de autosave, sin prefijo «copy of» ni digitos finales,
    en cierre (identity.key.backup -> identity.key; «tylluan -
    copy.toml» -> tylluan.toml; #identity.key# -> identity.key).

    NO se corta por fragmentos (MEDIO3 TL 2026-12-30): test_credentials.py,
    credentials.rs e icon.svg.tsx son trabajo normal y la version que
    cortaba en cada separador los denegaba. Solo se despoja lo que es
    marca de copia; el resto del nombre tiene que ser el sensible."""
    vistas: list[str] = []
    cola = [name]
    while cola:
        actual = cola.pop()
        actual = actual.strip().rstrip(" .~")
        if not actual or actual in vistas:
            continue
        vistas.append(actual)
        # Autosave/lock de editor: #identity.key#, .#identity.key,
        # identity.key# (MEDIO2 TL 2026-12-30).
        despojado = actual[2:] if actual.startswith(".#") else actual
        despojado = despojado.strip("#")
        if despojado != actual:
            cola.append(despojado)
        sin_marca = _MARCAS_COPIA.sub("", actual)
        if sin_marca != actual:
            cola.append(sin_marca)
        sin_prefijo = _PREFIJO_COPIA.sub("", actual)
        if sin_prefijo != actual:
            cola.append(sin_prefijo)
        if actual[-1:].isdigit():
            cola.append(actual.rstrip("0123456789"))
        if "." in actual:
            tallo, _, ext = actual.rpartition(".")
            tallo_sin = _MARCAS_COPIA.sub("", tallo)
            if tallo_sin != tallo:
                cola.append(f"{tallo_sin}.{ext}")
    return vistas


def motivo_lectura_denegada(ruta, raiz=None, permitir_exts=(),
                            pleno=False) -> str | None:
    """Motivo de denegacion de lectura, o None si se puede leer.

    `ruta` debe venir RESUELTA (symlinks y `..` normalizados) para que un
    enlace a un sensible se deniegue por su destino real. Si se pasa `raiz`,
    los directorios protegidos se miran solo dentro de ella (una raiz que
    viva bajo un directorio llamado p. ej. `logs` no se autobloquea).
    `permitir_exts` exime SOLO la regla de extension para las tools cuyo
    trabajo es ese formato (vision/audio/ffmpeg/ingest leen media y PDF,
    que SKIP_EXTENSIONS bloquea para la lectura de texto): nombres y
    directorios sensibles se siguen denegando igual.
    `pleno=True` es la puerta que vale para todo llamante (ALTO1/2 TL
    2026-12-30): token, claves y sensibles denegados tambien al pleno,
    pero los directorios denegados son solo los cinco clasicos de la
    base (.tylluan/.git/.ssh/.gnupg/.aws), no logs/target/dist/...;
    el restringido conserva la lista entera de directorios.
    """
    p = _Path(ruta)
    # Win32 ignora puntos/espacios finales y el sufijo `:stream` (ADS): el
    # nombre que se comprueba es el que el sistema de ficheros abrira.
    name = p.name.split(":")[0].rstrip(" .").lower()
    if name in (DENY_DIRS_TODOS if pleno else _DENY_DIR_FINAL):
        return f"el directorio '{p.name}/' esta protegido (estado, credenciales o control de versiones)"
    # Una extension de secreto/clave/BD no se puede eximir ni pidiendolo.
    _no_eximibles = {"." + e for e in _SECRET_EXT_NAMES}
    _eximidas = {e.lower() for e in permitir_exts} - _no_eximibles
    for variante in _variantes_sensibles(name):
        if variante in DENY_READ_NAMES or variante.startswith(".env"):
            return f"'{p.name}' es un fichero sensible (token, clave o configuracion del kernel)"
        # El sensible entero tras un separador (my-tylluan.toml,
        # x.tylluan.toml, my_credentials): no es fragmento, es el
        # nombre sensible completo con prefijo. test_credentials.py y
        # credentials.rs no casan: el sensible no cierra el nombre.
        if any(
            variante.endswith(sep + sensible)
            for sensible in DENY_READ_NAMES
            if "." in sensible or sensible in ("credentials", "authorized_keys")
            for sep in ("-", "_", ".", " ")
        ):
            return f"'{p.name}' es un fichero sensible (token, clave o configuracion del kernel)"
        if _re.match(r"^(?:tylluan|agents)(?:[\s\-_.]|$).*\.toml$", variante):
            return f"'{p.name}' es configuracion del kernel (tylluan/agents*.toml)"
        if variante.startswith(_DENY_READ_PREFIXES):
            return f"'{p.name}' parece una clave privada SSH"
        # Extension secreta INTERIOR: x.key.txt es la clave con otro final.
        # `env` tambien: prod.env.local / test.env son config de entorno,
        # no trabajo normal. En CODIGO los puntos son palabras del nombre
        # (auth.token.service.ts, user.db.ts, process.env.ts y
        # src/api.key.ts los permitia la base): solo se dispara si el
        # final NO es fuente (icon.svg.tsx no casa: svg no es secreta).
        if _Path(variante).suffix not in _SOURCE_EXTS:
            for segmento in variante.split(".")[1:]:
                if _re.fullmatch(r"(?:key|pem|p12|pfx|token|secret|db|sqlite3?|env)\d*", segmento):
                    return f"'{p.name}' lleva una extension sensible interior (.{segmento})"
        suffix = _Path(variante).suffix
        if suffix in _eximidas:
            suffix = ""
        if suffix in DENY_READ_EXTS or variante.endswith((".db-wal", ".db-shm", ".db-journal")):
            return f"'{p.name}' tiene una extension sensible o binaria ({suffix or 'sidecar de BD'})"
    # RUTAS-ARREGLO2 (hallazgo 2): credenciales de herramienta como par
    # directorio/fichero (.claude/.credentials.json, .docker/config.json);
    # vale dentro y fuera de la raiz y para todo llamante.
    joined = "/".join(part.lower() for part in p.parts)
    for par in _DENY_READ_PATH_SUFFIXES:
        if joined.endswith(par):
            return f"'{p.name}' es una credencial de herramienta ({par})"
    if raiz is not None:
        try:
            partes = p.relative_to(_Path(raiz).resolve()).parts[:-1]
        except ValueError:
            partes = p.parts[:-1]
    else:
        partes = p.parts[:-1]
    dirs_denegados = DENY_DIRS_TODOS if pleno else DENY_READ_DIRS
    for part in partes:
        if part.lower() in dirs_denegados:
            return f"el directorio '{part}/' esta protegido (estado, credenciales o control de versiones)"
    return None


# Escritura: la misma fuente que lectura, mas lo que file_write ya
# denegaba (H-04) y las demas tools que escriben no miraban (MEDIO1
# TL 2026-12-30: el restringido sobrescribia codigo con yaml_merge,
# ffmpeg, seed, comfy, ast_rename o formateadores).
_WRITE_ALLOW_HIDDEN = frozenset({".gitignore", ".dockerignore", ".editorconfig"})
_WRITE_DENY_CODE_DIRS = ("guilds", "crates")


# Fuera de la raiz el llamante pleno escribe; estos son credenciales de otras
# herramientas que la lista de lectura del repo no nombra.
_CRED_NOMBRES_ESCRITURA = frozenset({
    ".claude.json", "auth.json", "_netrc", ".netrc", ".pgpass", "pgpass.conf",
    ".yarnrc.yml", "credentials.toml", "credentials.tfrc.json", "secrets.json",
    "secrets.yaml", "secrets.yml", "token.json", "stored_tokens", ".vault-token",
    "application_default_credentials.json", "adc.json", "service-account.json",
    "rclone.conf", ".boto", ".s3cfg", ".my.cnf", "nuget.config",
    "settings-security.xml",
})
_CRED_EXTS_ESCRITURA = (".kdbx", ".ppk")
_CRED_RUTAS_ESCRITURA = (
    "/gh/hosts.yml", "/github cli/hosts.yml", "/.m2/settings.xml",
    "/.huggingface/token", "/huggingface/token", "/github-copilot/apps.json",
)


def motivo_credencial_ajena(ruta) -> str | None:
    p = _Path(ruta)
    name = p.name.split(":")[0].rstrip(" .").lower()
    entera = "/".join(part.rstrip(" .").lower() for part in p.parts)
    # Las copias (auth.json.bak, «auth - copy.json») cuentan como el original.
    for variante in (*_variantes_sensibles(name), name):
        if (variante in _CRED_NOMBRES_ESCRITURA
                or variante.endswith(_CRED_EXTS_ESCRITURA)
                or variante.startswith("client_secret")):
            return f"'{p.name}' es un fichero de credenciales"
    if entera.endswith(_CRED_RUTAS_ESCRITURA):
        return f"'{p.name}' es un fichero de credenciales"
    return None


def motivo_escritura_denegada(ruta, raiz=None, permitir_exts=(),
                              permitir_codigo=False, pleno=False,
                              solo_sensibles=False) -> str | None:
    """Motivo de denegacion de ESCRITURA, o None si se puede escribir.

    Sensibles y protegidos como en lectura; ademas ocultos y codigo
    (`guilds/`, `crates/` si existen bajo la raiz), que solo relaja el
    interruptor del operador (`permitir_codigo`, el mismo
    TYLLUAN_FS_ALLOW_CODE_WRITE de file_write).
    `pleno=True`: los directorios NO se relajan (RUTAS-ARREGLO ALTO:
    la relajacion ALTO2 vale solo para lectura; aqui se conserva
    DENY_READ_DIRS para todos).
    `solo_sensibles=True`: puerta de escritura del pleno en las demas
    tools que escriben: token/claves/sensibles denegados como a todos
    (ALTO1), sin ganar la puerta de ocultos/codigo de file_write."""
    # RUTAS-ARREGLO ALTO: un .pth en .venv ejecuta codigo y
    # logs/target/dist/node_modules/backups no son donde el pleno
    # escribe; la base no se lo permitia. `pleno` ya no relaja aqui los
    # directorios: la escritura mantiene la lista entera para todos.
    motivo = motivo_lectura_denegada(ruta, raiz, permitir_exts)
    # Windows: `carpeta::$INDEX_ALLOCATION` crea la carpeta protegida sin
    # casar con su nombre.
    if not motivo and _os.name == "nt" and any(":" in parte for parte in _Path(ruta).parts[1:]):
        motivo = "la ruta lleva un flujo alternativo (`:`)"
    # Win32 quita puntos y espacios finales: `.ssh./config` crea `.ssh`.
    if not motivo and _os.name == "nt" and any(
            parte not in (".", "..") and parte != parte.rstrip(" .")
            for parte in _Path(ruta).parts[1:]):
        motivo = "un componente de la ruta acaba en punto o espacio"
    if solo_sensibles:
        return motivo
    if motivo:
        return motivo
    p = _Path(ruta)
    name = p.name.split(":")[0].rstrip(" .").lower()
    if name.startswith(".") and name not in _WRITE_ALLOW_HIDDEN and not permitir_codigo:
        return f"'{p.name}' es un fichero oculto; no se escribe"
    if raiz is not None and not permitir_codigo:
        try:
            rel = p.relative_to(_Path(raiz).resolve())
        except ValueError:
            return "la ruta resuelta queda fuera de la raiz permitida"
        if rel.parts and rel.parts[0].lower() in _WRITE_DENY_CODE_DIRS:
            primero = rel.parts[0].lower()
            if (_Path(raiz) / primero).is_dir():
                return (
                    f"'{primero}/' es codigo de guilds/kernel dentro de la raiz; "
                    "escribir ahi plantaria codigo ejecutable"
                )
    return None

# Patrones de nombre sensible que un glob tiene que cubrir ademas de los
# conjuntos exactos (U-GUILD-RUTAS: rg devolvia `id_ecdsa` dentro de la raiz
# porque ningun glob lo nombraba). Espejo de motivo_lectura_denegada.
_DENY_READ_GLOBS = (
    ".env*", "id_rsa*", "id_ed25519*", "id_ecdsa*", "id_dsa*",
    "tylluan*.toml", "tylluan*.toml.*", "agents*.toml", "agents*.toml.*",
    "*.db-wal", "*.db-shm", "*.db-journal",
    # RUTAS-ARREGLO MEDIO: fuera los globs de extension interior
    # (*.key.*, *.token.*, *.db.*, *.pem.*, ...). Omitian en silencio el
    # codigo que la puerta permite (auth.token.service.ts, user.db.ts,
    # src/api.key.ts). Las extensiones finales sensibles (*.key, *.pem,
    # *.db, ...) las sigue cubriendo el bucle de SKIP_EXTENSIONS de
    # patrones_exclusion_sensibles; lo fino lo decide la puerta por
    # resultado, no el glob.
)


def patrones_exclusion_sensibles():
    """Globs de nombres sensibles: UNICA fuente para rg/grep (search,
    code_analysis y bash). Espejo de motivo_lectura_denegada: nombre
    exacto, su raiz con cualquier sufijo de copia y extension interior."""
    patrones = list(_DENY_READ_GLOBS)
    for f in sorted(DENY_READ_NAMES):
        # RUTAS-ARREGLO MEDIO: fuera `f"{f}.*"` (credentials.* tapaba en
        # silencio credentials.rs); las copias con punto (credentials.backup)
        # las deniega la puerta por marca de copia, resultado a resultado.
        patrones.extend([f, f"{f}-*", f"{f} *", f"{f}_*", f"{f}~*",
                         f"#{f}#", f".#{f}", f"#{f}", f"{f}#"])
    for e in sorted(SKIP_EXTENSIONS):
        patrones.append(f"*{e}")
    return patrones


def rg_exclude_flags(forzar=False, pleno=False):
    """Returns ripgrep-compatible glob flags based on SKIP constants.

    Solo para el llamante restringido: el pleno escanea como hoy, sin
    que la lista de sensibles le oculte resultados de su propio trabajo.
    `forzar` es para bash, cuya puerta de sensibles vale para todos;
    con `pleno=True` los directorios excluidos son solo los cinco
    clasicos, no logs/target/dist/... (ALTO2 TL 2026-12-30).
    """
    if not forzar and not veredicto_rutas_restringido():
        return []
    flags = []
    for d in sorted(DENY_DIRS_TODOS if pleno else DENY_READ_DIRS):
        flags.extend(["--iglob", f"!{d}/"])
    for g in patrones_exclusion_sensibles():
        flags.extend(["--iglob", f"!{g}"])
    return flags


def grep_exclude_args(forzar=False, pleno=False):
    """Equivalente para `grep -r` de rg_exclude_flags (mismos sensibles)."""
    if not forzar and not veredicto_rutas_restringido():
        return []
    args = []
    for d in sorted(DENY_DIRS_TODOS if pleno else DENY_READ_DIRS):
        args.append(f"--exclude-dir={d}")
    for g in patrones_exclusion_sensibles():
        args.append(f"--exclude={g}")
    return args
