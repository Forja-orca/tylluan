"""
TylluanNexus Database Guild — SQLite operations without external services.

This guild provides:
    - Query a SQLite database inside the confined data root (SELECT only)
    - List tables and schema
    - Export to CSV
    - Basic CRUD operations on those same confined databases

Security (H-05, auditoria 2026-12-15): this guild used to allow the whole
home directory plus the cwd, compared with `startswith` and no separator
(a sibling directory sharing a prefix passed), so `db_query` could read the
kernel's own databases (`data/peers.db` with federation tokens in clear,
`tylluan.db`, `silva.db`...). Now:
    - Databases must live under the data root: `<TYLLUAN_ROOT>/data` (and
      `db/`) by default, or the explicit `TYLLUAN_DB_ROOT` config
      (os.pathsep-separated list). The home directory is NOT allowed.
    - Containment is checked by path components on the resolved path
      (symlinks/`..` normalised first), never by string prefix.
    - The kernel's own databases are denied by name wherever they sit.
    - Table identifiers are validated against the real schema before use;
      no free f-string interpolation of caller input into SQL.
    - Read tools open the file read-only (`mode=ro`); CSV export output is
      confined to the same data root.

Status: operational (degraded: requires mcp fastmcp installed)
Last verified: 2026-05-11
"""

import os
import sqlite3
import json
import csv
import io
import re
import sys
from pathlib import Path
from typing import Optional, List, Dict, Any
from contextlib import contextmanager

_MCP_AVAILABLE = False
try:
    from mcp.server.fastmcp import FastMCP
    from guilds.core import utils
    from guilds.core._root import raiz_o_deniega
    from guilds.core._security import veredicto_rutas_restringido
    _MCP_AVAILABLE = True
except ImportError as e:
    _MCP_AVAILABLE = False
    print(f"⚠️ Database Guild: MCP dependencies not available: {e}", file=sys.stderr)

if _MCP_AVAILABLE:
    mcp = FastMCP("tylluan-database")
else:
    class StubMCP:
        @staticmethod
        def tool(func):
            return func
    mcp = StubMCP()

# Config explicita de raices de datos. Sin ella, la raiz es el directorio de
# datos del proyecto (<TYLLUAN_ROOT>/data y db/), nunca el home completo.
VARIABLE_RAIZ_BD = "TYLLUAN_DB_ROOT"

# Bases de datos del propio kernel: denegadas por nombre esten donde esten,
# porque la raiz de datos por defecto es justo donde viven (peers.db guarda
# tokens de federacion en claro; silva.db es la memoria). Se compara el stem
# en minusculas, asi que tambien caen copias tipo `silva_copy.db`/`tylluan_3.db`
# por los prefijos de abajo.
_KERNEL_DB_STEMS = frozenset({
    "peers", "tylluan", "silva", "mailbox", "coloquio", "coloquio_digest",
    "guild_audit", "journal", "agent_cards", "agent_profiles", "contracts",
    "dispatch", "pending_dispatches", "audit", "legacy_audit", "episodes",
    "forja", "task_context", "memory",
})
_KERNEL_DB_PREFIXES = ("silva", "tylluan", "peers", "mailbox", "coloquio", "guild_audit")
_DB_EXTENSIONS = frozenset({".db", ".sqlite", ".sqlite3"})


def _raices_permitidas() -> list[Path]:
    """Raices de datos permitidas, resueltas. Lista vacia = fallo cerrado."""
    declaradas = os.environ.get(VARIABLE_RAIZ_BD, "")
    if declaradas.strip():
        return [Path(p).expanduser().resolve() for p in declaradas.split(os.pathsep) if p.strip()]
    raiz, _error = raiz_o_deniega() if _MCP_AVAILABLE else (os.getcwd(), None)
    if raiz is None:
        return []
    base = Path(raiz).resolve()
    return [base / "data", base / "db"]


