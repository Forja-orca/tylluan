"""Interruptor del operador TYLLUAN_FS_ALLOW_CODE_WRITE (TAREA A, lote 59, T7659).

Por defecto (sin variable) `file_write` no escribe en `guilds/`, `crates/` ni
en ficheros ocultos (H-04). Con TYLLUAN_FS_ALLOW_CODE_WRITE=1 -- opt-in
explicito del operador, mismo patron que TYLLUAN_BASH_ALLOW_INTERPRETERS
(bash.py:119), leido en cada llamada -- se permite ese codigo y esos ocultos,
pero los sensibles (`.env*`, tokens, `*.pem`, `*.key`, id_rsa, `*.db`,
`*.sqlite*`, silva.db), binarios y directorios protegidos (`.git/`,
`.tylluan/`) SIGUEN denegados siempre: sus comprobaciones van antes que las
dos reglas que el interruptor relaja en `_motivo_escritura_denegada`.
"""
import asyncio
import os
import sys

import pytest

RAIZ = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
if RAIZ not in sys.path:
    sys.path.insert(0, RAIZ)


@pytest.fixture()
def fs(tmp_path, monkeypatch):
    """Raiz temporal que imita el repo: arbol de codigo y directorios protegidos."""
    (tmp_path / "guilds").mkdir()
    (tmp_path / "crates").mkdir()
    (tmp_path / "data").mkdir()
    (tmp_path / ".git").mkdir()
    monkeypatch.delenv("TYLLUAN_FS_ALLOW_CODE_WRITE", raising=False)
    monkeypatch.setenv("TYLLUAN_ROOT", str(tmp_path))
    import guilds.builders.plugins.filesystem as m

    return m, tmp_path


def _escribir(m, ruta, intent="overwrite save"):
    return str(
        asyncio.run(
            m.file_write(path=str(ruta), content="hola", intent=intent)
        )
    )


# ─── Sin el interruptor: codigo y ocultos denegados (defecto H-04) ──────────


@pytest.mark.parametrize(
    "rel",
    [
        "guilds/x.py",
        "crates/x.rs",
        ".oculto",
        "data/.secreto",
    ],
)
def test_sin_interruptor_deniega_codigo_y_ocultos(fs, rel):
    m, tmp = fs
    r = _escribir(m, tmp / rel)
    assert "BLOCKED" in r, f"{rel} debio denegarse sin interruptor: {r!r}"
    assert not (tmp / rel).exists(), f"{rel} fue creado pese al BLOCKED"


# ─── Con el interruptor: codigo y ocultos permitidos ────────────────────────


@pytest.mark.parametrize(
    "rel",
    [
        "guilds/x.py",
        "crates/x.rs",
        ".oculto",
        "data/.secreto",
    ],
)
def test_con_interruptor_permita_codigo_y_ocultos(fs, rel, monkeypatch):
    m, tmp = fs
    monkeypatch.setenv("TYLLUAN_FS_ALLOW_CODE_WRITE", "1")
    r = _escribir(m, tmp / rel)
    assert "Written" in r, f"{rel} debio permitirse con interruptor: {r!r}"
    assert (tmp / rel).read_text(encoding="utf-8") == "hola"


# ─── Con el interruptor: los sensibles SIGUEN denegados ─────────────────────


@pytest.mark.parametrize(
    "rel",
    [
        ".env",
        ".env.local",
        "data/silva.db",
        "data/x.db",
        "data/x.sqlite",
        "data/x.sqlite3",
        "clave.pem",
        "identity.key",
        "id_rsa",
        ".tylluan-token",
        "bin.exe",
        "tylluan.toml",
        ".git/config",
    ],
)
def test_con_interruptor_sigue_denegando_sensibles(fs, rel, monkeypatch):
    m, tmp = fs
    monkeypatch.setenv("TYLLUAN_FS_ALLOW_CODE_WRITE", "1")
    r = _escribir(m, tmp / rel)
    assert "BLOCKED" in r, f"{rel} debio seguir denegado con interruptor: {r!r}"
    assert not (tmp / rel).exists(), f"{rel} fue creado pese al BLOCKED"


# ─── El interruptor se lee en CADA llamada (sin cache) y solo vale "1" ──────


def test_interruptor_se_lee_en_cada_llamada(fs, monkeypatch):
    m, tmp = fs
    destino = tmp / "guilds" / "x.py"

    monkeypatch.delenv("TYLLUAN_FS_ALLOW_CODE_WRITE", raising=False)
    assert "BLOCKED" in _escribir(m, destino), "sin variable debe denegar"

    monkeypatch.setenv("TYLLUAN_FS_ALLOW_CODE_WRITE", "1")
    assert "Written" in _escribir(m, destino), "con =1 debe permitir (misma sesion)"

    monkeypatch.setenv("TYLLUAN_FS_ALLOW_CODE_WRITE", "0")
    assert "BLOCKED" in _escribir(m, destino), "con =0 debe volver a denegar"

    monkeypatch.delenv("TYLLUAN_FS_ALLOW_CODE_WRITE", raising=False)
    assert "BLOCKED" in _escribir(m, destino), "sin variable debe volver a denegar"
