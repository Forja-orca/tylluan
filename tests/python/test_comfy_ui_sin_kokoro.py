"""CIERRE-31dic 3.10 — Kokoro retirado de comfy_ui (p03 3.10).

El flujo de voz se quita: `_kokoro_tts_workflow`, el parametro `voice` de
`generate_short` y la mezcla `_add_audio_track` (unico uso) con
`_save_audio_outputs`. Piper no aparece en el codigo. `api_diagnosticar.rs:479-486`
usa "kokoro-tts" solo como texto de prueba (fuera de mi bloque, no toca).
"""
import ast
from pathlib import Path

RAIZ = Path(__file__).resolve().parents[2]
COMFY = RAIZ / "guilds" / "core" / "comfy_ui.py"


def test_comfy_ui_sin_kokoro():
    fuente = COMFY.read_text(encoding="utf-8")
    for veteado in ("_kokoro_tts_workflow", "_add_audio_track", "_save_audio_outputs"):
        assert veteado not in fuente, f"comfy_ui.py sigue con {veteado}"
    assert "Kokoro" not in fuente, "comfy_ui.py sigue mencionando Kokoro"


def test_generate_short_sin_parametro_voice():
    arbol = ast.parse(COMFY.read_text(encoding="utf-8"))
    for node in ast.walk(arbol):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == "generate_short":
            params = [a.arg for a in node.args.args]
            assert "voice" not in params, "generate_short sigue con parametro voice"
            return
    raise AssertionError("generate_short no encontrado")
