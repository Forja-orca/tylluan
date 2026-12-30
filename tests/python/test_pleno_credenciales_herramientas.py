"""RUTAS-ARREGLO2 (hallazgo 2): el pleno leia fuera de la raiz las
credenciales de herramientas que no estaban en la lista.

Medido en el base: con sello pleno, `ruta_lectura_permitida` devolvia
PERMITIDO para `.claude/.credentials.json` y `.docker/config.json` fuera
de la raiz (`.npmrc`/`.pypirc` ya estaban por nombre). El arreglo los
anade como pares directorio/fichero denegados para todo llamante.
"""
import asyncio
import types

import pytest
from mcp.server.lowlevel.server import request_ctx
from mcp.types import RequestParams


@pytest.fixture(autouse=True)
def _pleno():
    """Sello pleno en el _meta (como el kernel para operador/local)."""
    meta = RequestParams.Meta.model_validate({"tylluan/rutas": "pleno"})
    token = request_ctx.set(types.SimpleNamespace(meta=meta))
    yield
    request_ctx.reset(token)


def _semilla(tmp_path):
    raiz = tmp_path / "proyecto"
    (raiz / "src").mkdir(parents=True)
    (raiz / "src" / "main.rs").write_text("fn main() {}", encoding="utf-8")
    (tmp_path / ".claude").mkdir()
    (tmp_path / ".claude" / ".credentials.json").write_text('{"canario":"claude"}', encoding="utf-8")
    (tmp_path / ".claude" / "settings.json").write_text('{"canario":"settings"}', encoding="utf-8")
    (tmp_path / ".docker").mkdir()
    (tmp_path / ".docker" / "config.json").write_text('{"canario":"docker"}', encoding="utf-8")
    (tmp_path / ".npmrc").write_text("//canario", encoding="utf-8")
    (tmp_path / ".pypirc").write_text("[canario]", encoding="utf-8")
    return raiz


@pytest.mark.parametrize("rel", [".claude/.credentials.json", ".docker/config.json"])
def test_pleno_no_lee_credenciales_de_herramientas(tmp_path, rel):
    from guilds.core import utils

    raiz = _semilla(tmp_path)
    _, motivo = utils.ruta_lectura_permitida(str(tmp_path / rel), raiz=str(raiz))
    assert motivo is not None, f"'{rel}' fuera de la raiz se leia al pleno"
    assert "BLOCKED" in motivo, motivo


def test_pleno_lee_lo_que_no_es_credencial(tmp_path):
    from guilds.core import utils

    raiz = _semilla(tmp_path)
    # settings.json de .claude no es credencial: el pleno sigue pudiendo
    # leer fuera de la raiz lo que no este en la lista (ALTO2).
    _, motivo = utils.ruta_lectura_permitida(
        str(tmp_path / ".claude" / "settings.json"), raiz=str(raiz))
    assert motivo is None, motivo
    # Trabajo normal dentro de la raiz.
    _, motivo = utils.ruta_lectura_permitida(
        str(raiz / "src" / "main.rs"), raiz=str(raiz))
    assert motivo is None, motivo


def test_npmrc_y_pypirc_sigue_denegado_al_pleno(tmp_path):
    from guilds.core import utils

    raiz = _semilla(tmp_path)
    for rel in (".npmrc", ".pypirc"):
        _, motivo = utils.ruta_lectura_permitida(str(tmp_path / rel), raiz=str(raiz))
        assert motivo is not None, rel


def test_file_read_del_pleno_no_devuelve_la_credencial(tmp_path):
    from guilds.builders.plugins import filesystem

    _semilla(tmp_path)
    salida = str(asyncio.run(
        filesystem.file_read(path=str(tmp_path / ".claude" / ".credentials.json"))))
    assert "BLOCKED" in salida, salida
    # El contenido no se filtra (el motivo nombra la ruta, no el contenido).
    assert "canario" not in salida, salida