def _es_bd_del_kernel(path: Path) -> bool:
    stem = path.name.split(":")[0].rstrip(" .").lower()
    for ext in (".db-wal", ".db-shm", ".db-journal"):
        if stem.endswith(ext):
            stem = stem[: -len(ext)] + ".db"
            break
    stem = Path(stem).stem
    return stem in _KERNEL_DB_STEMS or stem.startswith(
        tuple(p + "_" for p in _KERNEL_DB_PREFIXES)
    ) or stem.startswith(tuple(p + "-" for p in _KERNEL_DB_PREFIXES))


def _ruta_confinada(db_path: str) -> Path:
    """Ruta resuelta de la BD si esta confinada y no es del kernel.

    Comparacion por componentes (`is_relative_to`) sobre la ruta resuelta:
    un directorio hermano con prefijo comun (`data-evil` frente a `data`) o un
    symlink que sale de la raiz no pasan, que era el bypass de `startswith`.
    """
    if not db_path or not str(db_path).strip():
        raise PermissionError("Access denied: empty database path")
    # Sin expanduser: `~/...` apuntaria al home, que ya no es raiz permitida.
    path = Path(db_path).resolve()
    if path.suffix.lower() not in _DB_EXTENSIONS:
        raise PermissionError(
            f"Access denied: {db_path} is not a SQLite database file (.db/.sqlite/.sqlite3)"
        )
    if _es_bd_del_kernel(path):
        raise PermissionError(
            f"Access denied: {path.name} is one of the kernel's own databases; "
            "the database guild never opens it"
        )
    if any(part.lower() in (".tylluan", ".ssh", ".gnupg") for part in path.parts):
        raise PermissionError(f"Access denied: {db_path} is inside a protected directory")
    raices = _raices_permitidas()
    if not raices:
        raise PermissionError(
            "Access denied: no data root configured "
            f"(set {VARIABLE_RAIZ_BD} or TYLLUAN_ROOT)"
        )
    if not any(path.is_relative_to(raiz) for raiz in raices):
        raise PermissionError(
            f"Access denied: {db_path} is outside the confined data root "
            f"({', '.join(str(r) for r in raices)}). Set {VARIABLE_RAIZ_BD} "
            "explicitly to allow another data directory; the home directory "
            "is not allowed by default."
        )
    return path


def get_connection(db_path: str, read_only: bool = False) -> sqlite3.Connection:
    """Create a confined database connection (read-only unless writing)."""
    path = _ruta_confinada(db_path)
    if not path.is_file():
        raise FileNotFoundError(f"Database not found: {db_path}")
    mode = "ro" if read_only else "rw"
    conn = sqlite3.connect(f"file:{path}?mode={mode}", uri=True)
    conn.row_factory = sqlite3.Row
    return conn


@contextmanager
def safe_db(db_path: str, read_only: bool = False):
    """Context manager for safe DB operations."""
    conn = get_connection(db_path, read_only=read_only)
    try:
        yield conn
    finally:
        conn.close()


def _tabla_validada(conn: sqlite3.Connection, table: str) -> str:
    """Identificador citado de `table` si existe en el esquema real.

    H-05: antes el nombre iba interpolado con f-string en
    `PRAGMA table_info("{table}")` y en `SELECT * FROM "{table}"`. Ahora el
    nombre del llamante solo sirve para buscar en `sqlite_master`; lo que se
    interpola es el nombre que devuelve el esquema, citado con comillas
    dobladas. Un nombre que no existe (incluido cualquier intento de
    inyeccion) se rechaza sin tocar SQL.
    """
    rows = conn.execute(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view')"
    ).fetchall()
    for row in rows:
        if row[0] == table:
            return '"' + row[0].replace('"', '""') + '"'
    raise ValueError(f"Table '{table}' not found")


