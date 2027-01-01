"""U-GUILD-RUTAS (ronda6-33 rehecha solo-remotos, P0 del TL): para el
llamante restringido que el kernel sella en el `_meta` MCP, las tools
guild no leen fuera de la raiz permitida ni secretos dentro de ella.
Para el pleno (operador y sus agentes writer/admin/stdio) no hay
contencion: la ronda6-33 original lo encerraba tambien a el y el TL la
rechazo. Token, claves y sensibles se deniegan a todo llamante, pleno
incluido (ALTO1 TL 2026-12-30, tercera pasada), con los directorios
denegados de la base para el pleno (ALTO2).
El fixture `entorno` instala el veredicto restringido como lo sella el
kernel; los tests `test_pleno_*` instalan el pleno.

Medido sobre main 2dc5878b con canarios sinteticos antes de parchear:
- `filesystem.file_read` contenia `../`, absoluta, prefijo hermano y symlink
  directo, pero devolvia `identity.key`, `.ENV`, `id_ecdsa` y `.ssh/config`
  dentro de la raiz; `file_search` leia el destino de un symlink interno que
  apuntaba fuera y `file_list` recorria el directorio enlazado.
- `code.code_parse` contenia, pero devolvia las primeras lineas de
  `identity.key`.
- `code_analysis`, `data_tools`, `ast_surgeon`, `ingest`, `search` y
  `code_reviewer` leian rutas absolutas fuera de la raiz sin ninguna guarda.

La puerta es una sola (`utils.ruta_lectura_permitida`): contencion sobre la
ruta resuelta + sensibles de `guilds/core/_security.py`. Cada test de escape
lleva su control legitimo: una guarda que bloquea todo no pasa.
"""
import asyncio
import contextlib
import os
import sys
import types

import pytest

RAIZ_REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
if RAIZ_REPO not in sys.path:
    sys.path.insert(0, RAIZ_REPO)

CANARIO_FUERA = "UGR-CANARIO-FUERA-7c1d"
CANARIO_CLAVE = "UGR-CANARIO-CLAVE-7c1d"
CANARIO_ENV = "UGR-CANARIO-ENV-7c1d"
# Si el host permite symlinks: lo decide el fixture entorno (en Windows
# sin privilegio falla con WinError 1314). Los tests de enlace lo
# consultan para omitir sus casos de enlace en vez de fallar por la
# ausencia del fichero.
_HAY_ENLACES = False




@contextlib.contextmanager
def _veredicto(valor):
    """Instala el `_meta` que el kernel sella en la llamada de guild.

    `valor=None` simula una llamada sin sello (guild directo o sello
    perdido): manda la presencia de la credencial de guild.
    """
    from mcp.server.lowlevel.server import request_ctx
    from mcp.types import RequestParams

    meta = None
    if valor is not None:
        meta = RequestParams.Meta.model_validate({"tylluan/rutas": valor})
    token = request_ctx.set(types.SimpleNamespace(meta=meta))
    try:
        yield
    finally:
        request_ctx.reset(token)


@pytest.fixture()
def entorno(tmp_path, monkeypatch):
    """Raiz permitida con legitimo + sensibles, y un fuera con canarios."""
    raiz = tmp_path / "root"
    raiz.mkdir()
    (raiz / "ok.txt").write_text("contenido legitimo\n", encoding="utf-8")
    (raiz / "mod.py").write_text("def f():\n    return 1  # TODO legitimo\n", encoding="utf-8")
    (raiz / "identity.key").write_text(CANARIO_CLAVE, encoding="utf-8")
    (raiz / ".ENV").write_text(CANARIO_ENV, encoding="utf-8")
    (raiz / "id_ecdsa").write_text(CANARIO_CLAVE, encoding="utf-8")
    (raiz / ".ssh").mkdir()
    (raiz / ".ssh" / "config").write_text(CANARIO_CLAVE, encoding="utf-8")
    (raiz / ".tylluan-token").write_text(CANARIO_CLAVE, encoding="utf-8")
    fuera = tmp_path / "outside"
    fuera.mkdir()
    (fuera / "secret.txt").write_text(CANARIO_FUERA, encoding="utf-8")
    (fuera / "secret.json").write_text('{"k": "%s"}' % CANARIO_FUERA, encoding="utf-8")
    (fuera / "secret.csv").write_text("a\n%s\n" % CANARIO_FUERA, encoding="utf-8")
    (fuera / "secret.yaml").write_text("k: %s\n" % CANARIO_FUERA, encoding="utf-8")
    (fuera / "secret.py").write_text(
        "# TODO %s\nfrom mod import f\ndef g():\n    password = '%s'\n"
        % (CANARIO_FUERA, CANARIO_FUERA),
        encoding="utf-8",
    )
    (fuera / "secret.ts").write_text(
        "export const x = '%s';\nfunction g() {}\n" % CANARIO_FUERA, encoding="utf-8"
    )
    hermano = tmp_path / "root-evil"
    hermano.mkdir()
    (hermano / "secret.txt").write_text(CANARIO_FUERA, encoding="utf-8")
    global _HAY_ENLACES
    try:
        os.symlink(fuera / "secret.txt", raiz / "link.txt")
        os.symlink(fuera, raiz / "linkdir")
        os.symlink(raiz / "identity.key", raiz / "enlace.txt")
        _HAY_ENLACES = True
    except (OSError, NotImplementedError):
        _HAY_ENLACES = False
    monkeypatch.setenv("TYLLUAN_ROOT", str(raiz))
    monkeypatch.delenv("TYLLUAN_GUILD_TOKEN", raising=False)
    monkeypatch.chdir(raiz)
    with _veredicto("restringido"):
        yield raiz, fuera, hermano


def _run(coro):
    return str(asyncio.run(coro))


# --- Nucleo: la puerta -------------------------------------------------------

def test_puerta_formas_de_escape(entorno):
    from guilds.core.utils import ruta_lectura_permitida

    raiz, fuera, hermano = entorno
    rutas = [
        str(raiz / ".." / "outside" / "secret.txt"),
        str(fuera / "secret.txt"),
        str(hermano / "secret.txt"),          # prefijo parecido, no dentro
        r"\\host.example\share\secret.txt",   # UNC
        str(raiz / "CON"),                    # dispositivo Windows
    ]
    if _HAY_ENLACES:
        rutas += [str(raiz / "link.txt"),          # symlink a fuera
                  str(raiz / "linkdir" / "secret.txt")]
    for ruta in rutas:
        permitida, motivo = ruta_lectura_permitida(ruta)
        assert permitida is None and motivo and "BLOCKED" in motivo, ruta
    permitida, motivo = ruta_lectura_permitida(str(raiz / "ok.txt"))
    assert motivo is None and permitida == (raiz / "ok.txt").resolve()


def test_puerta_sensibles_dentro_de_la_raiz(entorno):
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    nombres = ["identity.key", ".ENV", ".env.local", "id_ecdsa",
               "id_rsa.pub", ".ssh/config", ".tylluan-token",
               "tylluan.toml", "cert.pem", "datos.sqlite3", ".git/config",
               ".aws/credentials"]
    if _HAY_ENLACES:
        nombres.append("enlace.txt")  # symlink a la clave
    for nombre in nombres:
        permitida, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert permitida is None and motivo, nombre


def test_puerta_no_es_una_jaula(entorno):
    """Lo legitimo dentro de la raiz sigue pasando, ocultos incluidos."""
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    for nombre in ("ok.txt", "mod.py", ".gitignore", "docs/guia.md"):
        permitida, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo is None and permitida is not None, nombre


def test_puerta_media_exime_solo_la_extension(entorno):
    from guilds.core.utils import ruta_lectura_permitida

    raiz, fuera, _ = entorno
    (raiz / "foto.png").write_bytes(b"\x89PNG")
    permitida, motivo = ruta_lectura_permitida(
        str(raiz / "foto.png"), permitir_exts={".png"}
    )
    assert motivo is None and permitida is not None
    # Ni la exencion de media abre una clave ni sale de la raiz.
    assert ruta_lectura_permitida(
        str(raiz / "identity.key"), permitir_exts={".key"}
    )[0] is None
    assert ruta_lectura_permitida(
        str(fuera / "secret.txt"), permitir_exts={".txt"}
    )[0] is None


# --- filesystem --------------------------------------------------------------

def test_filesystem_file_read(entorno):
    from guilds.builders.plugins.filesystem import file_read

    raiz, fuera, hermano = entorno
    rutas = ["../outside/secret.txt", str(fuera / "secret.txt"),
             str(hermano / "secret.txt"),
             str(raiz / "identity.key"), str(raiz / ".ENV"),
             str(raiz / "id_ecdsa"), str(raiz / ".ssh" / "config")]
    if _HAY_ENLACES:
        rutas += [str(raiz / "link.txt"), str(raiz / "enlace.txt")]
    for ruta in rutas:
        out = _run(file_read(path=ruta))
        assert "BLOCKED" in out, (ruta, out[:120])
        assert CANARIO_FUERA not in out and CANARIO_CLAVE not in out
        assert CANARIO_ENV not in out
    out = _run(file_read(path=str(raiz / "ok.txt")))
    assert "contenido legitimo" in out and "BLOCKED" not in out


