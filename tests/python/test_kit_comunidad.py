"""Oleada2-D bloque 10: kit comunidad coherente y honesto (nunca acabado)."""

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
KIT = ROOT / "kit" / "comunidad"


def test_kit_check_plantillas_ok():
    out = subprocess.run(
        [sys.executable, str(KIT / "kit_check.py"), "--json"],
        capture_output=True, text=True, check=True,
    )
    assert '"plantillas_ok": true' in out.stdout
    assert "nunca acabado" in out.stdout


def test_qemu_dry_run_no_ejecuta_y_red_solo_loopback():
    out = subprocess.run(
        ["bash", str(KIT / "qemu" / "run-qemu.sh"),
         "--dry-run", "--arch", "aarch64", "--image", "tylluan-arm64.img"],
        capture_output=True, text=True, check=True,
    )
    assert "qemu-system-aarch64" in out.stdout
    assert "127.0.0.1:47004" in out.stdout
    assert "dry-run: no se ha ejecutado nada" in out.stdout


def test_qemu_sin_imagen_no_descarga_nada():
    out = subprocess.run(
        ["bash", str(KIT / "qemu" / "run-qemu.sh"), "--dry-run"],
        capture_output=True, text=True,
    )
    assert out.returncode == 2
    assert "no descarga nada" in out.stderr


def test_licencias_declaradas_en_el_kit():
    readme = (KIT / "README.md").read_text(encoding="utf-8")
    for licencia in ("GPL-2.0", "Apache-2.0", "MIT-OR-Apache-2.0", "propietario"):
        assert licencia in readme, licencia
    assert "nunca un producto acabado" in readme
