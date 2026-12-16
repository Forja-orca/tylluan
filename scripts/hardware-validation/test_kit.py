"""Tests simulados del kit Pi/ESP32 (D8): corren sin hardware."""
import os
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import esp32_validate  # noqa: E402


def test_esp32_simulated_protocol_all_pass():
    results = esp32_validate.run_simulated()
    assert results and all(passed for _, passed in results), results


def test_pi_validate_simulated_mode():
    script = pathlib.Path(__file__).parent / "pi_validate.sh"
    env = {**os.environ, "TYLLUAN_SIMULATE": "1", "TYLLUAN_VALIDATE_PORT": "47231"}
    proc = subprocess.run(
        ["bash", str(script)], env=env, capture_output=True, text=True, timeout=60
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "SIMULADO" in proc.stdout
    assert "PASS" in proc.stdout
