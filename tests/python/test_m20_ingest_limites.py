"""Tests de los limites de ingesta de `guilds/scholars/plugins/ingest.py` (M20, T8394).

Cubren lo que el parche de metadatos (hermes) cambia y lo que pidio el TL:

1. Texto/code > 10 MiB se rechaza (MAX_FILE_SIZE intacto: 10485760).
2. Media de 11 MiB se acepta y se crea como node_type='media' (metadata-only).
3. Media > 100 MiB se rechaza (MAX_MEDIA_SIZE del parche: 104857600).

Metodo: el plugin se carga por ruta RELATIVA al repo (parents[2]), como
test_verify_release_cleanup.py. `mcp.server.fastmcp` y `guilds.core` no estan
instalados en el python del repo y pip install esta prohibido sin permiso, asi
que se inyeccionan stubs en sys.modules solo durante la carga (fixture con
restauracion). Los ficheros de prueba se crean con truncate() (sparse): el
plugin solo hace stat().st_size para el chequeo de tamano, no los lee.

Mutaciones que deben hacer FALLAR estos tests (pegadas en el INFORME):
- MAX_FILE_SIZE = 10**12  -> test 1 FALLA.
- MAX_MEDIA_SIZE = 10**12 -> test 3 FALLA.
"""

import asyncio
import importlib.util
import json
import pathlib
import sys
import types

import pytest

RAIZ = pathlib.Path(__file__).resolve().parents[2]
_RUTA = RAIZ / "guilds" / "scholars" / "plugins" / "ingest.py"

_LIMITE_TEXTO = 10 * 1024 * 1024
_LIMITE_MEDIA = 100 * 1024 * 1024


def _stubs():
    mcp_mod = types.ModuleType("mcp")
    server_mod = types.ModuleType("mcp.server")
    fastmcp_mod = types.ModuleType("mcp.server.fastmcp")

    class FastMCP:
        def __init__(self, name):
            self.name = name

        def tool(self, *a, **k):
            def deco(f):
                return f

            return deco

    fastmcp_mod.FastMCP = FastMCP
    mcp_mod.server = server_mod
    server_mod.fastmcp = fastmcp_mod

    guilds_mod = types.ModuleType("guilds")
    core_mod = types.ModuleType("guilds.core")
    utils_mod = types.ModuleType("guilds.core.utils")
    utils_mod.safe_mcp_run = lambda mcp: None
    # U-GUILD-RUTAS: la puerta real se prueba en test_u_guild_rutas; aqui el
    # stub la deja pasar para medir solo los limites de tamano (M20).
    utils_mod.ruta_lectura_permitida = (
        lambda ruta, raiz=None, permitir_exts=(): (pathlib.Path(ruta).resolve(), None)
    )
    silva_mod = types.ModuleType("guilds.core.silva_utils")
    calls = []

    def add_node(**kwargs):
        calls.append(kwargs)
        return "stub-node-%d" % len(calls)

    silva_mod.add_node = add_node
    core_mod.utils = utils_mod
    guilds_mod.core = core_mod

    return {
        "mcp": mcp_mod,
        "mcp.server": server_mod,
        "mcp.server.fastmcp": fastmcp_mod,
        "guilds": guilds_mod,
        "guilds.core": core_mod,
        "guilds.core.utils": utils_mod,
        "guilds.core.silva_utils": silva_mod,
    }, calls


@pytest.fixture()
def plugin():
    stubs, calls = _stubs()
    previos = {nombre: sys.modules.get(nombre) for nombre in stubs}
    sys.modules.update(stubs)
    try:
        spec = importlib.util.spec_from_file_location("ingest_plugin_m20", _RUTA)
        modulo = importlib.util.module_from_spec(spec)
        assert spec.loader is not None
        spec.loader.exec_module(modulo)
        yield modulo, calls
    finally:
        for nombre, anterior in previos.items():
            if anterior is None:
                sys.modules.pop(nombre, None)
            else:
                sys.modules[nombre] = anterior


def _sparse(ruta: pathlib.Path, tamano: int) -> None:
    with ruta.open("wb") as fh:
        fh.truncate(tamano)


def test_texto_mas_de_10mib_rechazado(plugin, tmp_path):
    modulo, calls = plugin
    f = tmp_path / "grande.txt"
    _sparse(f, _LIMITE_TEXTO + 1)
    resultado = json.loads(asyncio.run(modulo.ingest_file(str(f))))
    assert resultado["status"] == "error", "el limite de 10 MiB no rechazo el fichero"
    assert "File too large" in resultado["error"]
    assert str(_LIMITE_TEXTO) in resultado["error"]
    assert calls == [], "no debia crearse ningun nodo"


def test_media_11mib_aceptada_como_media(plugin, tmp_path):
    modulo, calls = plugin
    f = tmp_path / "clip.mp4"
    _sparse(f, 11 * 1024 * 1024)
    resultado = json.loads(asyncio.run(modulo.ingest_file(str(f))))
    assert resultado["status"] == "success", resultado
    assert len(calls) == 1
    assert calls[0]["node_type"] == "media"
    assert calls[0]["metadata"]["media"] is True


def test_media_mas_de_100mib_rechazada(plugin, tmp_path):
    modulo, calls = plugin
    f = tmp_path / "grande.mp4"
    _sparse(f, _LIMITE_MEDIA + 1)
    resultado = json.loads(asyncio.run(modulo.ingest_file(str(f))))
    assert resultado["status"] == "error", "el limite de 100 MiB media no rechazo el fichero"
    assert "File too large" in resultado["error"]
    assert str(_LIMITE_MEDIA) in resultado["error"]
    assert calls == [], "no debia crearse ningun nodo"
