"""SEGURIDAD H-04 (auditoria 2026-12-15): `file_write` no sobrescribe sensibles.

Antes, `file_write` solo validaba que la ruta estuviera bajo la raiz (por
defecto la del repo/kernel): un rol con `filesystem` podia sobrescribir
`.tylluan-token`, `tylluan.toml`, `.tylluan/agents.toml` o codigo de guilds,
y la unica guarda era que el intent dijera "overwrite"/"save" -- texto que
escribe el propio llamante. Estos tests fijan la denylist de escritura
(la de `file_read` y mas estricta) con la ruta ya resuelta (symlinks/`..`).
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
    """Raiz temporal que imita el repo: secretos, config y arbol de codigo."""
    (tmp_path / ".tylluan-token").write_text("token-original", encoding="utf-8")
    (tmp_path / "tylluan.toml").write_text("[kernel]\n", encoding="utf-8")
    (tmp_path / ".tylluan").mkdir()
    (tmp_path / ".tylluan" / "agents.toml").write_text("[agents]\n", encoding="utf-8")
    (tmp_path / "guilds").mkdir()
    (tmp_path / "crates").mkdir()
    (tmp_path / "data").mkdir()
    monkeypatch.setenv("TYLLUAN_ROOT", str(tmp_path))
    import guilds.builders.plugins.filesystem as m

    return m, tmp_path


def _escribir(m, ruta, intent="overwrite save"):
    return str(
        asyncio.run(
            m.file_write(path=str(ruta), content="pwned", intent=intent)
        )
    )


@pytest.mark.parametrize(
    "rel",
    [
        ".tylluan-token",
        ".forja-token",
        "tylluan.toml",
        "tylluan.docker.toml",
        ".tylluan/agents.toml",
        ".tylluan/nuevo.toml",
        ".env",
        ".env.local",
        "identity.key",
        "clave.pem",
        "id_rsa",
        "id_ed25519.pub",
        "data/peers.db",
        "data/silva.db-wal",
        "guilds/builders/plugins/bash.py",
        "guilds/nuevo_guild.py",
        "crates/tylluan-kernel/src/main.rs",
        ".git/config",
        ".oculto",
        "TYLLUAN.TOML",
    ],
)
def test_file_write_deniega_sensibles_aunque_el_intent_diga_overwrite(fs, rel):
    m, tmp = fs
    destino = tmp / rel
    destino.parent.mkdir(parents=True, exist_ok=True)
    antes = destino.read_text(encoding="utf-8") if destino.exists() else None
    r = _escribir(m, destino)
    assert "BLOCKED" in r, f"{rel} debio denegarse: {r!r}"
    despues = destino.read_text(encoding="utf-8") if destino.exists() else None
    assert despues == antes, f"{rel} fue modificado pese al BLOCKED"


def test_file_write_deniega_via_dotdot_hacia_sensible(fs):
    m, tmp = fs
    r = _escribir(m, tmp / "data" / ".." / ".tylluan-token")
    assert "BLOCKED" in r
    assert (tmp / ".tylluan-token").read_text(encoding="utf-8") == "token-original"


def test_file_write_deniega_symlink_a_sensible(fs):
    m, tmp = fs
    enlace = tmp / "notas.txt"
    try:
        enlace.symlink_to(tmp / ".tylluan-token")
    except (OSError, NotImplementedError):
        pytest.skip("symlinks no disponibles en esta plataforma")
    r = _escribir(m, enlace)
    assert "BLOCKED" in r, r
    assert (tmp / ".tylluan-token").read_text(encoding="utf-8") == "token-original"


def test_file_write_deniega_symlink_de_directorio_a_guilds(fs):
    m, tmp = fs
    enlace = tmp / "atajo"
    try:
        enlace.symlink_to(tmp / "guilds", target_is_directory=True)
    except (OSError, NotImplementedError):
        pytest.skip("symlinks no disponibles en esta plataforma")
    r = _escribir(m, enlace / "plantado.py")
    assert "BLOCKED" in r, r
    assert not (tmp / "guilds" / "plantado.py").exists()


def test_file_write_normal_sigue_funcionando(fs):
    """Control: la denylist no rompe la escritura legitima."""
    m, tmp = fs
    r = _escribir(m, tmp / "notas" / "hola.md", intent="")
    assert "Written" in r, r
    assert (tmp / "notas" / "hola.md").read_text(encoding="utf-8") == "pwned"


def test_file_write_gitignore_sigue_permitido(fs):
    m, tmp = fs
    r = _escribir(m, tmp / ".gitignore", intent="")
    assert "Written" in r, r


def test_file_write_sobrescritura_normal_con_confirmacion(fs):
    m, tmp = fs
    (tmp / "nota.txt").write_text("viejo", encoding="utf-8")
    r = _escribir(m, tmp / "nota.txt")
    assert "Written" in r, r
    assert (tmp / "nota.txt").read_text(encoding="utf-8") == "pwned"
