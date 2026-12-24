"""U50: the Python floor for guilds is 3.11 (decision of Jose, 2026-12-01; TL T6281).

install.sh must gate on (3, 11) and say "3.11+" everywhere, and the three READMEs
must promise 3.11 while honestly noting that CI still tests 3.12. These tests pin
that so a future edit cannot silently re-raise the floor back to 3.12 — the same
mutation pattern the lost U50-oc patch used (-ge 11 -> -ge 12 broke exactly these
pins, Deep CURA T6098).
"""
import pathlib
import re
import shutil
import subprocess

import pytest

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
INSTALL_SH = ROOT / "install.sh"
BASH = shutil.which("bash")


def _install_sh() -> str:
    return INSTALL_SH.read_text(encoding="utf-8")


def test_install_sh_floor_is_311():
    text = _install_sh()
    m = re.search(r"sys\.version_info >= \(3, (\d+)\)", text)
    assert m, "the sys.version_info floor check was not found in install.sh"
    assert m.group(1) == "11", (
        f"install.sh floors guild Python at 3.{m.group(1)}; "
        "U50 (decision of Jose) sets the floor at 3.11"
    )


def test_install_sh_has_no_stale_312_claims():
    text = _install_sh()
    # U50 v2 (12-dic): "3.12" aparece de forma legitima (candidato python3.12 y el CPython
    # portable 3.12.11 de --download-python). Lo que no puede haber es declarar 3.12 como MINIMO.
    stale = [
        pat for pat in (r"3\.12\+", r"3\.12 or newer", r"3\.12 o superior", r">= \(3, 12\)", r"Python 3\.12 (is )?required")
        if re.search(pat, text)
    ]
    assert not stale, (
        f"install.sh declares 3.12 as the floor ({stale}); U50 sets the floor at 3.11"
    )


def test_install_sh_says_311_plus():
    text = _install_sh()
    assert text.count("Python 3.11+") >= 3, (
        "expected the 'Python 3.11+' not-found / install / needed messages in install.sh"
    )


def test_readmes_promised_floor_is_311():
    en = (ROOT / "README.md").read_text(encoding="utf-8")
    es = (ROOT / "README.es.md").read_text(encoding="utf-8")
    zh = (ROOT / "README.zh.md").read_text(encoding="utf-8")
    for name, text in (("README.md", en), ("README.es.md", es), ("README.zh.md", zh)):
        assert "Python 3.12 or newer" not in text, name
        assert "Python 3.12 o posterior" not in text, name
        assert "Python 3.12 +" not in text, name
        assert "python-3.12+" not in text, name
    assert "Python 3.11 or newer" in en
    assert "Python 3.11 o posterior" in es
    assert "python-3.11+" in zh


def test_readmes_keep_the_honest_ci_note():
    # CI still tests 3.12 only; the docs must keep saying so (no overpromising).
    en = (ROOT / "README.md").read_text(encoding="utf-8")
    es = (ROOT / "README.es.md").read_text(encoding="utf-8")
    assert "CI tests 3.12" in en
    assert "CI prueba 3.12" in es


@pytest.mark.skipif(BASH is None, reason="bash not available")
def test_install_sh_syntax_ok():
    # bash -n reads the script from stdin so the test is path/platform agnostic.
    # Input goes as BYTES on purpose: subprocess text=True on Windows wraps stdin
    # in a TextIOWrapper(newline=None) that translates \n -> \r\n (os.linesep) on
    # write, and bash then chokes on the stray \r ("syntax near `in\r'"). The
    # committed blob is LF (.gitattributes: *.sh text eol=lf); we normalize to LF
    # here anyway so the check is honest on any checkout, and decode output in the
    # assertion (em dashes in install.sh make utf-8 the only safe decode).
    script_lf = _install_sh().replace("\r\n", "\n").encode("utf-8")
    r = subprocess.run([BASH, "-n"], input=script_lf, capture_output=True, timeout=30)
    assert r.returncode == 0, (
        r.stdout.decode("utf-8", "replace"),
        r.stderr.decode("utf-8", "replace"),
    )


def test_pyproject_floor_is_311_u52():
    # U52: pyproject declaraba >=3.12 contra el suelo 3.11 de U50 (install.sh,
    # PY_MIN del kernel, hashes compilados para 3.11, ruff target py311): quien
    # instalaba por pyproject en 3.11 era rechazado pese a ser el suelo oficial.
    text = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    m = re.search(r'requires-python\s*=\s*">=3\.(\d+)"', text)
    assert m, "requires-python no encontrado en pyproject.toml"
    assert m.group(1) == "11", f"pyproject suelo 3.{m.group(1)} != 3.11 (U50/U52)"
