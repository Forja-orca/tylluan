"""CIERRE-31dic 3.6b — los nombres de herramienta MCP son únicos (p03 3.6b).

Antes: 170 herramientas con 4 nombres repetidos — `web_search` en websearch.py,
deep_web_research.py y search.py; `find_files` en filesystem.py y search.py;
`analyze_file` en code_analysis.py y code_graph.py; `list_models` en comfy_ui.py
y llama_backend.py. Se conservan los de websearch, filesystem, code_analysis y
llama_backend; el resto se renombró (deep_web_search, search_files,
search_open_sources, analyze_file_dependencies, list_comfy_models).
Este test mantiene la unicidad y que cada nombre quede en su módulo.
"""
import ast
from collections import defaultdict
from pathlib import Path

RAIZ = Path(__file__).resolve().parents[2]
GREMIOS = RAIZ / "guilds"


def _nombres_herramientas():
    nombres = defaultdict(list)
    for p in sorted(GREMIOS.rglob("*.py")):
        arbol = ast.parse(p.read_text(encoding="utf-8"))
        for node in ast.walk(arbol):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    texto = ast.unparse(dec)
                    if "mcp" in texto and "tool" in texto:
                        reg = node.name
                        if isinstance(dec, ast.Call):
                            for kw in dec.keywords:
                                if kw.arg == "name" and isinstance(kw.value, ast.Constant):
                                    reg = str(kw.value.value)
                        nombres[reg].append(
                            f"{p.relative_to(RAIZ).as_posix()}:{node.lineno}"
                        )
    return nombres


def test_nombres_de_herramienta_unicos():
    nombres = _nombres_herramientas()
    dups = {k: v for k, v in nombres.items() if len(v) > 1}
    assert not dups, "nombres repetidos: " + "; ".join(
        f"{k} -> {v}" for k, v in sorted(dups.items())
    )


def test_cada_nombre_renombrado_queda_en_su_modulo():
    esperados = [
        # conservados (p03 3.6b)
        ("guilds/core/websearch.py", "web_search"),
        ("guilds/builders/plugins/filesystem.py", "find_files"),
        ("guilds/builders/plugins/code_analysis.py", "analyze_file"),
        ("guilds/core/llama_backend.py", "list_models"),
        # renombrados (un modulo puede tener varios)
        ("guilds/core/deep_web_research.py", "deep_web_search"),
        ("guilds/scholars/plugins/search.py", "search_files"),
        ("guilds/scholars/plugins/search.py", "search_open_sources"),
        ("guilds/core/code_graph.py", "analyze_file_dependencies"),
        ("guilds/core/comfy_ui.py", "list_comfy_models"),
    ]
    for archivo, nombre in esperados:
        fuente = (RAIZ / archivo).read_text(encoding="utf-8")
        assert f"def {nombre}(" in fuente, f"{archivo}: falta {nombre}"