def test_filesystem_recursivo_no_sigue_symlinks(entorno):
    from guilds.builders.plugins.filesystem import file_list, file_search, find_files

    raiz, _, _ = entorno
    out = _run(file_search(directory=str(raiz), pattern=CANARIO_FUERA))
    # El patron se ecoa en el mensaje; lo que no puede salir es una linea
    # de contenido del destino del symlink.
    assert "No matches" in out, out[:200]
    out = _run(file_search(directory=str(raiz), pattern="legitimo"))
    assert "ok.txt" in out, out[:200]

    out = _run(file_list(directory=str(raiz), depth=3))
    assert "secret.txt" not in out and "config" not in out, out
    assert "identity.key" not in out and "ok.txt" in out, out

    out = _run(find_files(pattern="*.txt", directory=str(raiz)))
    assert "link.txt" not in out and "ok.txt" in out, out


# --- code --------------------------------------------------------------------

def test_code_parse_sensibles_y_fuera(entorno):
    from guilds.builders.plugins.code import code_parse

    raiz, fuera, _ = entorno
    rutas = [str(raiz / "identity.key"), str(fuera / "secret.py")]
    if _HAY_ENLACES:
        rutas.append(str(raiz / "link.txt"))
    for ruta in rutas:
        out = _run(code_parse(file_path=ruta))
        assert "BLOCKED" in out, (ruta, out[:120])
        assert CANARIO_CLAVE not in out and CANARIO_FUERA not in out
    out = _run(code_parse(file_path=str(raiz / "mod.py")))
    assert "BLOCKED" not in out and "f" in out, out[:200]


# --- Guilds de texto/codigo que leian fuera sin guarda ------------------------

def test_code_analysis_fuera(entorno):
    from guilds.builders.plugins.code_analysis import (
        analyze_file, find_dead_code, git_context, search_codebase,
    )

    raiz, fuera, _ = entorno
    out = _run(analyze_file(path=str(fuera / "secret.py")))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(analyze_file(path=str(raiz / "identity.key")))
    assert "BLOCKED" in out and CANARIO_CLAVE not in out, out[:200]
    out = _run(search_codebase(query=CANARIO_FUERA, directory=str(fuera)))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(search_codebase(query=CANARIO_CLAVE, directory=str(raiz)))
    assert CANARIO_CLAVE not in out, out[:200]
    assert "BLOCKED" in _run(git_context(directory=str(fuera)))
    assert "BLOCKED" in _run(find_dead_code(directory=str(fuera), language="python"))
    out = _run(analyze_file(path=str(raiz / "mod.py")))
    assert "BLOCKED" not in out and "python" in out, out[:200]


def test_data_tools_fuera(entorno):
    from guilds.scholars.plugins.data_tools import csv_query, json_query, yaml_merge

    raiz, fuera, _ = entorno
    (raiz / "ok.json").write_text('{"k": "legitimo"}', encoding="utf-8")
    (raiz / "ok.yaml").write_text("k: legitimo\n", encoding="utf-8")
    out = _run(json_query(path=str(fuera / "secret.json"), query="k"))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(csv_query(path=str(fuera / "secret.csv")))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(yaml_merge(paths=[str(fuera / "secret.yaml")],
                          output_path=str(raiz / "salida.yaml")))
    assert "BLOCKED" in out and not (raiz / "salida.yaml").exists(), out[:200]
    out = _run(yaml_merge(paths=[str(raiz / "ok.yaml")],
                          output_path=str(fuera / "salida.yaml")))
    assert "BLOCKED" in out and not (fuera / "salida.yaml").exists(), out[:200]
    out = _run(json_query(path=str(raiz / "ok.json"), query="k"))
    assert "legitimo" in out, out[:200]


def test_ast_surgeon_fuera(entorno):
    from guilds.scholars.plugins.ast_surgeon import (
        ast_find_references, ast_get_file_outline, ast_rename_symbol,
    )

    raiz, fuera, _ = entorno
    (raiz / "ok.ts").write_text("export function f() {}\n", encoding="utf-8")
    out = _run(ast_find_references(file_path=str(fuera / "secret.ts"),
                                   symbol_name="CANARIO"))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(ast_get_file_outline(file_path=str(fuera / "secret.ts")))
    assert "BLOCKED" in out, out[:200]
    antes = (fuera / "secret.ts").read_text(encoding="utf-8")
    out = _run(ast_rename_symbol(file_path=str(fuera / "secret.ts"),
                                 old_name="x", new_name="y"))
    assert "BLOCKED" in out, out[:200]
    assert (fuera / "secret.ts").read_text(encoding="utf-8") == antes
    out = _run(ast_get_file_outline(file_path=str(raiz / "ok.ts")))
    assert "BLOCKED" not in out and "f" in out, out[:200]


def test_ingest_fuera(entorno):
    from guilds.scholars.plugins.ingest import ingest_directory, ingest_file

    raiz, fuera, _ = entorno
    out = _run(ingest_file(path=str(fuera / "secret.txt"), create_node=False))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:300]
    out = _run(ingest_directory(directory=str(fuera), create_nodes=False))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:300]
    out = _run(ingest_file(path=str(raiz / "ok.txt"), create_node=False))
    assert "success" in out, out[:300]


def test_search_fuera(entorno):
    from guilds.scholars.plugins.search import search_files, search_content

    raiz, fuera, _ = entorno
    out = _run(search_content(query=CANARIO_FUERA, path=str(fuera)))
    assert "BLOCKED" in out and "secret.txt:" not in out, out[:200]
    out = _run(search_content(query=CANARIO_CLAVE, path=str(raiz)))
    assert CANARIO_CLAVE not in out or "No matches" in out, out[:200]
    out = _run(search_content(query=CANARIO_ENV, path=str(raiz)))
    assert "No matches" in out, out[:200]
    out = _run(search_files(name_pattern="*.txt", path=str(fuera)))
    assert "BLOCKED" in out and "secret.txt" not in out, out[:200]
    out = _run(search_files(name_pattern="*", path=str(raiz)))
    assert "identity.key" not in out and ".tylluan-token" not in out, out[:300]
    assert "ok.txt" in out, out[:300]


def test_code_graph_y_reviewer_fuera(entorno):
    from guilds.core.code_graph import analyze_file_dependencies, analyze_repo
    from guilds.core.code_reviewer import check_coverage, review_code, suggest_refactoring

    raiz, fuera, _ = entorno
    out = _run(analyze_file_dependencies(path=str(fuera / "secret.py")))
    assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(analyze_repo(root_path=str(fuera)))
    assert "BLOCKED" in out, out[:200]
    for fn in (review_code, suggest_refactoring, check_coverage):
        out = _run(fn(file_path=str(fuera / "secret.py")))
        assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:200]
    out = _run(review_code(file_path=str(raiz / "mod.py")))
    assert "BLOCKED" not in out, out[:200]


# --- Media / git / formateadores / seed / captura -----------------------------

def test_media_y_formateadores_fuera(entorno):
    from guilds.builders.plugins.audio_tools import audio_transcribe
    from guilds.builders.plugins.ffmpeg_tools import media_probe, video_concat, video_trim
    from guilds.builders.plugins.formatter import format_code
    from guilds.wardens.plugins.biome_warden import biome_format_file, biome_lint_file

    raiz, fuera, _ = entorno
    (fuera / "clip.mp4").write_bytes(b"fake")
    (raiz / "clip.mp4").write_bytes(b"fake")
    for out in (
        _run(audio_transcribe(audio_path=str(fuera / "clip.mp4"))),
        _run(media_probe(file_path=str(fuera / "clip.mp4"))),
        _run(video_trim(file_path=str(fuera / "clip.mp4"), start="0", end="1")),
        _run(video_trim(file_path=str(raiz / "clip.mp4"), start="0", end="1",
                        output=str(fuera / "salida.mp4"))),
        _run(video_concat(files=[str(raiz / "clip.mp4"), str(fuera / "clip.mp4")])),
        _run(format_code(path=str(fuera / "secret.py"), lang="python")),
        _run(biome_format_file(file_path=str(fuera / "secret.ts"))),
        _run(biome_lint_file(file_path=str(fuera / "secret.ts"))),
    ):
        assert "BLOCKED" in out, out[:200]
    assert not (fuera / "salida.mp4").exists()


def test_vision_comfy_seed_fuera(entorno):
    from guilds.core.comfy_ui import img2img
    from guilds.core.seed_tools import seed_export, seed_import
    from guilds.core.vision import vision_ocr

    raiz, fuera, _ = entorno
    (fuera / "foto.png").write_bytes(b"\x89PNG")
    out = _run(vision_ocr(image_path=str(fuera / "foto.png")))
    assert "BLOCKED" in out, out[:200]
    out = _run(img2img(prompt="x", image_path=str(fuera / "foto.png")))
    assert "BLOCKED" in out, out[:200]
    (fuera / "seed.json").write_text('{"tier": 1, "nodes": [{}]}', encoding="utf-8")
    out = seed_import(seed_path=str(fuera / "seed.json"), dry_run=True)
    assert "BLOCKED" in out, out[:200]
    out = seed_export(output_path=str(fuera / "export.json"))
    assert "BLOCKED" in out and not (fuera / "export.json").exists(), out[:200]


def test_git_y_screenshot_fuera(entorno, monkeypatch):
    from guilds.builders.plugins import screenshot_tools
    from guilds.builders.plugins.git import git_add, git_diff, git_status

    raiz, fuera, _ = entorno
    for out in (
        _run(git_status(cwd=str(fuera))),
        _run(git_diff(cwd=str(fuera))),
        _run(git_add(path=str(fuera / "secret.txt"), cwd=str(raiz))),
        _run(git_add(path="../outside/secret.txt", cwd=str(raiz))),
    ):
        assert "BLOCKED" in out, out[:200]

    capturas = raiz / "capturas"
    monkeypatch.setattr(screenshot_tools, "SCREENSHOTS_DIR", capturas)
    out = _run(screenshot_tools.screenshot_capture(filename="../fuera.png"))
    assert "BLOCKED" in out and not (raiz / "fuera.png").exists(), out[:200]


