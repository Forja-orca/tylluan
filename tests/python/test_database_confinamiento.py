"""SEGURIDAD H-05 (auditoria 2026-12-15): el guild `database` confinado.

Antes permitia el home completo y el cwd, con `startswith` sin separador:
`db_query` podia leer `data/peers.db` (tokens de federacion en claro) o
cualquier SQLite del home, y un directorio hermano con prefijo comun
(`data-evil` frente a `data`) pasaba el filtro. Ademas el nombre de tabla
iba interpolado con f-string en `PRAGMA table_info("{table}")`.

Ahora: raiz de datos del proyecto (`<TYLLUAN_ROOT>/data|db`) o config
explicita `TYLLUAN_DB_ROOT`, comparacion por componentes sobre la ruta
resuelta, denylist de BD del kernel por nombre e identificadores validados
contra el esquema real.
"""
import asyncio
import os
import sqlite3
import sys

import pytest

RAIZ = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
if RAIZ not in sys.path:
    sys.path.insert(0, RAIZ)


def _crear_bd(ruta, secreto="canario"):
    ruta.parent.mkdir(parents=True, exist_ok=True)
    ruta.unlink(missing_ok=True)
    conn = sqlite3.connect(ruta)
    conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, valor TEXT)")
    conn.execute("INSERT INTO t (valor) VALUES (?)", (secreto,))
    conn.commit()
    conn.close()
    return ruta


@pytest.fixture()
def db(tmp_path, monkeypatch):
    """Proyecto temporal: data/ con una BD propia y las del kernel."""
    monkeypatch.setenv("TYLLUAN_ROOT", str(tmp_path))
    monkeypatch.delenv("TYLLUAN_DB_ROOT", raising=False)
    _crear_bd(tmp_path / "data" / "app.db", "dato-propio")
    _crear_bd(tmp_path / "data" / "peers.db", "CANARIO-TOKEN")
    _crear_bd(tmp_path / "data" / "tylluan.db", "kernel")
    _crear_bd(tmp_path / "data" / "silva.db", "memoria")
    import guilds.builders.plugins.database as m

    return m, tmp_path


def _run(coro):
    return str(asyncio.run(coro))


def test_query_en_la_raiz_de_datos_funciona(db):
    """Control: la BD propia bajo data/ se sigue pudiendo consultar."""
    m, tmp = db
    r = _run(m.db_query(str(tmp / "data" / "app.db"), "SELECT valor FROM t"))
    assert "dato-propio" in r, r


@pytest.mark.parametrize("nombre", ["peers.db", "tylluan.db", "silva.db",
                                    "mailbox.db", "silva_copy.db", "PEERS.DB"])
def test_bd_del_kernel_denegada_aunque_este_en_data(db, nombre):
    m, tmp = db
    _crear_bd(tmp / "data" / nombre, "CANARIO-KERNEL")
    r = _run(m.db_query(str(tmp / "data" / nombre), "SELECT valor FROM t"))
    assert "🚫" in r, r
    assert "CANARIO-KERNEL" not in r and "CANARIO-TOKEN" not in r


def test_home_completo_ya_no_es_raiz(db, tmp_path, monkeypatch):
    m, tmp = db
    fuera = _crear_bd(tmp_path.parent / "home-simulado" / "otra.db", "CANARIO-HOME")
    monkeypatch.setenv("HOME", str(tmp_path.parent / "home-simulado"))
    r = _run(m.db_query(str(fuera), "SELECT valor FROM t"))
    assert "🚫" in r, r
    assert "CANARIO-HOME" not in r


def test_hermano_con_prefijo_comun_no_pasa(db):
    """El bypass del startswith: `data-evil` comparte prefijo con `data`."""
    m, tmp = db
    evil = _crear_bd(tmp / "data-evil" / "app.db", "CANARIO-HERMANO")
    r = _run(m.db_query(str(evil), "SELECT valor FROM t"))
    assert "🚫" in r, r
    assert "CANARIO-HERMANO" not in r


