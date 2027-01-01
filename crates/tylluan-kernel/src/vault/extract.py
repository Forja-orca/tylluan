"""Extractor de la boveda del operador: PDF, imagen, audio y video a texto.

Lo lanza el kernel como `python -I -c <este fichero> <tipo> <ruta> <raiz> <modelos>`
y responde UNA linea JSON: {"text": "..."} o {"missing": "que falta"}.
No escribe en la memoria ni descarga nada.
"""
from __future__ import annotations

import asyncio
import json
import os
import sys
import types

MAX_CHARS = 1_000_000
MAX_PDF_PAGES = 500


def _pdf(path: str) -> dict:
    try:
        from pypdf import PdfReader
    except ImportError:
        return {"missing": "falta la libreria pypdf"}
    pages = PdfReader(path).pages
    out, size = [], 0
    for index, page in enumerate(pages):
        if index >= MAX_PDF_PAGES or size >= MAX_CHARS:
            break
        text = page.extract_text() or ""
        out.append(text)
        size += len(text)
    joined = "\n".join(out).strip()
    if not joined:
        return {"missing": "PDF sin texto (escaneado): no hay OCR de PDF"}
    return {"text": joined[:MAX_CHARS]}


def _image(path: str, root: str) -> dict:
    if not root:
        return {"missing": "falta el gremio de vision (no se encontro la instalacion)"}
    sys.path.insert(0, root)
    try:
        import guilds.core
        from guilds.core import vision
    except Exception as exc:  # dependencias del gremio ausentes
        return {"missing": f"falta el gremio de vision: {exc}"}
    # El gremio apunta cada analisis en la memoria; la boveda no debe hacerlo.
    stub = types.ModuleType("guilds.core.silva_utils")
    stub.add_node = lambda **_kwargs: None
    stub.write_edge = lambda **_kwargs: None
    sys.modules["guilds.core.silva_utils"] = stub
    guilds.core.silva_utils = stub
    answer = json.loads(asyncio.run(vision.vision_ocr(path)))
    if answer.get("status") != "ok":
        return {"missing": "falta el modelo de vision: " + answer.get("description", "")}
    return {"text": answer.get("description", "")[:MAX_CHARS]}


def _join(segments) -> str:
    out, size = [], 0
    for segment in segments:
        text = segment.strip()
        out.append(text)
        size += len(text)
        if size >= MAX_CHARS:
            break
    return "\n".join(out)[:MAX_CHARS]


def _speech(path: str, models: str) -> dict:
    """Whisper local. Solo modelos ya presentes en disco: nunca descarga."""
    faster_dir = os.path.join(models, "faster-whisper-base")
    openai_file = os.path.join(models, "whisper-base", "base.pt")
    missing = []
    try:
        from faster_whisper import WhisperModel
    except ImportError:
        missing.append("faster-whisper")
    else:
        if os.path.isfile(os.path.join(faster_dir, "model.bin")):
            model = WhisperModel(faster_dir, device="cpu", compute_type="int8",
                                 cpu_threads=4, local_files_only=True)
            segments, _info = model.transcribe(path)
            return {"text": _join(s.text for s in segments)}
        missing.append(f"el modelo en {faster_dir}")
    try:
        import whisper
    except ImportError:
        pass
    else:
        if os.path.isfile(openai_file):
            result = whisper.load_model(openai_file, device="cpu").transcribe(path, fp16=False)
            return {"text": _join([result.get("text", "")])}
    return {"missing": "sin transcripcion: falta " + ", ".join(missing or ["Whisper"])}


def extract(kind: str, path: str, root: str, models: str) -> dict:
    if kind == "pdf":
        return _pdf(path)
    if kind == "image":
        return _image(path, root)
    if kind in ("audio", "video"):
        return _speech(path, models)
    return {"missing": f"tipo sin extractor: {kind}"}


def main(argv: list[str]) -> None:
    kind, path, root, models = argv[:4]
    real_stdout = sys.stdout
    sys.stdout = sys.stderr  # las librerias no deben ensuciar la respuesta
    try:
        result = extract(kind, path, root, models)
    except Exception as exc:
        result = {"missing": f"no se pudo leer: {type(exc).__name__}: {exc}"}
    real_stdout.write(json.dumps(result) + "\n")


if __name__ == "__main__":
    main(sys.argv[1:])