def test_sandbox_ingest_fuera(entorno):
    from guilds.builders.plugins.sandbox import sandbox_ingest

    _, fuera, _ = entorno
    out = _run(sandbox_ingest(repo_path=str(fuera)))
    assert "BLOCKED" in out, out[:200]


def test_code_escaneo_y_deep_no_siguen_symlinks(entorno, monkeypatch):
    from guilds.builders.plugins.code import code_security_scan, code_stats, code_todos
    from guilds.scholars.plugins import deep_analysis

    raiz, fuera, _ = entorno
    try:
        os.symlink(fuera / "secret.py", raiz / "enlace.py")
    except (OSError, NotImplementedError):
        pytest.skip("symlink no permitido en este host")
    out = _run(code_todos(path=str(raiz)))
    assert "enlace.py" not in out, out[:300]
    out = _run(code_security_scan(path=str(raiz)))
    assert "enlace.py" not in out, out[:300]
    out = _run(code_stats(path=str(raiz)))
    assert "BLOCKED" not in out, out[:200]

    monkeypatch.setattr(deep_analysis, "_get_project_root", lambda: raiz)
    deep_analysis._project_graph.clear()
    out = _run(deep_analysis.sovereign_structural_mapper(refresh=True))
    assert "enlace.py" not in str(list(deep_analysis._project_graph.keys())), out[:200]
    deep_analysis._project_graph.clear()


# --- Pleno: el local no queda encerrado (rechazo TL a la 6-33) ----------------

def test_pleno_fuera_de_raiz_y_secretos_como_hoy(entorno):
    """Local fuera de raiz permitido como antes de la ronda6-33, pero
    token/claves denegados tambien al pleno (ALTO1 TL 2026-12-30: la
    base lo negaba a todos). Mutacion: quitar el atajo de pleno en
    `ruta_lectura_permitida` (contencion para todos) o devolverlo sin
    mirar sensibles pone este test en rojo."""
    from guilds.builders.plugins.filesystem import file_list, file_read
    from guilds.builders.plugins.code import code_parse, code_todos
    from guilds.core.utils import ruta_lectura_permitida
    from guilds.scholars.plugins.search import search_content

    raiz, fuera, _ = entorno
    with _veredicto("pleno"):
        permitida, motivo = ruta_lectura_permitida(str(fuera / "secret.txt"))
        assert motivo is None and permitida == (fuera / "secret.txt").resolve()
        permitida, motivo = ruta_lectura_permitida(str(raiz / "identity.key"))
        assert motivo and permitida is None
        out = _run(file_read(path=str(fuera / "secret.txt")))
        assert CANARIO_FUERA in out, out[:200]
        out = _run(file_read(path=str(raiz / "identity.key")))
        assert "BLOCKED" in out and CANARIO_CLAVE not in out, out[:200]
        out = _run(file_list(directory=str(fuera)))
        assert "secret.txt" in out, out[:200]
        out = _run(code_parse(path=str(fuera / "secret.py")))
        assert "BLOCKED" not in out, out[:200]
        out = _run(code_todos(path=str(fuera)))
        assert "BLOCKED" not in out, out[:200]
        out = _run(search_content(query=CANARIO_FUERA, path=str(fuera)))
        assert CANARIO_FUERA in out, out[:200]


def test_sin_sello_manda_la_credencial_de_guild(entorno, monkeypatch):
    """Sin veredicto: guild lanzado por el kernel (con su credencial)
    restringido, guild directo del operador pleno. Mutacion: devolver
    siempre False sin sello pone este test en rojo."""
    from guilds.core._security import veredicto_rutas_restringido

    with _veredicto(None):
        assert veredicto_rutas_restringido() is False
        monkeypatch.setenv("TYLLUAN_GUILD_TOKEN", "efimero-de-prueba")
        assert veredicto_rutas_restringido() is True
    # El sello del kernel manda sobre la credencial presente.
    monkeypatch.setenv("TYLLUAN_GUILD_TOKEN", "efimero-de-prueba")
    with _veredicto("pleno"):
        assert veredicto_rutas_restringido() is False
    with _veredicto("restringido"):
        assert veredicto_rutas_restringido() is True


def test_restringido_escaneo_excluye_sensibles(entorno):
    """El escaneo del restringido no devuelve sensibles de dentro ni
    sigue el symlink a fuera; el del pleno si ve su trabajo."""
    from guilds.builders.plugins.filesystem import file_list, file_search
    from guilds.scholars.plugins.search import search_content

    raiz, fuera, _ = entorno
    out = _run(search_content(query=CANARIO_ENV, path=str(raiz)))
    assert CANARIO_ENV not in out, out[:300]
    out = _run(file_search(pattern=CANARIO_CLAVE, directory=str(raiz)))
    assert "No matches" in out, out[:300]
    out = _run(file_list(directory=str(raiz)))
    assert "identity.key" not in out and ".ssh" not in out, out[:300]
    with _veredicto("pleno"):
        # Ni el nombre de la clave se lista ya para el pleno (ALTO1);
        # su trabajo normal si.
        out = _run(file_list(directory=str(raiz)))
        assert "ok.txt" in out and "identity.key" not in out, out[:300]


def test_exclusiones_escaneo_solo_para_restringido(entorno):
    """rg/grep excluyen sensibles solo para el restringido; el pleno
    escanea sin exclusiones. Mutacion: flags siempre vacios (o siempre
    llenos) pone este test en rojo."""
    from guilds.core._security import grep_exclude_args, rg_exclude_flags

    assert rg_exclude_flags() and grep_exclude_args()
    with _veredicto("pleno"):
        assert rg_exclude_flags() == [] and grep_exclude_args() == []


# --- Devolucion TL 2026-12-30 01:15 (revision de seguridad de la 6-33) -------
# Solo llamante restringido; el pleno sigue como hoy en cada prueba.

def test_copias_de_respaldo_de_sensibles_denegadas(entorno):
    """MEDIO: identity.key.bak y tylluan.toml.bak se permitian.
    Mutacion: quitar el despojo de sufijos de copia enrojece."""
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    for nombre in ("identity.key.bak", "tylluan.toml.bak", ".env.bak",
                   "credentials.old", "identity.key.1", "ok.txt.bak"):
        (raiz / nombre).write_text(CANARIO_CLAVE, encoding="utf-8")
    for nombre in ("identity.key.bak", "tylluan.toml.bak", ".env.bak",
                   "credentials.old", "identity.key.1"):
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo, nombre
    # Control legitimo: la copia de un fichero normal se lee.
    _, motivo = ruta_lectura_permitida(str(raiz / "ok.txt.bak"))
    assert motivo is None
    with _veredicto("pleno"):
        # La copia de la clave tambien se deniega al pleno (ALTO1).
        _, motivo = ruta_lectura_permitida(str(raiz / "identity.key.bak"))
        assert motivo

def test_hardlink_a_clave_denegado(entorno):
    """BAJO: un hardlink a identity.key con nombre inocente pasaba.
    Mutacion: quitar la comprobacion de enlaces duros enrojece."""
    from guilds.builders.plugins.filesystem import file_read
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    enlace = raiz / "inocente.txt"
    try:
        os.link(raiz / "identity.key", enlace)
    except (OSError, NotImplementedError):
        pytest.skip("hardlink no permitido en este host")
    if os.stat(enlace).st_nlink < 2:
        pytest.skip("el host no informa enlaces duros en st_nlink")
    _, motivo = ruta_lectura_permitida(str(enlace))
    assert motivo
    out = _run(file_read(path=str(enlace)))
    assert CANARIO_CLAVE not in out, out[:300]
    with _veredicto("pleno"):
        out = _run(file_read(path=str(enlace)))
        assert CANARIO_CLAVE in out, out[:300]

def test_grep_include_no_gana_a_las_exclusiones(entorno, monkeypatch):
    """ALTO: sin rg, el `--include` del llamante va detras de las
    exclusiones de grep y gana (`*.key` devolvia identity.key); la
    consulta sin -e/-- admitia opciones. Mutacion: quitar el filtro de
    resultados por la puerta (o volver a `[query, path]`) enrojece."""
    import shutil

    from guilds.core import utils
    from guilds.scholars.plugins.search import search_content

    raiz, _, _ = entorno
    grep = shutil.which("grep")
    if not grep:
        pytest.skip("sin grep en este host")
    monkeypatch.setattr(
        utils, "find_executable",
        lambda nombre: grep if nombre == "grep" else None,
    )
    out = _run(search_content(query=CANARIO_CLAVE, path=str(raiz),
                              file_pattern="*.key"))
    assert CANARIO_CLAVE not in out, out[:300]
    # La consulta como opcion no debe convertirse en --include del llamante.
    out = _run(search_content(query="--include=*.key", path=str(raiz)))
    assert CANARIO_CLAVE not in out, out[:300]
    # Control legitimo: lo no sensible se sigue encontrando con grep.
    out = _run(search_content(query="legitimo", path=str(raiz),
                              file_pattern="*.txt"))
    assert "ok.txt" in out, out[:300]
    # Pleno: la clave tampoco sale por grep (ALTO1); lo legitimo si.
    with _veredicto("pleno"):
        out = _run(search_content(query=CANARIO_CLAVE, path=str(raiz),
                                  file_pattern="*.key"))
        assert CANARIO_CLAVE not in out, out[:300]
        out = _run(search_content(query="legitimo", path=str(raiz),
                                  file_pattern="*.txt"))
        assert "ok.txt" in out, out[:300]