@mcp.tool()
async def db_query(
    db_path: str,
    sql: str,
    params: Optional[list] = None,
    max_rows: int = 100,
) -> str:
    """Execute a SELECT query on a SQLite database in the confined data root.

    Args:
        db_path: Path to SQLite database file (under <root>/data, <root>/db,
            or TYLLUAN_DB_ROOT; kernel databases are always denied)
        sql: SQL query to execute (SELECT only for safety)
        params: Optional query parameters
        max_rows: Maximum rows to return

    Returns:
        Formatted query results as JSON table
    """
    # Security: only allow SELECT statements
    sql_stripped = sql.strip().upper()
    if not sql_stripped.startswith("SELECT"):
        return "❌ Only SELECT queries are allowed for safety"
    # Un SELECT no debe poder adjuntar otra BD ni cargar extensiones: eso
    # saldria del confinamiento de ruta por la puerta de atras.
    if re.search(r"\b(ATTACH|PRAGMA|LOAD_EXTENSION)\b", sql_stripped):
        return "🚫 BLOCKED: ATTACH/PRAGMA/load_extension are not allowed in db_query"

    if params is None:
        params = []

    try:
        with safe_db(db_path, read_only=True) as conn:
            cursor = conn.cursor()
            cursor.execute(sql, params)

            columns = [desc[0] for desc in cursor.description] if cursor.description else []
            rows = cursor.fetchmany(max_rows)

            if not columns:
                return "⚠️ Query returned no columns"

            return format_table(columns, rows, len(rows))

    except PermissionError as e:
        return f"🚫 {str(e)}"
    except Exception as e:
        return f"❌ Query failed: {str(e)}"


def format_table(columns: list, rows: list, row_count: int) -> str:
    """Format query results as readable text table."""
    if not rows:
        return "📊 0 rows returned"

    # Calculate column widths
    widths = {col: len(col) for col in columns}
    for row in rows:
        for i, val in enumerate(row):
            key = columns[i]
            val_str = str(val) if val is not None else "NULL"
            widths[key] = max(widths[key], min(len(val_str), 50))

    # Build header
    header = " | ".join(col.ljust(widths[col]) for col in columns)
    separator = "-+-".join("-" * widths[col] for col in columns)

    # Build rows
    lines = [header, separator]
    for row in rows:
        line = " | ".join(
            (str(val) if val is not None else "NULL")[:50].ljust(widths[col])
            for col, val in zip(columns, row)
        )
        lines.append(line)

    return f"📊 {row_count} rows:\n\n" + "\n".join(lines)


@mcp.tool()
async def db_list_tables(db_path: str) -> str:
    """List all tables in a SQLite database in the confined data root.

    Args:
        db_path: Path to SQLite database file

    Returns:
        List of tables with row counts
    """
    try:
        with safe_db(db_path, read_only=True) as conn:
            cursor = conn.cursor()
            cursor.execute("""
                SELECT name FROM sqlite_master
                WHERE type='table' AND name NOT LIKE 'sqlite_%'
                ORDER BY name
            """)
            tables = [row[0] for row in cursor.fetchall()]

            if not tables:
                return "📭 Database has no tables"

            # Get row counts (identificador validado contra el esquema)
            result = ["📋 Tables:"]
            for table in tables:
                cursor.execute(f"SELECT COUNT(*) FROM {_tabla_validada(conn, table)}")
                count = cursor.fetchone()[0]
                result.append(f"  • {table} ({count} rows)")

            return "\n".join(result)

    except PermissionError as e:
        return f"🚫 {str(e)}"
    except Exception as e:
        return f"❌ Failed to list tables: {str(e)}"


@mcp.tool()
async def db_schema(db_path: str, table: str) -> str:
    """Get schema for a specific table.

    Args:
        db_path: Path to SQLite database file
        table: Table name (must exist in the database schema)

    Returns:
        CREATE TABLE statement and column info
    """
    try:
        with safe_db(db_path, read_only=True) as conn:
            # El identificador se valida contra el esquema real y la consulta
            # va parametrizada: nada del llamante se interpola en el SQL.
            _tabla_validada(conn, table)
            columns = conn.execute(
                "SELECT name, type, \"notnull\", pk FROM pragma_table_info(?)",
                (table,),
            ).fetchall()

            if not columns:
                return f"❌ Table '{table}' not found"

            result = [f"📐 Schema for '{table}':\n"]
            for col in columns:
                nullable = "NULL" if not col[2] else "NOT NULL"
                pk = " PK" if col[3] else ""
                result.append(f"  • {col[0]}: {col[1]} ({nullable}){pk}")

            return "\n".join(result)

    except PermissionError as e:
        return f"🚫 {str(e)}"
    except ValueError as e:
        return f"❌ {str(e)}"
    except Exception as e:
        return f"❌ Failed to get schema: {str(e)}"


