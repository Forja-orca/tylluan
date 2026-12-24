"""U-HARNESS-E2E-RUTAS: harness sin rutas fijas ni token literal."""
import importlib.util
import re
import sys
import types
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HARNESS = ROOT / "tests" / "e2e" / "harness.py"


def _load_harness():
    # requests puede no estar en el entorno de test: stub minimo para importar.
    sys.modules.setdefault("requests", types.ModuleType("requests"))
    spec = importlib.util.spec_from_file_location("e2e_harness", HARNESS)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def test_harness_sin_ruta_fija_ni_token_literal():
    src = HARNESS.read_text(encoding="utf-8")
    assert "ProyectoPredecesor" not in src
    assert "3033" not in src
    assert not re.search(r'TOKEN\s*=\s*"[^"]+"', src), "token literal en el harness"


def test_harness_config_desde_entorno_y_defecto_del_repo():
    harness = _load_harness()
    cfg = harness.resolve_config(
        {
            "TYLLUAN_E2E_BASE_DIR": "/tmp/repo-prueba",
            "TYLLUAN_E2E_PORT": "47199",
            "TYLLUAN_E2E_TOKEN": "token-de-prueba",
        }
    )
    assert Path(cfg["base_dir"]) == Path("/tmp/repo-prueba")
    assert cfg["port"] == 47199
    assert cfg["base_url"] == "http://127.0.0.1:47199"
    assert cfg["token"] == "token-de-prueba"
    assert Path(cfg["kernel_bin"]).parts[: len(Path("/tmp/repo-prueba").parts)] == Path("/tmp/repo-prueba").parts
    # Defecto: raiz del repo derivada del fichero, puerto no-produccion, sin token.
    default = harness.resolve_config({})
    assert Path(default["base_dir"]) == ROOT
    assert default["port"] != 47004
    assert default["token"] == ""