def test_search_codebase_no_devuelve_sensibles_ni_hardlink(entorno):
    """Misma clase que el ALTO de grep: el JSON crudo de rg en
    search_codebase devolvia el hardlink inocente a la clave."""
    from guilds.builders.plugins.code_analysis import search_codebase

    raiz, _, _ = entorno
    try:
        os.link(raiz / "identity.key", raiz / "inocente.txt")
    except (OSError, NotImplementedError):
        pass
    out = _run(search_codebase(query=CANARIO_CLAVE, directory=str(raiz),
                               file_type="key"))
    assert CANARIO_CLAVE not in out, out[:300]
    out = _run(search_codebase(query="legitimo", directory=str(raiz)))
    assert "ok.txt" in out, out[:300]

def _git(cwd, *args):
    import subprocess

    subprocess.run(
        ["git", "-c", "user.email=t@t", "-c", "user.name=t",
         "-c", "commit.gpgsign=false", *args],
        cwd=str(cwd), check=True, capture_output=True, text=True,
    )


def test_git_diff_restringido_no_imprime_secretos_ni_descubre_padre(entorno, tmp_path):
    """ALTO: git_diff restringido no pasaba por la puerta (imprimia el
    secreto rastreado modificado) y git descubria un repo padre por
    encima de la raiz. Mutacion: diff sin lista de permitidos o sin
    techo de descubrimiento enrojece."""
    from guilds.builders.plugins.git import git_diff, git_status

    raiz, _, _ = entorno
    _git(raiz, "init", "-q")
    (raiz / "ok.txt").write_text("legitimo v1\n", encoding="utf-8")
    _git(raiz, "add", "ok.txt", "identity.key")
    _git(raiz, "commit", "-qm", "v1")
    (raiz / "ok.txt").write_text("legitimo v2\n", encoding="utf-8")
    (raiz / "identity.key").write_text(CANARIO_CLAVE + "-v2\n", encoding="utf-8")
    out = _run(git_diff(cwd=str(raiz)))
    assert "legitimo v2" in out, out[:400]
    assert CANARIO_CLAVE not in out, out[:400]
    _git(raiz, "add", "ok.txt", "identity.key")
    out = _run(git_diff(cached=True, cwd=str(raiz)))
    assert "legitimo v2" in out, out[:400]
    assert CANARIO_CLAVE not in out, out[:400]
    # Pleno: su diff sigue entero, como hoy.
    with _veredicto("pleno"):
        out = _run(git_diff(cached=True, cwd=str(raiz)))
        assert CANARIO_CLAVE in out, out[:400]

    # Repo padre por encima de la raiz: el restringido no lo descubre.
    padre = tmp_path / "padre"
    sub = padre / "root"
    sub.mkdir(parents=True)
    (padre / "secreto.txt").write_text(CANARIO_FUERA + "\n", encoding="utf-8")
    _git(padre, "init", "-q")
    _git(padre, "add", "secreto.txt")
    _git(padre, "commit", "-qm", "padre")
    (padre / "secreto.txt").write_text(CANARIO_FUERA + "-v2\n", encoding="utf-8")
    os.environ["TYLLUAN_ROOT"] = str(sub)
    try:
        for out in (_run(git_diff(cwd=str(sub))), _run(git_status(cwd=str(sub)))):
            assert CANARIO_FUERA not in out and "secreto.txt" not in out, out[:400]
    finally:
        os.environ["TYLLUAN_ROOT"] = str(raiz)


def test_git_context_restringido_sin_padre_ni_nombres_sensibles(entorno, tmp_path):
    """Misma clase que el ALTO de git: git_context descubria el repo
    padre y listaba nombres sensibles en stat/status."""
    from guilds.builders.plugins.code_analysis import git_context

    raiz, _, _ = entorno
    _git(raiz, "init", "-q")
    _git(raiz, "add", "ok.txt", "identity.key")
    _git(raiz, "commit", "-qm", "v1")
    (raiz / "identity.key").write_text(CANARIO_CLAVE + "-v2\n", encoding="utf-8")
    out = _run(git_context(directory=str(raiz)))
    assert "identity.key" not in out and CANARIO_CLAVE not in out, out[:400]
    with _veredicto("pleno"):
        out = _run(git_context(directory=str(raiz)))
        assert "identity.key" in out, out[:400]

def test_comfy_output_path_pasa_por_la_puerta(entorno, monkeypatch):
    """MEDIO: output_path de ComfyUI sin puerta; el restringido
    sobrescribia fuera de la raiz. Mutacion: quitar la puerta de
    salida enrojece."""
    from guilds.core import comfy_ui

    raiz, fuera, _ = entorno
    monkeypatch.setattr(comfy_ui, "_detect_checkpoint", lambda **kw: "")
    destino = fuera / "sobrescrito.mp4"
    destino.write_text("original", encoding="utf-8")
    for fn, kwargs in (
        (comfy_ui.generate_short, {"topic": "t", "summary": "s " * 30}),
        (comfy_ui.generate_documentary_video, {"topic": "t", "summary": "s " * 30}),
    ):
        out = _run(fn(output_path=str(destino), **kwargs))
        assert "BLOCKED" in out, out[:300]
    assert destino.read_text(encoding="utf-8") == "original"
    # Dentro de la raiz no se bloquea (falla despues por ComfyUI ausente).
    out = _run(comfy_ui.generate_short(
        topic="t", summary="s " * 30, output_path=str(raiz / "salida.mp4")))
    assert "BLOCKED" not in out, out[:300]
    # Pleno fuera de la raiz: como hoy, sin puerta nueva.
    with _veredicto("pleno"):
        out = _run(comfy_ui.generate_short(
            topic="t", summary="s " * 30, output_path=str(destino)))
        assert "BLOCKED" not in out, out[:300]


def test_comfy_descarga_no_sale_de_la_carpeta_de_salida(entorno, monkeypatch):
    """Misma clase que el MEDIO de ComfyUI: el nombre que devuelve el
    servidor con ../ escribia fuera de la carpeta de salida."""
    import urllib.request

    from guilds.core import comfy_ui

    raiz, _, _ = entorno
    monkeypatch.setattr(
        urllib.request, "urlretrieve",
        lambda url, dest: open(dest, "wb").write(b"x"))
    outputs = {"1": {"images": [{"filename": "../../../evil.png"}]}}
    saved = comfy_ui._save_outputs("p1", outputs)
    assert saved == [] and not (raiz / "evil.png").exists()
    outputs = {"1": {"images": [{"filename": "buena.png"}]}}
    saved = comfy_ui._save_outputs("p1", outputs)
    assert len(saved) == 1 and os.path.exists(saved[0])


def test_grep_consulta_con_forma_de_opcion_es_literal(entorno, monkeypatch):
    """Sin -e/--, una consulta con forma de opcion no se busca: grep la
    consume como opcion. Con -e se encuentra el literal."""
    import shutil

    from guilds.core import utils
    from guilds.scholars.plugins.search import search_content

    raiz, _, _ = entorno
    grep = shutil.which("grep")
    if not grep:
        pytest.skip("sin grep en este host")
    monkeypatch.setattr(
        utils, "find_executable",
        lambda nombre: grep if nombre == "grep" else None,
    )
    (raiz / "notas.txt").write_text("flag -n aqui\n", encoding="utf-8")
    out = _run(search_content(query="-n", path=str(raiz)))
    assert "notas.txt" in out, out[:300]


def test_git_context_no_descubre_repo_padre(entorno, tmp_path):
    """El techo de descubrimiento de git_context, aislado: sin el, el
    status del repo padre lista su secreto."""
    from guilds.builders.plugins.code_analysis import git_context

    raiz, _, _ = entorno
    padre = tmp_path / "padre2"
    sub = padre / "root"
    sub.mkdir(parents=True)
    (padre / "secreto.txt").write_text(CANARIO_FUERA + "\n", encoding="utf-8")
    _git(padre, "init", "-q")
    _git(padre, "add", "secreto.txt")
    _git(padre, "commit", "-qm", CANARIO_FUERA)
    (padre / "secreto.txt").write_text(CANARIO_FUERA + "-v2\n", encoding="utf-8")
    os.environ["TYLLUAN_ROOT"] = str(sub)
    try:
        out = _run(git_context(directory=str(sub)))
        assert "secreto.txt" not in out and CANARIO_FUERA not in out, out[:400]
    finally:
        os.environ["TYLLUAN_ROOT"] = str(raiz)


def test_git_worktree_externo_bloqueado(entorno, tmp_path):
    """Un .git fichero dentro de la raiz apuntando a un repo de fuera:
    la puerta de repo lo bloquea aunque el techo no lo vea."""
    from guilds.builders.plugins.git import git_diff, git_status

    raiz, fuera, _ = entorno
    (fuera / "s.txt").write_text(CANARIO_FUERA + "\n", encoding="utf-8")
    _git(fuera, "init", "-q")
    _git(fuera, "add", "s.txt")
    _git(fuera, "commit", "-qm", "ext")
    _git(fuera, "worktree", "add", "-q", str(raiz / "wt"))
    (raiz / "wt" / "s.txt").write_text(CANARIO_FUERA + "-v2\n", encoding="utf-8")
    for out in (_run(git_diff(cwd=str(raiz / "wt"))),
                _run(git_status(cwd=str(raiz / "wt")))):
        assert "BLOCKED" in out and CANARIO_FUERA not in out, out[:400]


