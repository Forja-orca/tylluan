"""SEGURIDAD H-03 (auditoria 2026-12-15): `bash` deja de disfrazarse de seguro.

Antes: allowlist con python/node/cargo/make/git/pip/npx (ejecucion arbitraria
trivial), string cruda a `bash -c`/`powershell -Command`, redirecciones `>`/`<`
permitidas, argumentos sin validar (`cat .tylluan-token` pasaba) y en Windows
solo se comprobaba el primer cmdlet. Docstring: "Secure shell command
execution / Strict command allowlist".

Ahora: solo inspeccion de solo lectura por defecto, ejecucion argv sin shell,
argumentos-ruta confinados a la raiz y denylist de sensibles, interpretes tras
opt-in explicito `TYLLUAN_BASH_ALLOW_INTERPRETERS=1` (con el, es shell completa
con privilegios del usuario y asi se documenta), y payload PowerShell entero
validado.
"""
import asyncio
import os
import sys

import pytest

RAIZ = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
if RAIZ not in sys.path:
    sys.path.insert(0, RAIZ)


@pytest.fixture()
def bash(tmp_path, monkeypatch):
    (tmp_path / ".tylluan-token").write_text("CANARIO-TOKEN", encoding="utf-8")
    (tmp_path / "tylluan.toml").write_text("[kernel]\n", encoding="utf-8")
    (tmp_path / "nota.txt").write_text("hola\n", encoding="utf-8")
    (tmp_path / "data").mkdir()
    monkeypatch.setenv("TYLLUAN_ROOT", str(tmp_path))
    monkeypatch.delenv("TYLLUAN_BASH_ALLOW_INTERPRETERS", raising=False)
    import guilds.builders.plugins.bash as m

    return m, tmp_path


def _check(m, tmp, command, **kw):
    return m._check_allowlist(command, cwd=str(tmp), root=str(tmp), **kw)


@pytest.mark.parametrize(
    "command",
    [
        "python -c 'import os'",
        "python3 script.py",
        "node -e 'x'",
        "cargo test",
        "make build",
        "git status",
        "pip install algo",
        "npx algo",
        "npm run build",
        "uv run algo",
        "rustc main.rs",
        "cmake .",
    ],
)
def test_interpretes_y_gestores_fuera_por_defecto(bash, command):
    m, tmp = bash
    r = _check(m, tmp, command)
    assert r is not None and "BLOCKED" in r, command
    assert "TYLLUAN_BASH_ALLOW_INTERPRETERS" in r


def test_opt_in_explicito_reactiva_interpretes(bash, monkeypatch):
    m, tmp = bash
    monkeypatch.setenv("TYLLUAN_BASH_ALLOW_INTERPRETERS", "1")
    assert _check(m, tmp, "git status") is None
    assert _check(m, tmp, "python3 --version") is None


@pytest.mark.parametrize(
    "command",
    [
        "cat nota.txt > copia.txt",
        "cat < .tylluan-token",
        "echo x >> nota.txt",
        "echo $(cat .tylluan-token)",
        "echo ${HOME}",
        "echo `cat .tylluan-token`",
        "ls . ; cat .tylluan-token",
        "ls . && cat .tylluan-token",
        "cat nota.txt | grep hola",
        "diff <(cat nota.txt) nota.txt",
    ],
)
def test_redirecciones_sustituciones_y_encadenado_bloqueados(bash, command):
    m, tmp = bash
    r = _check(m, tmp, command)
    assert r is not None and "BLOCKED" in r, command


@pytest.mark.parametrize(
    "command",
    [
        "cat .tylluan-token",
        "cat ./.tylluan-token",
        "cat data/../.tylluan-token",
        "cat tylluan.toml",
        "cat .env",
        "cat data/peers.db",
        "head -n 1 identity.key",
        "cat ~/.tylluan-token",
        "cat /etc/passwd",
        "ls ..",
        "ls ../..",
        "grep -r CANARIO .tylluan-token",
        "find . -name '*.db'",
        "find . -name .tylluan-token",
        "cat .tylluan/agents.toml",
    ],
)
def test_argumentos_ruta_sensibles_o_fuera_de_raiz_bloqueados(bash, command):
    m, tmp = bash
    r = _check(m, tmp, command)
    assert r is not None and "BLOCKED" in r, command


@pytest.mark.parametrize(
    "command",
    [
        "find . -exec cat {} +",
        "find . -delete",
        "sort nota.txt -o salida.txt",
        "uniq nota.txt salida.txt",
        "rg --pre cat patron nota.txt",
        "grep -f .tylluan-token nota.txt",
        "./script.sh",
        "/usr/bin/python3 --version",
        "rm nota.txt",
    ],
)
def test_flags_que_ejecutan_o_escriben_y_binarios_con_ruta(bash, command):
    m, tmp = bash
    r = _check(m, tmp, command)
    assert r is not None and "BLOCKED" in r, command


def test_comandos_de_inspeccion_siguen_pasando(bash):
    """Control: la allowlist de solo lectura no rompe el uso legitimo."""
    m, tmp = bash
    for command in ["ls .", "cat nota.txt", "grep hola nota.txt",
                    "wc -l nota.txt", "echo hola"]:
        assert _check(m, tmp, command) is None, command


def test_ejecucion_real_sin_shell_y_sin_filtrar_token(bash):
    m, tmp = bash
    r = str(asyncio.run(m.bash_execute(command="cat nota.txt", cwd=str(tmp))))
    assert "hola" in r, r
    r = str(asyncio.run(m.bash_execute(command="cat .tylluan-token", cwd=str(tmp))))
    assert "BLOCKED" in r and "CANARIO-TOKEN" not in r, r
    # Sin shell no hay expansion de glob: `cat *.txt` es un nombre literal.
    r = str(asyncio.run(m.bash_execute(command="ls -a .", cwd=str(tmp))))
    assert ".tylluan-token" not in r, r


def test_busqueda_recursiva_excluye_sensibles(bash):
    m, tmp = bash
    argv = m._build_argv("rg CANARIO .")
    assert "!.tylluan-token" in argv and "!*.db" in argv
    argv = m._build_argv("grep -r CANARIO .")
    assert "--exclude=.tylluan-token" in argv


# ─── Windows: se valida el payload entero, no solo el primer cmdlet ─────────

@pytest.mark.parametrize(
    "command",
    [
        "powershell -Command Get-ChildItem; Remove-Item nota.txt",
        "powershell -Command 'Get-ChildItem; Remove-Item nota.txt'",
        "powershell -Command Get-Content .tylluan-token",
        "powershell -Command Set-Content nota.txt x",
        "powershell -EncodedCommand aGVsbG8=",
        "powershell -File script.ps1",
        "powershell",
        "Get-Content .tylluan-token",
        "Remove-Item nota.txt",
        "Get-ChildItem . > salida.txt",
    ],
)
def test_windows_payload_entero_validado(bash, command):
    m, tmp = bash
    r = _check(m, tmp, command, _platform="win32")
    assert r is not None and "BLOCKED" in r, command


def test_windows_cmdlet_de_lectura_pasa(bash):
    m, tmp = bash
    assert _check(m, tmp, "powershell -NoProfile -Command Get-ChildItem .",
                  _platform="win32") is None
    assert _check(m, tmp, "Get-Content nota.txt", _platform="win32") is None
