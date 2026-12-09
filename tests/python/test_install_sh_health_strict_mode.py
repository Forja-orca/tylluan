"""install.sh reads `readiness` from /health under `set -euo pipefail` (TL, 2026-11-19).

Real regression: a kernel published before D212 (v0.17.2, the one the Install Smoke
installs) does not emit `readiness`; `grep -o` finds no match, the pipeline returns 1 and,
under `set -e` + `pipefail`, install.sh died silently with exit code 1 (pushes 375 and 376).
The test runs the REAL assignment line from install.sh in strict mode.
"""
import pathlib
import re
import shutil
import subprocess

import pytest

INSTALL_SH = pathlib.Path(__file__).resolve().parent.parent.parent / "install.sh"
BASH = shutil.which("bash")

pytestmark = pytest.mark.skipif(BASH is None, reason="bash not available")


def _readiness_line() -> str:
    text = INSTALL_SH.read_text(encoding="utf-8")
    m = re.search(r"^[ \t]*READINESS=\$\(.*\)[ \t]*$", text, re.MULTILINE)
    assert m, "the READINESS=... assignment in install.sh was not found"
    return m.group(0).strip()


def _run(body: str) -> subprocess.CompletedProcess:
    script = (
        "set -euo pipefail\n"
        f"HEALTH_BODY='{body}'\n"
        f"{_readiness_line()}\n"
        'echo "READINESS=[$READINESS]"\n'
    )
    # U-CRLF: pass the script through stdin as bytes (`bash -s`), NOT through the
    # command line (`bash -c`). On Windows shutil.which("bash") resolves to the WSL
    # bash.exe, which mangles quoted arguments sent over the Windows command line:
    # `cut -d'"'` loses its single-character delimiter ("the delimiter must be a
    # single character"), the pipeline yields empty output and 3 of 4 tests fail
    # even though install.sh is fine (measured: install.sh on disk is LF, CR=0; the
    # script text built here is clean -- only the -c transport corrupts it). Bytes on
    # stdin arrive intact. Same pattern as test_u67_connect_instructions.py. On
    # Linux (/bin/bash) -c and -s behave identically, so nothing changes there, and
    # what these tests assert is unchanged.
    r = subprocess.run(
        [BASH, "-s"], input=script.encode("utf-8"), capture_output=True, timeout=30
    )
    return subprocess.CompletedProcess(
        r.args,
        r.returncode,
        r.stdout.decode("utf-8", "replace"),
        r.stderr.decode("utf-8", "replace"),
    )


def test_kernel_published_before_d212_does_not_kill_the_installer():
    r = _run('{"status":"ok","version":"0.17.2","commit":"cef53772"}')
    assert r.returncode == 0, (r.stdout, r.stderr)
    assert "READINESS=[]" in r.stdout


@pytest.mark.parametrize("value", ["ok", "degraded", "failed"])
def test_new_kernel_readiness_is_read(value):
    r = _run('{"status":"ok","readiness":"%s","guilds_down":[]}' % value)
    assert r.returncode == 0, (r.stdout, r.stderr)
    assert f"READINESS=[{value}]" in r.stdout


# ── U54: el ensayo debe ejecutar la puerta real de install.sh ──────────────
# install.sh define `u54_health_gate` entre los marcadores U54-GATE-BEGIN/END;
# extraemos ESE bloque del fichero real y lo ejecutamos con cuerpos de /health
# de ejemplo, igual que arriba se ejecuta la linea READINESS= real.

def _gate_block() -> str:
    text = INSTALL_SH.read_text(encoding="utf-8")
    m = re.search(r"# U54-GATE-BEGIN\n(.*?)# U54-GATE-END", text, re.DOTALL)
    assert m, "the U54-GATE block in install.sh was not found"
    return m.group(1)


def _run_gate(body: str, code: str, poll: int, max_poll: int) -> subprocess.CompletedProcess:
    # Mismo transporte que _run: bytes por stdin (bash -s), no por argv (U-CRLF).
    script = (
        "set -euo pipefail\n"
        f"{_gate_block()}\n"
        f"HEALTH_BODY='{body}'\n"
        f"HEALTH_CODE='{code}' POLL={poll} POLL_MAX={max_poll}\n"
        "u54_health_gate\n"
    )
    r = subprocess.run(
        [BASH, "-s"], input=script.encode("utf-8"), capture_output=True, timeout=30
    )
    return subprocess.CompletedProcess(
        r.args,
        r.returncode,
        r.stdout.decode("utf-8", "replace"),
        r.stderr.decode("utf-8", "replace"),
    )


def test_u54_gate_accepts_ok_immediately():
    r = _run_gate('{"status":"ok","readiness":"ok","guilds_down":[]}', "200", 1, 30)
    assert r.returncode == 0, (r.stdout, r.stderr)
    assert r.stdout.strip() == "accept"


def test_u54_gate_accepts_pre_d212_kernel_with_200():
    r = _run_gate('{"status":"ok","version":"0.17.2","commit":"cef53772"}', "200", 1, 30)
    assert r.returncode == 0, (r.stdout, r.stderr)
    assert r.stdout.strip() == "accept"


def test_u54_gate_waits_while_booting():
    r = _run_gate('{"status":"ok","readiness":"degraded","guilds_down":["vision"]}', "200", 3, 30)
    assert r.stdout.strip() == "wait"


def test_u54_gate_fails_at_the_end_when_a_declared_tool_is_down():
    # readiness=degraded con un always_on abajo al llegar al ultimo sondeo -> fail
    r = _run_gate('{"status":"ok","readiness":"degraded","guilds_down":["vision"]}', "200", 30, 30)
    assert r.returncode == 0, (r.stdout, r.stderr)
    assert r.stdout.startswith("fail"), r.stdout
    assert "vision" in r.stdout


def test_u54_gate_fails_on_readiness_failed_at_the_end():
    r = _run_gate('{"status":"ok","readiness":"failed","guilds_down":["vision","browser"]}', "200", 30, 30)
    assert r.stdout.startswith("fail"), r.stdout


def test_u54_gate_fails_when_health_never_answers_readiness():
    r = _run_gate('{"error":"x"}', "503", 30, 30)
    assert r.stdout.startswith("fail"), r.stdout
    r = _run_gate('{"error":"x"}', "503", 1, 30)
    assert r.stdout.strip() == "wait"


def test_u54_gate_accepts_degraded_without_guilds_down_at_the_end():
    # Caso borde: degraded pero guilds_down vacio (no deberia pasar en el kernel,
    # readiness_of lo impide); se acepta con aviso, como antes de U54.
    r = _run_gate('{"status":"ok","readiness":"degraded","guilds_down":[]}', "200", 30, 30)
    assert r.stdout.strip() == "accept", r.stdout