@mcp.tool()
async def db_export_csv(
    db_path: str,
    table: str,
    output_path: Optional[str] = None,
) -> str:
    """Export a table to CSV format.

    Args:
        db_path: Path to SQLite database file
        table: Table name (must exist in the database schema)
        output_path: Optional output file path (confined to the data root)

    Returns:
        CSV content or file path
    """
    try:
        destino = None
        if output_path:
            # La salida tambien se confina: antes se escribia en cualquier
            # ruta del home que pidiera el llamante.
            destino = Path(output_path).resolve()
            if destino.suffix.lower() != ".csv" or _es_bd_del_kernel(destino):
                return "🚫 BLOCKED: CSV output must be a .csv file inside the data root"
            raices = _raices_permitidas()
            if not raices or not any(destino.is_relative_to(r) for r in raices):
                return (
                    "🚫 BLOCKED: CSV output path is outside the confined data root "
                    f"({', '.join(str(r) for r in raices)})"
                )
            if veredicto_rutas_restringido():
                # MEDIO1: la salida del restringido pasa la puerta de
                # escritura sobre su raiz de datos (codigo/ocultos no).
                _raiz_datos = next(r for r in raices if destino.is_relative_to(r))
                _salida, _motivo = utils.ruta_escritura_permitida(
                    str(destino), raiz=str(_raiz_datos), permitir_exts={".csv"})
                if _motivo:
                    return f"🚫 {_motivo}"
                destino = _salida
        with safe_db(db_path, read_only=True) as conn:
            cursor = conn.cursor()
            cursor.execute(f"SELECT * FROM {_tabla_validada(conn, table)}")

            columns = [desc[0] for desc in cursor.description]
            rows = cursor.fetchall()

            output = io.StringIO()
            writer = csv.writer(output)
            writer.writerow(columns)
            writer.writerows(rows)

            csv_content = output.getvalue()

            if destino is not None:
                destino.parent.mkdir(parents=True, exist_ok=True)
                destino.write_text(csv_content, encoding="utf-8")
                return f"✅ Exported {len(rows)} rows to {destino}"
            else:
                return f"📄 CSV export ({len(rows)} rows):\n\n{csv_content[:5000]}"

    except PermissionError as e:
        return f"🚫 {str(e)}"
    except ValueError as e:
        return f"❌ {str(e)}"
    except Exception as e:
        return f"❌ Export failed: {str(e)}"


@mcp.tool()
async def db_execute_write(
    db_path: str,
    sql: str,
    params: Optional[list] = None,
) -> str:
    """Execute INSERT/UPDATE/DELETE on a SQLite database in the data root.

    Args:
        db_path: Path to SQLite database file (kernel databases denied)
        sql: SQL statement (INSERT, UPDATE, DELETE)
        params: Optional query parameters

    Returns:
        Operation result with rows affected
    """
    # Security: block dangerous operations
    sql_upper = sql.strip().upper()
    allowed = any(sql_upper.startswith(op) for op in ["INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "ALTER"])

    if not allowed:
        return "❌ Only INSERT, UPDATE, DELETE, CREATE, DROP, ALTER allowed"
    if re.search(r"\b(ATTACH|PRAGMA|LOAD_EXTENSION)\b", sql_upper):
        return "🚫 BLOCKED: ATTACH/PRAGMA/load_extension are not allowed"

    if params is None:
        params = []

    try:
        with safe_db(db_path) as conn:
            cursor = conn.cursor()
            cursor.execute(sql, params)
            conn.commit()

            affected = cursor.rowcount
            return f"✅ Operation completed. {affected} row(s) affected."

    except PermissionError as e:
        return f"🚫 {str(e)}"
    except Exception as e:
        return f"❌ Operation failed: {str(e)}"


if __name__ == "__main__":
    if _MCP_AVAILABLE:
        utils.safe_mcp_run(mcp)
    else:
        print("Database Guild: MCP not available. Install: pip install --require-hashes -r guilds/requirements-hashes.txt")