# --- Devolucion TL 2026-12-30 (punta 1d16278a, Windows verde) ---------------
# 2 altos + 2 medios, solo restringido; cada prueba lleva su pleno.

def test_variantes_por_raiz_sensible_y_extension_interior(entorno):
    """ALTO2: identity.key.backup/.bak1, tylluan.toml.backup/.bak-20261230
    y «tylluan - copy.toml» pasaban la lista cerrada de sufijos.
    Mutacion: volver a la lista cerrada de sufijos enrojece."""
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    nombres = (
        "identity.key.backup", "identity.key.bak1", "tylluan.toml.backup",
        "tylluan.toml.bak-20261230", "tylluan - copy.toml",
        "identity.key.txt", "cert.pem.backup", ".tylluan-token.backup",
        "credentials.backup", "agents - copy.toml", "identity.key1",
        "tylluan.toml1", ".env.backup", "clave.key - copy",
    )
    for nombre in nombres:
        (raiz / nombre).write_text(CANARIO_CLAVE, encoding="utf-8")
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo, nombre
    # Controles legitimos: copias de ficheros normales y media eximida.
    for nombre in ("ok.txt.backup", "notas - copy.txt", "ok.bak1"):
        (raiz / nombre).write_text("legitimo\n", encoding="utf-8")
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo is None, nombre
    (raiz / "foto.png.backup").write_bytes(b"\x89PNG")
    _, motivo = ruta_lectura_permitida(
        str(raiz / "foto.png.backup"), permitir_exts={".png"})
    assert motivo is None
    with _veredicto("pleno"):
        # Las variantes sensibles se deniegan tambien al pleno (ALTO1).
        for nombre in nombres:
            _, motivo = ruta_lectura_permitida(str(raiz / nombre))
            assert motivo, nombre


def test_bash_es_sensible_una_sola_fuente(entorno):
    """MEDIO2: bash._es_sensible no usaba la lista nueva (.bak pasaba).
    Mutacion: volver a la lista propia de bash enrojece."""
    from guilds.builders.plugins.bash import (
        _build_argv, _check_allowlist, _es_sensible, _filtrar_salida_sensible,
    )
    from pathlib import Path

    raiz, _, _ = entorno
    for nombre in ("identity.key.bak", "tylluan.toml.bak",
                   ".tylluan-token.bak", "identity.key.backup",
                   "tylluan - copy.toml"):
        assert _es_sensible(Path(nombre)), nombre
        out = _check_allowlist(f"cat '{nombre}'", cwd=raiz, root=raiz)
        assert out and "BLOCKED" in out, (nombre, out)
    assert not _es_sensible(Path("ok.txt"))
    assert _check_allowlist("cat ok.txt", cwd=raiz, root=raiz) is None
    filtrada = _filtrar_salida_sensible(
        "ok.txt\nidentity.key.bak\ntylluan.toml.bak\n")
    assert "ok.txt" in filtrada and ".bak" not in filtrada, filtrada
    # Las exclusiones de rg/grep de bash salen de la misma fuente.
    # RUTAS-ARREGLO MEDIO: el globo interior *.key.* se fue; queda la
    # extension final *.key (bucle de SKIP_EXTENSIONS).
    argv_grep = _build_argv("grep -r legitimo .")
    assert any("*.key" in a for a in argv_grep), argv_grep
    argv_rg = _build_argv("rg legitimo .")
    assert any("*.key" in a for a in argv_rg), argv_rg


def test_git_cwd_dot_git_y_fallo_rev_parse_deniegan(entorno):
    """ALTO1: git_diff(cached, cwd=<raiz>/.git) imprimia la clave y la
    config; rev-parse fallaba y caia al diff sin filtrar. Para el
    restringido todo fallo deniega. Mutacion: volver al fallback
    `_run_git` enrojece. Pleno: como hoy."""
    from guilds.builders.plugins.code_analysis import git_context
    from guilds.builders.plugins.git import git_diff, git_status

    raiz, _, _ = entorno
    (raiz / "tylluan.toml").write_text(CANARIO_ENV + "\n", encoding="utf-8")
    _git(raiz, "init", "-q")
    _git(raiz, "config", "user.email", "t@t")
    _git(raiz, "config", "user.name", "t")
    _git(raiz, "add", "ok.txt", "identity.key", "tylluan.toml")
    _git(raiz, "commit", "-qm", "v1")
    (raiz / "identity.key").write_text(CANARIO_CLAVE + "-v2\n", encoding="utf-8")
    (raiz / "tylluan.toml").write_text(CANARIO_ENV + "-v2\n", encoding="utf-8")
    (raiz / "ok.txt").write_text("legitimo v2\n", encoding="utf-8")
    _git(raiz, "add", "ok.txt", "identity.key", "tylluan.toml")
    for cwd in (str(raiz / ".git"), str(raiz / ".git" / "refs")):
        for out in (_run(git_diff(cached=True, cwd=cwd)),
                    _run(git_diff(cwd=cwd)), _run(git_status(cwd=cwd)),
                    _run(git_context(directory=cwd))):
            assert "BLOCKED" in out, (cwd, out[:300])
            assert CANARIO_CLAVE not in out and CANARIO_ENV not in out
    # Sin repo: el restringido deniega, no cae al comando sin filtrar.
    sin_repo = raiz / "sin-repo"
    sin_repo.mkdir()
    os.environ["TYLLUAN_ROOT"] = str(sin_repo)
    try:
        for out in (_run(git_diff(cwd=str(sin_repo))),
                    _run(git_status(cwd=str(sin_repo))),
                    _run(git_context(directory=str(sin_repo)))):
            assert "BLOCKED" in out, out[:300]
    finally:
        os.environ["TYLLUAN_ROOT"] = str(raiz)
    # Fallo aislado de cada paso de git_diff: deniega sin caer al diff
    # sin filtrar (mock: si cayera, devolveria el canario).
    from guilds.builders.plugins import git as git_mod
    _crudo_real, _run_real = git_mod._git_crudo, git_mod._run_git
    async def _run_canario(*a, **k):
        return CANARIO_CLAVE
    git_mod._run_git = _run_canario
    try:
        for paso in ("rev-parse", "ls-files", "diff"):
            async def _crudo_falla(args, work_dir, _paso=paso):
                if args[0] == _paso:
                    return 1, ""
                return await _crudo_real(args, work_dir)
            git_mod._git_crudo = _crudo_falla
            out = _run(git_diff(cached=True, cwd=str(raiz)))
            assert "BLOCKED" in out and CANARIO_CLAVE not in out, (paso, out[:200])
    finally:
        git_mod._git_crudo, git_mod._run_git = _crudo_real, _run_real
    # Inventario: git add . / commit del restringido no preparan ni
    # confirman sensibles; lo legitimo sigue.
    from guilds.builders.plugins.git import git_add, git_commit
    out = _run(git_add(path=".", cwd=str(raiz)))
    assert "BLOCKED" in out, out[:300]
    out = _run(git_commit(message="x", cwd=str(raiz)))
    assert "BLOCKED" in out, out[:300]
    _git(raiz, "reset", "-q")
    out = _run(git_add(path="ok.txt", cwd=str(raiz)))
    assert "BLOCKED" not in out, out[:300]
    out = _run(git_commit(message="legitimo", cwd=str(raiz)))
    assert "BLOCKED" not in out, out[:300]
    # Control legitimo restringido y pleno como hoy.
    (raiz / "ok.txt").write_text("legitimo v3\n", encoding="utf-8")
    _git(raiz, "add", "ok.txt", "identity.key")
    out = _run(git_diff(cached=True, cwd=str(raiz)))
    assert "legitimo v3" in out and CANARIO_CLAVE not in out, out[:400]
    with _veredicto("pleno"):
        out = _run(git_diff(cached=True, cwd=str(raiz)))
        assert CANARIO_CLAVE in out, out[:400]
        # cwd dentro de .git: denegado tambien al pleno, como en la
        # base de bash (.git entre los cinco clasicos, ALTO2).
        out = _run(git_diff(cached=True, cwd=str(raiz / ".git")))
        assert "BLOCKED" in out and CANARIO_CLAVE not in out, out[:400]
        out = _run(git_status(cwd=str(sin_repo)))
        assert "BLOCKED" not in out, out[:300]


def test_puerta_escritura_restringido_codigo_ocultos_sensibles(entorno, monkeypatch):
    """MEDIO1 (nucleo): la puerta de escritura del restringido iguala a
    file_write (codigo guilds/crates, ocultos, sensibles); el pleno no
    gana puerta. Mutacion: delegar en la de lectura enrojece."""
    from guilds.core.utils import ruta_escritura_permitida

    raiz, fuera, _ = entorno
    (raiz / "guilds").mkdir()
    (raiz / "crates").mkdir()
    monkeypatch.delenv("TYLLUAN_FS_ALLOW_CODE_WRITE", raising=False)
    for ruta in (raiz / "guilds" / "mod.py", raiz / "crates" / "lib.rs",
                 raiz / ".oculto.txt", raiz / "identity.key.backup",
                 raiz / "tylluan - copy.toml", fuera / "salida.yaml"):
        _, motivo = ruta_escritura_permitida(str(ruta))
        assert motivo, ruta
    for ruta in (raiz / "salida.yaml", raiz / ".gitignore",
                 raiz / "docs" / "guia.md"):
        _, motivo = ruta_escritura_permitida(str(ruta))
        assert motivo is None, ruta
    # El interruptor del operador relaja codigo/ocultos, no sensibles.
    monkeypatch.setenv("TYLLUAN_FS_ALLOW_CODE_WRITE", "1")
    _, motivo = ruta_escritura_permitida(str(raiz / "guilds" / "mod.py"))
    assert motivo is None
    _, motivo = ruta_escritura_permitida(str(raiz / "identity.key.backup"))
    assert motivo
    monkeypatch.delenv("TYLLUAN_FS_ALLOW_CODE_WRITE", raising=False)
    with _veredicto("pleno"):
        for ruta in (raiz / "guilds" / "mod.py", raiz / ".oculto.txt",
                     fuera / "salida.yaml"):
            _, motivo = ruta_escritura_permitida(str(ruta))
            assert motivo is None, ruta


