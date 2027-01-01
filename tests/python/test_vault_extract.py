"""2bis.4: el extractor de la boveda (PDF, imagen, audio) sin descargar modelos."""
import importlib.util
import json
import sys
import types
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
_SPEC = importlib.util.spec_from_file_location(
    "vault_extract", ROOT / "crates/tylluan-kernel/src/vault/extract.py")
extract = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(extract)


def _pdf_with_text(path: Path, text: str) -> None:
    """PDF minimo con una pagina y una linea de texto."""
    stream = f"BT /F1 12 Tf 20 100 Td ({text}) Tj ET".encode()
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R "
        b"/Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    out, offsets = bytearray(b"%PDF-1.4\n"), []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (number, body)
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % o for o in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    path.write_bytes(bytes(out))


def test_pdf_real(tmp_path):
    pytest.importorskip("pypdf")
    pdf = tmp_path / "informe.pdf"
    _pdf_with_text(pdf, "factura de la lechuza")
    assert "factura de la lechuza" in extract.extract("pdf", str(pdf), "", "")["text"]


def test_audio_sin_modelo_no_descarga_y_avisa(tmp_path, monkeypatch):
    class Explota:
        def __init__(self, *a, **k):
            raise AssertionError("sin modelo en disco no se puede cargar (descargaria)")

    monkeypatch.setitem(sys.modules, "faster_whisper", types.SimpleNamespace(WhisperModel=Explota))
    monkeypatch.setitem(sys.modules, "whisper", types.SimpleNamespace(load_model=Explota))
    answer = extract.extract("audio", str(tmp_path / "a.wav"), "", str(tmp_path))
    assert "faster-whisper-base" in answer["missing"]


def test_audio_y_video_con_modelo(tmp_path, monkeypatch):
    model_dir = tmp_path / "faster-whisper-base"
    model_dir.mkdir()
    (model_dir / "model.bin").write_bytes(b"x")

    class Modelo:
        def __init__(self, path, **kwargs):
            assert path == str(model_dir) and kwargs["local_files_only"] is True

        def transcribe(self, path):
            return iter([types.SimpleNamespace(text=" el buho canta ")]), None

    monkeypatch.setitem(sys.modules, "faster_whisper", types.SimpleNamespace(WhisperModel=Modelo))
    for kind in ("audio", "video"):
        assert extract.extract(kind, "x", "", str(tmp_path)) == {"text": "el buho canta"}


def test_imagen_no_escribe_en_la_memoria(tmp_path, monkeypatch):
    escrito = []
    real = types.ModuleType("guilds.core.silva_utils")
    real.add_node = lambda **k: escrito.append(k)
    real.write_edge = lambda **k: escrito.append(k)
    vision = types.ModuleType("guilds.core.vision")

    async def vision_ocr(path):
        from guilds.core import silva_utils

        silva_utils.add_node(content="x")
        silva_utils.write_edge(source="x")
        return json.dumps({"status": "ok", "description": "cartel: prohibido pasar"})

    vision.vision_ocr = vision_ocr
    core = types.ModuleType("guilds.core")
    core.vision, core.silva_utils = vision, real
    guilds = types.ModuleType("guilds")
    guilds.core = core
    for name, module in [("guilds", guilds), ("guilds.core", core),
                         ("guilds.core.vision", vision), ("guilds.core.silva_utils", real)]:
        monkeypatch.setitem(sys.modules, name, module)
    monkeypatch.setattr(sys, "path", list(sys.path))
    answer = extract.extract("image", "foto.png", str(tmp_path), "")
    assert answer == {"text": "cartel: prohibido pasar"}
    assert escrito == []


def test_main_responde_una_linea_json(tmp_path, capsys):
    extract.main(["audio-desconocido", "x", "", str(tmp_path)])
    assert "missing" in json.loads(capsys.readouterr().out)
