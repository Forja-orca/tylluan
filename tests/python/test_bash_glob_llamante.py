"""RUTAS-ARREGLO2 (hallazgo 1): los globes del llamante en rg/grep anulaban
las exclusiones que inyecta `_build_argv` y filtraban .env/claves.

Medido en el base: `rg -g*.env*` (pegado) pasaba la validacion porque el
token empezaba por "-" y se saltaba el check de glob; `--iglob *.token*`,
`*.pem*` y `credentials.*` tampoco casaban ninguna muestra sensible. El
arreglo rechaza los valores sensibles para todo llamante y mantiene
`--include=*.py` / `-g *.rs` normales.
"""
import pytest

from guilds.builders.plugins import bash


@pytest.fixture()
def entorno(tmp_path):
    (tmp_path / "src").mkdir()
    (tmp_path / "src" / "main.rs").write_text("fn main() {}", encoding="utf-8")
    (tmp_path / ".env").write_text("CANARIO=1", encoding="utf-8")
    (tmp_path / "nota.txt").write_text("hola", encoding="utf-8")
    return tmp_path


@pytest.mark.parametrize(
    "command",
    [
        "rg -n CANARIO -g*.env*",      # -g pegado (el token empieza por -)
        "rg -n CANARIO --iglob *.token*",
        "rg -n CANARIO --iglob *.pem*",
        "rg -n CANARIO --iglob credentials.*",
        "rg -n CANARIO -g*.key*",
        "grep -n CANARIO --include=*.token* .",
        "grep -n CANARIO --include *.pem* .",
    ],
)
def test_glob_del_llamante_que_reincluye_sensibles_bloqueado(command, entorno):
    motivo = bash._check_allowlist(command, cwd=entorno, root=entorno)
    assert motivo is not None, f"'{command}' anulaba las exclusiones y pasaba"
    assert "BLOCKED" in motivo, motivo


@pytest.mark.parametrize(
    "command",
    [
        "rg -n main --include=*.py",
        "rg -n main -g *.rs",
        "grep -n main --include=*.rs .",
        "rg -n main --glob !*.env",
        "rg -n main -g!*.token*",
    ],
)
def test_glob_normal_del_llamante_sigue_pasando(command, entorno):
    assert bash._check_allowlist(command, cwd=entorno, root=entorno) is None, command