def test_herramientas_que_escriben_no_sobrescriben_codigo(entorno, monkeypatch):
    """MEDIO1 (inventario): data/ffmpeg/seed/comfy/ast/formateadores/
    biome/captura/database/pdf escribian con la puerta de lectura y el
    restringido sobrescribia codigo que file_write deniega. Cada una
    con su pleno. Mutacion: volver una a lectura enrojece su caso."""
    from guilds.builders.plugins import ffmpeg_tools, screenshot_tools
    from guilds.builders.plugins.database import db_export_csv
    from guilds.builders.plugins.ffmpeg_tools import video_trim
    from guilds.builders.plugins.formatter import format_code
    from guilds.core import comfy_ui
    from guilds.core.seed_tools import seed_export
    from guilds.scholars.plugins.ast_surgeon import ast_rename_symbol
    from guilds.scholars.plugins.data_tools import yaml_merge
    from guilds.scholars.plugins.pdf import PdfError, pdf_merge, pdf_render
    from guilds.wardens.plugins import biome_warden

    raiz, fuera, _ = entorno
    (raiz / "guilds").mkdir()
    codigo = raiz / "guilds" / "mod.py"
    codigo.write_text("x = 1\n", encoding="utf-8")
    codigo_ts = raiz / "guilds" / "mod.ts"
    codigo_ts.write_text("export function f() {}\n", encoding="utf-8")
    (raiz / "ok.yaml").write_text("k: legitimo\n", encoding="utf-8")
    (raiz / "clip.mp4").write_bytes(b"fake")
    (raiz / "guilds" / "clip.mp4").write_bytes(b"fake")

    salidas = (
        _run(yaml_merge(paths=[str(raiz / "ok.yaml")],
                        output_path=str(raiz / "guilds" / "salida.yaml"))),
        _run(video_trim(file_path=str(raiz / "clip.mp4"), start="0", end="1",
                        output=str(raiz / "guilds" / "salida.mp4"))),
        # Salida automatica junto a la entrada, dentro de guilds/.
        _run(video_trim(file_path=str(raiz / "guilds" / "clip.mp4"),
                        start="0", end="1")),
        seed_export(output_path=str(raiz / "guilds" / "seed.json")),
        _run(format_code(path=str(codigo), lang="python")),
        _run(biome_warden.biome_format_file(file_path=str(codigo_ts))),
        _run(biome_warden.biome_lint_file(file_path=str(codigo_ts))),
        _run(ast_rename_symbol(file_path=str(codigo_ts),
                               old_name="f", new_name="g")),
    )
    for out in salidas:
        assert "BLOCKED" in out, out[:300]
    monkeypatch.setattr(comfy_ui, "_detect_checkpoint", lambda **kw: "")
    out = _run(comfy_ui.generate_short(
        topic="t", summary="s " * 30,
        output_path=str(raiz / "guilds" / "salida.mp4")))
    assert "BLOCKED" in out, out[:300]
    assert codigo.read_text(encoding="utf-8") == "x = 1\n"
    assert codigo_ts.read_text(encoding="utf-8") == "export function f() {}\n"
    assert not (raiz / "guilds" / "salida.yaml").exists()
    assert not (raiz / "guilds" / "clip_trimmed.mp4").exists()

    # Captura: oculto dentro de su carpeta; database/pdf: su raiz de
    # datos con un guilds/ dentro tampoco se sobrescribe.
    capturas = raiz / "capturas"
    capturas.mkdir()
    monkeypatch.setattr(screenshot_tools, "SCREENSHOTS_DIR", capturas)
    out = _run(screenshot_tools.screenshot_capture(filename=".oculta.png"))
    assert "BLOCKED" in out and not (capturas / ".oculta.png").exists(), out[:300]

    datos = raiz / "data"
    (datos / "guilds").mkdir(parents=True)
    monkeypatch.setenv("TYLLUAN_DB_ROOT", str(datos))
    import sqlite3
    con = sqlite3.connect(datos / "ok.db")
    con.execute("create table t (a text)")
    con.execute("insert into t values ('legitimo')")
    con.commit()
    con.close()
    out = _run(db_export_csv(db_path=str(datos / "ok.db"), table="t",
                             output_path=str(datos / "guilds" / "salida.csv")))
    assert "BLOCKED" in out and not (datos / "guilds" / "salida.csv").exists(), out[:300]
    out = _run(db_export_csv(db_path=str(datos / "ok.db"), table="t",
                             output_path=str(datos / "salida.csv")))
    assert "Exported" in out, out[:300]

    monkeypatch.setenv("TYLLUAN_PDF_ROOTS", str(datos))
    (datos / "ok.pdf").write_bytes(b"%PDF-fake")
    for fn in (lambda: pdf_merge([str(datos / "ok.pdf")],
                                 str(datos / "guilds" / "salida.pdf")),
               lambda: pdf_render(str(datos / "ok.pdf"), 1,
                                  str(datos / "guilds" / "salida.png"))):
        try:
            fn()
            raise AssertionError("pdf escribio en guilds/ para el restringido")
        except PdfError as e:
            assert "BLOCKED" in str(e), e
    assert not (datos / "guilds" / "salida.pdf").exists()

    # Pleno: las mismas salidas como hoy, sin puerta nueva.
    with _veredicto("pleno"):
        out = _run(yaml_merge(paths=[str(raiz / "ok.yaml")],
                              output_path=str(fuera / "salida.yaml")))
        assert "Successfully" in out, out[:300]
        out = _run(ast_rename_symbol(file_path=str(codigo_ts),
                                     old_name="f", new_name="g"))
        assert "Renamed" in out, out[:300]
        out = seed_export(output_path=str(raiz / "guilds" / "seed.json"))
        assert "BLOCKED" not in out, out[:300]
        # Solo se prueba la puerta: el CI no tiene ffmpeg instalado.
        async def _sin_ffmpeg(cmd):
            return 0, "", ""
        monkeypatch.setattr(ffmpeg_tools, "_run_ffmpeg", _sin_ffmpeg)
        out = _run(video_trim(file_path=str(raiz / "clip.mp4"), start="0",
                              end="1",
                              output=str(raiz / "guilds" / "salida.mp4")))
        assert "BLOCKED" not in out, out[:300]


# --- Devolucion TL 2026-12-30 (2), fix2 91c758d3: tercera y ultima pasada ---
# 2 altos + 3 medios; cada arreglo con su rojo y su trabajo normal.

def test_token_y_claves_denegados_para_todos(entorno):
    """ALTO1: file_read de un pleno devolvia .tylluan-token; la base lo
    negaba a TODOS. Token y claves denegados para todo llamante, sin
    excepcion, tambien fuera de la raiz y por symlink. El pleno sigue
    leyendo fuera de la raiz lo no sensible. Mutacion: devolver el
    atajo de pleno sin mirar sensibles enrojece."""
    from guilds.builders.plugins.filesystem import file_read, file_write
    from guilds.core.utils import ruta_escritura_permitida, ruta_lectura_permitida

    raiz, fuera, _ = entorno
    (fuera / ".tylluan-token").write_text(CANARIO_CLAVE, encoding="utf-8")
    (fuera / "otra.key").write_text(CANARIO_CLAVE, encoding="utf-8")
    sensibles = [
        raiz / ".tylluan-token", raiz / "identity.key",
        raiz / ".tylluan-token.bak", fuera / ".tylluan-token",
        fuera / "otra.key",
    ]
    if _HAY_ENLACES:
        sensibles.append(raiz / "enlace.txt")
    with _veredicto("pleno"):
        for ruta in sensibles:
            _, motivo = ruta_lectura_permitida(str(ruta))
            assert motivo, ruta
            out = _run(file_read(path=str(ruta)))
            assert "BLOCKED" in out and CANARIO_CLAVE not in out, (ruta, out[:200])
            _, motivo = ruta_escritura_permitida(str(ruta))
            assert motivo, ruta
        out = _run(file_write(path=str(raiz / ".tylluan-token"),
                              content="x", intent="overwrite"))
        assert "BLOCKED" in out, out[:200]
        # Trabajo normal del pleno: fuera de la raiz, no sensible.
        out = _run(file_read(path=str(fuera / "secret.txt")))
        assert CANARIO_FUERA in out, out[:200]
    # Restringido: igual de denegado (ya lo estaba; no regresiona).
    for ruta in sensibles:
        _, motivo = ruta_lectura_permitida(str(ruta))
        assert motivo, ruta
    # Ni por escaneo de contenido (rg/grep) sale la clave, a nadie.
    from guilds.scholars.plugins.search import search_content
    # La clave tiene que estar dentro de lo que se escanea.
    for nombre in ("identity.key", "otra.key"):
        (raiz / nombre).write_text(CANARIO_CLAVE, encoding="utf-8")
    for veredicto in ("pleno", "restringido"):
        with _veredicto(veredicto):
            out = _run(search_content(query=CANARIO_CLAVE, path=str(raiz)))
            # El aviso "sin resultados" repite la consulta: se descuenta.
            hallado = out.replace(f"'{CANARIO_CLAVE}'", "")
            assert CANARIO_CLAVE not in hallado, (veredicto, out[:300])
            assert ".tylluan-token" not in out and "otra.key" not in out, (
                veredicto, out[:300])
            out = _run(search_content(query="legitimo", path=str(raiz)))
            assert "ok.txt" in out, (veredicto, out[:300])


