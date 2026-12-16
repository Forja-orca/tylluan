#!/usr/bin/env python3
"""Gate anti-deriva del embudo de conexion (H-07).

Falla si en las superficies que ve un usuario nuevo reaparece el transporte
SSE heredado (`/sse` como endpoint de conexion) o el puerto antiguo 3030.
La ruta canonica es Streamable HTTP en http://127.0.0.1:47004/mcp con
cabecera Authorization Bearer (token en ~/.tylluan/.tylluan-token).

Superficies vigiladas: integrations/, examples/, README.md, README.es.md,
docs/getting-started/ y docs/produccion/. Los documentos historicos quedan
fuera a proposito (CHANGELOG.md, STATUS.md, docs/internal/, ...).

Excepciones, linea a linea:
  - una linea que describe las rutas protegidas por Origin/Host en la
    seccion de seguridad del README (menciona /sse como ruta existente,
    no como forma de conectar);
  - una linea marcada con el comentario `legacy-sse-ok` (justificar al lado).

Uso: python3 scripts/check_no_legacy_sse.py [raiz-del-repo]
Salida 0 = limpio; 1 = hay deriva (lista fichero:linea).
"""

import re
import sys
from pathlib import Path

SURFACES = [
    "integrations",
    "examples",
    "README.md",
    "README.es.md",
    "docs/getting-started",
    "docs/produccion",
]
SUFFIXES = {".json", ".yaml", ".yml", ".py", ".md", ".toml", ".txt"}
LEGACY = re.compile(r"/sse\b|:3030\b|\b3030\b")


def iter_files(root: Path):
    for surface in SURFACES:
        path = root / surface
        if path.is_file():
            yield path
        elif path.is_dir():
            for child in sorted(path.rglob("*")):
                if child.is_file() and child.suffix in SUFFIXES:
                    yield child


def main() -> int:
    root = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    problems = []
    for path in iter_files(root):
        for lineno, line in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            if not LEGACY.search(line):
                continue
            if "legacy-sse-ok" in line:
                continue
            # Descripcion de seguridad (rutas protegidas), no instrucciones de conexion.
            if "Origin" in line and "/mcp" in line:
                continue
            problems.append(f"{path.relative_to(root)}:{lineno}: {line.strip()}")
    # Las integraciones, ademas, deben llevar endpoint y cabecera de token.
    integrations = root / "integrations"
    if integrations.is_dir():
        for path in sorted(integrations.iterdir()):
            if path.suffix not in {".json", ".yaml", ".yml"}:
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            if "127.0.0.1:47004/mcp" not in text:
                problems.append(f"{path.relative_to(root)}: falta el endpoint canonico http://127.0.0.1:47004/mcp")
            if "Authorization" not in text or "Bearer" not in text:
                problems.append(f"{path.relative_to(root)}: falta la cabecera Authorization: Bearer")
    if problems:
        print("check_no_legacy_sse: DERIVA DETECTADA (usa /mcp con token; puerto 47004):")
        for problem in problems:
            print(f"  {problem}")
        return 1
    print("check_no_legacy_sse: OK (sin /sse ni 3030 en superficies de usuario; integraciones con /mcp + Bearer)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
