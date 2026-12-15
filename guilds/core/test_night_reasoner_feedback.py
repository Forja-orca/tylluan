"""Regression: analyze_feedback lee silva.db desde TYLLUAN_DATA_DIR (L-007/L-019, U36-dsh).

TL T7567: el bug original usaba Path("data") relativo al cwd y abria una base vacia/ajena
-> "no such table: recall_feedback". El parche resuelve TYLLUAN_DATA_DIR -> TYLLUAN_ROOT/data
-> raiz del repo (mismo patron que pdf.py, H-HER-M-05). Este test siembra silva.db
(recall_feedback + nodes) y audit.db (guild_audit_log) en un directorio temporal, fija
TYLLUAN_DATA_DIR ahi y comprueba que analyze_feedback lee ESA base (marker unico).
Mutacion: con el Path("data") relativo original el test falla.
"""
import pathlib
import sqlite3
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2]))

from guilds.core.night_reasoner import analyze_feedback  # noqa: E402

_MARKER = "consulta_u36_marker_7e9f"


def _seed_data_dir(dir_path):
    silva = sqlite3.connect(str(dir_path / "silva.db"))
    silva.execute(
        "CREATE TABLE recall_feedback ("
        "id INTEGER PRIMARY KEY, agent_id TEXT, query_text TEXT, "
        "memory_id TEXT, useful INTEGER, accessed_at TEXT)"
    )
    silva.execute("CREATE TABLE nodes (id TEXT PRIMARY KEY, content TEXT)")
    silva.execute("INSERT INTO nodes (id, content) VALUES ('m1', 'contenido nodo U36')")
    silva.execute(
        "INSERT INTO recall_feedback (agent_id, query_text, memory_id, useful, accessed_at) "
        "VALUES ('dsh', ?, 'm1', 1, '2026-12-15T00:00:00')",
        (_MARKER,),
    )
    silva.commit()
    silva.close()

    audit = sqlite3.connect(str(dir_path / "audit.db"))
    audit.execute(
        "CREATE TABLE guild_audit_log ("
        "id INTEGER PRIMARY KEY, agent_id TEXT, guild TEXT, timestamp TEXT)"
    )
    audit.execute(
        "INSERT INTO guild_audit_log (agent_id, guild, timestamp) "
        "VALUES ('dsh', 'night_reasoner', datetime('now'))"
    )
    audit.commit()
    audit.close()


def test_analyze_feedback_lee_el_data_dir_de_tylluan_data_dir(tmp_path, monkeypatch):
    """analyze_feedback debe leer la base del directorio que senala TYLLUAN_DATA_DIR."""
    _seed_data_dir(tmp_path)
    monkeypatch.setenv("TYLLUAN_DATA_DIR", str(tmp_path))

    report = analyze_feedback(min_age_secs=0)

    # El informe refleja la fila sembrada en la base temporal (marker unico), no una
    # base vacia ni otra distinta: eso prueba que se uso TYLLUAN_DATA_DIR y no el cwd.
    assert _MARKER in report, report
    assert "Total feedback rows: 1" in report, report