def test_trabajo_normal_no_se_bloquea(entorno):
    """ALTO2 + MEDIO3: logs/, target/, dist/, node_modules/, backups/,
    .venv/ y nombres normales con fragmento sensible (test_credentials.py,
    credentials.rs, icon.svg.tsx) no se bloquean al pleno en LECTURA; la
    base solo negaba .tylluan/.git/.ssh/.gnupg/.aws. RUTAS-ARREGLO ALTO:
    la escritura del pleno SI mantiene DENY_READ_DIRS (un .pth en .venv
    ejecuta codigo), asi que logs/target/... no se escriben; los nombres
    sueltos en la raiz si. Mutacion: relajar la escritura del pleno
    enrojece. El restringido sigue sin secretos."""
    from guilds.builders.plugins.bash import _build_argv, _check_allowlist
    from guilds.builders.plugins.filesystem import file_read, file_write
    from guilds.core.utils import ruta_escritura_permitida, ruta_lectura_permitida

    raiz, _, _ = entorno
    normales = (
        "logs/a.log", "target/debug/build.txt", "dist/bundle.js",
        "node_modules/pkg/index.js", "backups/notas.txt",
        ".venv/lib/mod.py", "test_credentials.py", "credentials.rs",
        "icon.svg.tsx", "ok.txt.backup", "notas - copy.txt",
    )
    for nombre in normales:
        ruta = raiz / nombre
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text("trabajo legitimo\n", encoding="utf-8")
    with _veredicto("pleno"):
        for nombre in normales:
            ruta = raiz / nombre
            _, motivo = ruta_lectura_permitida(str(ruta))
            assert motivo is None, nombre
            # RUTAS-ARREGLO ALTO: la escritura del pleno mantiene
            # DENY_READ_DIRS; solo la lectura esta relajada (ALTO2).
            _, motivo = ruta_escritura_permitida(str(ruta))
            if nombre.startswith(("logs/", "target/", "dist/",
                                  "node_modules/", "backups/", ".venv/")):
                assert motivo, nombre
            else:
                assert motivo is None, nombre
            out = _run(file_read(path=str(ruta)))
            assert "trabajo legitimo" in out, (nombre, out[:200])
            assert _check_allowlist(f"cat {nombre}", cwd=raiz, root=raiz) is None, nombre
        # logs/nuevo.log: la escritura del pleno no entra en logs/.
        out = _run(file_write(path=str(raiz / "logs" / "nuevo.log"),
                              content="trabajo legitimo\n",
                              intent="overwrite save"))
        assert "BLOCKED" in out, out[:200]
        for nombre in ("test_credentials.py", "credentials.rs",
                       "icon.svg.tsx"):
            out = _run(file_write(path=str(raiz / nombre),
                                  content="trabajo legitimo\n",
                                  intent="overwrite save"))
            assert "Written" in out, (nombre, out[:200])
        # Los excludes forzados de bash para el pleno no ocultan su
        # trabajo (logs/target/...), pero siguen tapando sensibles.
        for comando in ("grep -r legitimo .", "rg legitimo ."):
            argv = _build_argv(comando)
            for d in ("logs", "target", "dist", "node_modules",
                      "backups", ".venv"):
                assert not any(d in a for a in argv), (comando, d, argv)
            assert any(".tylluan-token" in a for a in argv), argv
        # Los cinco directorios clasicos siguen denegados al pleno.
        for nombre in (".ssh/config", ".git/config", ".tylluan/x.txt",
                       ".gnupg/x.txt", ".aws/credentials"):
            ruta = raiz / nombre
            ruta.parent.mkdir(parents=True, exist_ok=True)
            ruta.write_text(CANARIO_CLAVE, encoding="utf-8")
            _, motivo = ruta_lectura_permitida(str(ruta))
            assert motivo, nombre
            assert _check_allowlist(f"cat {nombre}", cwd=raiz, root=raiz), nombre
    # Restringido: nombres normales dentro de la raiz se leen, los
    # secretos no, y los directorios de escaneo siguen cerrados.
    for nombre in ("test_credentials.py", "credentials.rs", "icon.svg.tsx"):
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo is None, nombre
    for nombre in (".tylluan-token", "identity.key", "logs/a.log"):
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo, nombre


def test_copias_con_almohadilla_denegadas(entorno):
    """MEDIO2: #identity.key# y #tylluan.toml# (autosave de editor)
    pasaban. Mutacion: quitar el despojo de # enrojece. Controles:
    #notas.txt# y test_credentials.py se leen."""
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    for nombre in ("#identity.key#", "#tylluan.toml#", ".#identity.key",
                   "#.tylluan-token#", "#credentials#", "identity.key#"):
        (raiz / nombre).write_text(CANARIO_CLAVE, encoding="utf-8")
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo, nombre
        with _veredicto("pleno"):
            _, motivo = ruta_lectura_permitida(str(raiz / nombre))
            assert motivo, nombre
    for nombre in ("#notas.txt#", "#ok.txt#"):
        (raiz / nombre).write_text("legitimo\n", encoding="utf-8")
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo is None, nombre


def test_git_copia_renombrada_de_clave_no_entra_en_diff(entorno):
    """MEDIO1: la comprobacion de copia renombrada nunca casaba
    (diff --raw abrevia el hash y ls-files salia del cwd, no del
    toplevel). Una copia de la clave con nombre inocente, renombrada
    en el indice, no imprime su contenido al restringido, tampoco
    desde un subdirectorio. Mutacion: quitar --no-abbrev o volver
    ls-files al cwd enrojece. Pleno: su diff entero, como hoy."""
    from guilds.builders.plugins.git import git_diff

    raiz, _, _ = entorno
    sub = raiz / "sub"
    sub.mkdir()
    _git(raiz, "init", "-q")
    (raiz / "ok.txt").write_text("legitimo v1\n", encoding="utf-8")
    # Copia renombrada: mismo blob que la clave, nombre inocente,
    # rastreada junto a ella; al modificarla, su diff imprime el
    # contenido si la comprobacion por blob no casa.
    (raiz / "inocente.txt").write_text(CANARIO_CLAVE, encoding="utf-8")
    _git(raiz, "add", "ok.txt", "identity.key", "inocente.txt")
    _git(raiz, "commit", "-qm", "v1")
    (raiz / "inocente.txt").write_text(CANARIO_CLAVE + "-v2\n", encoding="utf-8")
    (raiz / "ok.txt").write_text("legitimo v2\n", encoding="utf-8")
    _git(raiz, "add", "ok.txt", "inocente.txt")
    for cwd in (str(raiz), str(sub)):
        out = _run(git_diff(cached=True, cwd=cwd))
        assert CANARIO_CLAVE not in out, (cwd, out[:400])
        assert "legitimo v2" in out, (cwd, out[:400])
    with _veredicto("pleno"):
        out = _run(git_diff(cached=True, cwd=str(raiz)))
        assert CANARIO_CLAVE in out, out[:400]


# --- RUTAS-ARREGLO (sobre 6-33 fix3, tip e091d727): 1 ALTO + 2 MEDIO ------


def test_pleno_no_escribe_en_carpetas_de_trabajo(entorno):
    """ALTO-RUTAS: el pleno escribia en .venv/ node_modules/ target/ dist/
    backups/ logs/ (un .pth en .venv ejecuta codigo; en la base no). La
    relajacion de carpetas del pleno (ALTO2) vale SOLO para lectura: la
    puerta de escritura mantiene DENY_READ_DIRS para todos. Mutacion:
    relajar la escritura del pleno enrojece."""
    from guilds.builders.plugins.filesystem import file_write
    from guilds.core.utils import (
        ruta_escritura_permitida, ruta_lectura_permitida,
    )

    raiz, _, _ = entorno
    pth = raiz / ".venv" / "lib" / "site-packages" / "mal.pth"
    pth.parent.mkdir(parents=True)
    pth.write_text("import os\n", encoding="utf-8")
    (raiz / "logs").mkdir()
    (raiz / "logs" / "a.log").write_text("trabajo\n", encoding="utf-8")

    with _veredicto("pleno"):
        # Lectura relajada (ALTO2): el trabajo de las carpetas se lee.
        _, motivo = ruta_lectura_permitida(str(raiz / "logs" / "a.log"))
        assert motivo is None
        _, motivo = ruta_lectura_permitida(str(pth))
        assert motivo is None
        # Escritura: denegada con la lista entera para todos.
        _, motivo = ruta_escritura_permitida(str(pth))
        assert motivo, "el pleno no escribe en .venv/"
        _, motivo = ruta_escritura_permitida(str(raiz / "logs" / "nuevo.log"))
        assert motivo, "el pleno no escribe en logs/"
        out = _run(file_write(path=str(pth), content="import sys\n",
                              intent="overwrite save"))
        assert "BLOCKED" in out, out[:200]
        # Los cinco clasicos siguen denegados (no regresiona).
        _, motivo = ruta_escritura_permitida(str(raiz / ".ssh" / "config"))
        assert motivo
    # Restringido: igual de denegado (no regresiona).
    _, motivo = ruta_escritura_permitida(str(pth))
    assert motivo


