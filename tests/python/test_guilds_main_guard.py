"""CIERRE-31dic 3.6a — todo gremio con @mcp.tool necesita el guard __main__.

El kernel lanza los gremios con `python -m` (crates/tylluan-kernel/src/registry/
guild_process.rs:1577-1579): sin el bloque `if __name__ == "__main__"` el proceso
importa el modulo y termina sin servir nada. repo_import era el unico gremio asi
(OLA1-31dic/p03.md 3.6a). Este test mantiene el invariante para todos.
"""
import ast
from pathlib import Path

RAIZ = Path(__file__).resolve().parents[2]
GREMIOS = RAIZ / "guilds"


def _declara_tools(arbol) -> bool:
    for node in ast.walk(arbol):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for dec in node.decorator_list:
                texto = ast.unparse(dec)
                if "mcp" in texto and "tool" in texto:
                    return True
    return False


def _tiene_guard_main(arbol) -> bool:
    for node in ast.walk(arbol):
        if not isinstance(node, ast.If):
            continue
        test = node.test
        if isinstance(test, ast.Compare) and len(test.ops) == 1 and isinstance(test.ops[0], ast.Eq):
            valores = set()
            for lado in [test.left, *test.comparators]:
                if isinstance(lado, ast.Name):
                    valores.add(lado.id)
                elif isinstance(lado, ast.Constant):
                    valores.add(lado.value)
            if "__name__" in valores and "__main__" in valores:
                return True
    return False


def test_todo_gremio_con_tools_tiene_guard_main():
    faltan = []
    for p in sorted(GREMIOS.rglob("*.py")):
        arbol = ast.parse(p.read_text(encoding="utf-8"))
        if _declara_tools(arbol) and not _tiene_guard_main(arbol):
            faltan.append(str(p.relative_to(RAIZ)).replace("\\", "/"))
    assert not faltan, "gremios con @mcp.tool sin guard __main__: " + ", ".join(faltan)


def test_repo_import_guard_ejecuta_safe_mcp_run():
    """El patron pedido (p03 3.6a): igual que seed_tools.py:200-202."""
    fuente = (GREMIOS / "core" / "repo_import.py").read_text(encoding="utf-8")
    assert 'if __name__ == "__main__":' in fuente
    assert "safe_mcp_run(mcp)" in fuente