def test_traversal_y_symlink_fuera_de_la_raiz(db, tmp_path):
    m, tmp = db
    fuera = _crear_bd(tmp_path.parent / "fuera.db", "fuera")
    r = _run(m.db_query(str(tmp / "data" / ".." / ".." / "fuera.db"),
                        "SELECT valor FROM t"))
    assert "🚫" in r, r
    enlace = tmp / "data" / "enlace.db"
    try:
        enlace.symlink_to(fuera)
    except (OSError, NotImplementedError):
        pytest.skip("symlinks no disponibles en esta plataforma")
    r = _run(m.db_query(str(enlace), "SELECT valor FROM t"))
    assert "🚫" in r, r
    assert "fuera" not in r.split("outside")[-1] or "🚫" in r


def test_symlink_a_bd_del_kernel_denegado(db):
    m, tmp = db
    enlace = tmp / "data" / "disfraz.db"
    try:
        enlace.symlink_to(tmp / "data" / "peers.db")
    except (OSError, NotImplementedError):
        pytest.skip("symlinks no disponibles en esta plataforma")
    r = _run(m.db_query(str(enlace), "SELECT valor FROM t"))
    assert "🚫" in r, r
    assert "CANARIO-TOKEN" not in r


def test_raiz_explicita_por_config(db, tmp_path, monkeypatch):
    m, tmp = db
    otra = _crear_bd(tmp_path.parent / "datos-explicitos" / "app.db", "explicita")
    monkeypatch.setenv("TYLLUAN_DB_ROOT", str(otra.parent))
    r = _run(m.db_query(str(otra), "SELECT valor FROM t"))
    assert "explicita" in r, r
    # Con raiz explicita, la de por defecto deja de valer (config manda).
    r = _run(m.db_query(str(tmp / "data" / "app.db"), "SELECT valor FROM t"))
    assert "🚫" in r, r
    # Y la denylist del kernel sigue aplicando dentro de la raiz explicita.
    kernel = _crear_bd(otra.parent / "peers.db", "token")
    r = _run(m.db_query(str(kernel), "SELECT valor FROM t"))
    assert "🚫" in r, r


def test_schema_valida_identificador_contra_el_esquema(db):
    m, tmp = db
    ruta = str(tmp / "data" / "app.db")
    r = _run(m.db_schema(ruta, "t"))
    assert "valor" in r, r
    for inyeccion in ['t"); DROP TABLE t; --', 't" OR "1"="1', "no_existe"]:
        r = _run(m.db_schema(ruta, inyeccion))
        assert "not found" in r, (inyeccion, r)
    # La tabla sigue intacta tras los intentos.
    r = _run(m.db_query(ruta, "SELECT valor FROM t"))
    assert "dato-propio" in r, r


def test_export_valida_tabla_y_confina_salida(db, tmp_path):
    m, tmp = db
    ruta = str(tmp / "data" / "app.db")
    r = _run(m.db_export_csv(ruta, 't"; DROP TABLE t; --'))
    assert "not found" in r, r
    fuera = tmp_path.parent / "export.csv"
    r = _run(m.db_export_csv(ruta, "t", str(fuera)))
    assert "BLOCKED" in r, r
    assert not fuera.exists()
    dentro = tmp / "data" / "export.csv"
    r = _run(m.db_export_csv(ruta, "t", str(dentro)))
    assert "Exported" in r, r
    assert "dato-propio" in dentro.read_text(encoding="utf-8")


def test_escritura_en_bd_del_kernel_denegada(db):
    m, tmp = db
    r = _run(m.db_execute_write(str(tmp / "data" / "peers.db"),
                                "DELETE FROM t"))
    assert "🚫" in r, r
    conn = sqlite3.connect(tmp / "data" / "peers.db")
    assert conn.execute("SELECT valor FROM t").fetchone()[0] == "CANARIO-TOKEN"
    conn.close()


def test_query_no_puede_adjuntar_otra_bd(db):
    m, tmp = db
    r = _run(m.db_query(str(tmp / "data" / "app.db"),
                        "SELECT * FROM t; ATTACH 'peers.db' AS p"))
    assert "BLOCKED" in r, r


def test_list_tables_en_bd_del_kernel_denegado(db):
    m, tmp = db
    r = _run(m.db_list_tables(str(tmp / "data" / "silva.db")))
    assert "🚫" in r, r