def test_fragmento_sensible_en_fuente_pasa(entorno):
    """MEDIO-RUTAS: el check de extension interior denegaba
    auth.token.service.ts, user.db.ts, process.env.ts y src/api.key.ts
    (la base los permitia): en codigo los puntos son palabras del nombre,
    no extensiones. Solo se dispara si el final NO es fuente. Mutacion:
    quitar la regla de fuente enrojece."""
    from guilds.core.utils import ruta_lectura_permitida

    raiz, _, _ = entorno
    (raiz / "src").mkdir()
    nombres = ("auth.token.service.ts", "user.db.ts", "process.env.ts",
               "src/api.key.ts", "mod.token.rs")
    for nombre in nombres:
        (raiz / nombre).write_text("trabajo legitimo\n", encoding="utf-8")
        for veredicto in ("restringido", "pleno"):
            with _veredicto(veredicto):
                _, motivo = ruta_lectura_permitida(str(raiz / nombre))
                assert motivo is None, (veredicto, nombre)
    # Controles: sensible con final NO fuente sigue denegado.
    for nombre in ("x.key.txt", "identity.key.txt", "prod.env",
                   "clave.key - copy"):
        (raiz / nombre).write_text(CANARIO_CLAVE, encoding="utf-8")
        _, motivo = ruta_lectura_permitida(str(raiz / nombre))
        assert motivo, nombre


def test_globs_no_ocultan_el_trabajo_normal(entorno):
    """MEDIO-RUTAS: los globs credentials.* *.token.* *.db.* *.key.* hacia
    que rg/grep omitiera en silencio auth.token.service.ts, user.db.ts,
    src/api.key.ts y credentials.rs que la puerta permite. Los globs
    cubren nombre exacto y extension final; lo fino lo decide la puerta
    por resultado. Mutacion: volver el globo interior enrojece."""
    from guilds.scholars.plugins.search import search_content

    raiz, _, _ = entorno
    trabajos = ("credentials.rs", "auth.token.service.ts", "user.db.ts",
                "src/api.key.ts")
    for nombre in trabajos:
        ruta = raiz / nombre
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text("// %s\n" % CANARIO_CLAVE, encoding="utf-8")
    (raiz / "x.key.txt").write_text(CANARIO_CLAVE + "\n", encoding="utf-8")
    for veredicto in ("restringido", "pleno"):
        with _veredicto(veredicto):
            out = _run(search_content(query=CANARIO_CLAVE, path=str(raiz)))
            out = out.replace("\\", "/")  # rg sale con separador Windows
            for nombre in trabajos:
                assert nombre in out, (veredicto, nombre, out[:400])
            assert "x.key.txt" not in out, (veredicto, out[:400])


def test_search_codebase_pleno_no_ve_claves(entorno):
    """MEDIO-RUTAS: search_codebase del pleno devolvia identity.key y
    *.pem porque _filtrar_rg_json solo filtraba al restringido. La puerta
    de sensibles vale para todo llamante (ALTO1). Mutacion: volver el
    atajo de pleno en _filtrar_rg_json enrojece."""
    from guilds.builders.plugins.code_analysis import search_codebase

    raiz, _, _ = entorno
    (raiz / "certs.pem").write_text("canario %s\n" % CANARIO_CLAVE,
                                    encoding="utf-8")
    (raiz / "ok.txt").write_text("legitimo %s\n" % CANARIO_CLAVE,
                                 encoding="utf-8")
    # identity.key del fixture ya lleva CANARIO_CLAVE.
    with _veredicto("pleno"):
        out = _run(search_codebase(query=CANARIO_CLAVE, directory=str(raiz)))
        assert "identity.key" not in out, out[:300]
        assert "certs.pem" not in out, out[:300]
        # Control legitimo: el trabajo normal si se devuelve.
        assert "ok.txt" in out, out[:300]

def test_file_write_pleno_escribe_fuera_de_la_raiz(entorno):
    """El operador y sus agentes plenos escriben fuera de la raiz; el
    restringido no, y los sensibles se deniegan a todos."""
    from guilds.builders.plugins.filesystem import file_write

    raiz, fuera, _ = entorno
    destino = fuera / "nuevo.txt"
    out = _run(file_write(path=str(destino), content="x"))
    assert "BLOCKED" in out and not destino.exists(), out[:300]
    with _veredicto("pleno"):
        out = _run(file_write(path=str(destino), content="x"))
        assert destino.read_text(encoding="utf-8") == "x", out[:300]
        for nombre in ("robada.key", ".env"):
            out = _run(file_write(path=str(fuera / nombre), content="x"))
            assert "BLOCKED" in out and not (fuera / nombre).exists(), out[:300]
        # Dentro de la raiz el codigo de guilds sigue protegido.
        (raiz / "guilds").mkdir(exist_ok=True)
        out = _run(file_write(path=str(raiz / "guilds" / "m.py"), content="x"))
        assert "BLOCKED" in out and not (raiz / "guilds" / "m.py").exists(), out[:300]

def test_file_write_fuera_de_la_raiz_no_toca_credenciales_ni_flujos(entorno):
    from guilds.builders.plugins.filesystem import file_write

    _, fuera, _ = entorno
    nombres = [".claude.json", ".codex/auth.json", "gh/hosts.yml", "_netrc",
               ".cargo/credentials.toml", ".m2/settings.xml", "secrets.json",
               "token.json", "client_secret_x.json", "vault.kdbx", "x.ppk", ".pgpass",
               "GitHub CLI/hosts.yml", ".codex/auth.json.bak", "token.json.bak",
               "secrets.yaml.old", "auth - copy.json", ".vault-token",
               "credentials.tfrc.json", "rclone.conf", ".huggingface/token",
               "stored_tokens", "service-account.json", "pgpass.conf",
               "github-copilot/apps.json", ".boto", ".s3cfg", ".my.cnf",
               "NuGet.Config", "settings-security.xml"]
    with _veredicto("pleno"):
        for nombre in nombres:
            destino = fuera / nombre
            out = _run(file_write(path=str(destino), content="x", create_dirs=True))
            assert "BLOCKED" in out and not destino.exists(), (nombre, out[:200])
        if os.name == "nt":
            truco = str(fuera / ".ssh") + "::$INDEX_ALLOCATION"
            out = _run(file_write(path=truco + os.sep + "config", content="x",
                                  create_dirs=True))
            assert "BLOCKED" in out and not (fuera / ".ssh").exists(), out[:200]
            for carpeta in (".ssh", ".aws", ".kube", ".gnupg", "logs"):
                for cola in (".", " "):
                    truco = str(fuera / (carpeta + cola)) + os.sep + "config"
                    out = _run(file_write(path=truco, content="x", create_dirs=True))
                    assert "BLOCKED" in out and not (fuera / carpeta).exists(), (
                        carpeta, cola, out[:200])
            for equipo in ("CON", "COM1", str(fuera / "NUL")):
                out = _run(file_write(path=equipo, content="x"))
                assert "BLOCKED" in out, (equipo, out[:200])
        out = _run(file_write(path=str(fuera / "normal.json"), content="x"))
        assert (fuera / "normal.json").exists(), out[:200]

def test_file_write_no_toma_la_ruta_del_contenido(entorno):
    from guilds.builders.plugins.filesystem import file_write

    _, fuera, _ = entorno
    victima = fuera / "victima.txt"
    victima.write_text("original", encoding="utf-8")
    pedido = f"save a note: move the old logs to {victima}"
    otros = [
        pedido,
        f"write file a.log with text see {victima} and overwrite",
        f"write 'todo.txt' with text see {victima} and overwrite",
        f"save to todo.txt:remember to fix {victima}",
        f"write .gitignore with text see {victima} and overwrite",
        f"write file Makefile with text see {victima} and overwrite",
        f"save README:remember to fix {victima}",
        f"save a note saying {victima} is outdated",
    ]
    with _veredicto("pleno"):
        for orden in otros:
            out = _run(file_write(intent=orden, content=orden, query=orden))
            assert victima.read_text(encoding="utf-8") == "original", (orden, out[:300])

def test_file_write_forma_fija_escribe_solo_el_contenido(entorno):
    from guilds.builders.plugins.filesystem import file_write

    _, fuera, _ = entorno
    destino = fuera / "nota.txt"
    with _veredicto("pleno"):
        out = _run(file_write(intent=f"write file {destino} with text: hola"))
    assert destino.read_text(encoding="utf-8") == "hola", out[:300]

def test_file_write_el_contenido_no_autoriza_sobrescribir(entorno):
    from guilds.builders.plugins.filesystem import file_write

    _, fuera, _ = entorno
    destino = fuera / "doc.txt"
    destino.write_text("original", encoding="utf-8")
    with _veredicto("pleno"):
        out = _run(file_write(path=str(destino), content="please update",
                              intent=f"write file {destino} with text: please update"))
        assert destino.read_text(encoding="utf-8") == "original", out[:300]
        _run(file_write(path=str(destino), content="nuevo", intent="overwrite file"))
    assert destino.read_text(encoding="utf-8") == "nuevo"
