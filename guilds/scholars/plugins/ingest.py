"""
TylluanNexus Ingest Guild — File ingestion pipeline.

Processes files and creates nodes in SilvaDB.
Supports: text, code, config, data formats. PDF requires pdfplumber (optional).
"""

import os
import sys
import json
from pathlib import Path
from typing import Optional, Dict, Any, List
from mcp.server.fastmcp import FastMCP
from guilds.core import utils
from guilds.core.silva_utils import add_node

mcp = FastMCP("tylluan-ingest")

MAX_FILE_SIZE = 10 * 1024 * 1024  # 10 MB per file (text/code)
MAX_MEDIA_SIZE = 100 * 1024 * 1024  # 100 MB for audio/video (metadata only)
MEDIA_EXTENSIONS = {".mp4", ".mov", ".webm", ".ogg", ".avi"}
ALLOWED_EXTENSIONS = {
    ".md", ".txt", ".py", ".js", ".ts", ".tsx", ".jsx",
    ".rs", ".go", ".java", ".c", ".cpp", ".h",
    ".json", ".yaml", ".yml", ".toml", ".xml",
    ".html", ".css", ".sh", ".bat", ".ps1",
    ".sql", ".csv", ".log", ".pdf",
    ".mp4", ".mov", ".webm", ".ogg", ".avi",
}
IGNORE_DIRS = {".venv", "node_modules", "target", ".git", "__pycache__", ".pytest_cache"}


def _extract_text(file_path: Path) -> tuple[str, Dict[str, Any]]:
    """Read file content and return (text, metadata)."""
    meta: Dict[str, Any] = {
        "filename": file_path.name,
        "extension": file_path.suffix.lower(),
        "size_bytes": file_path.stat().st_size,
        "parent_dir": file_path.parent.name,
    }

    ext = file_path.suffix.lower()

    # PDF — requires pdfplumber
    if ext == ".pdf":
        try:
            import pdfplumber
            with pdfplumber.open(file_path) as pdf:
                text = "\n".join(
                    page.extract_text() or "" for page in pdf.pages
                )
            meta["pages"] = len(pdf.pages)
            return text, meta
        except ImportError:
            return "[PDF: install pdfplumber for PDF support]", meta
        except Exception as e:
            return f"[PDF read error: {e}]", meta

    # All text-based formats
    for enc in ("utf-8", "latin-1"):
        try:
            content = file_path.read_text(encoding=enc)
            if enc != "utf-8":
                meta["encoding"] = enc
            return content, meta
        except UnicodeDecodeError:
            continue
        except Exception as e:
            return f"[Read error: {e}]", meta

    return "[Binary file — could not decode]", meta


def _is_allowed(file_path: Path) -> bool:
    return file_path.suffix.lower() in ALLOWED_EXTENSIONS


def _is_media(file_path: Path) -> bool:
    return file_path.suffix.lower() in MEDIA_EXTENSIONS


def _extract_media_meta(file_path: Path) -> tuple[str, Dict[str, Any]]:
    """Metadata-only node for audio/video: no transcode, no transcript."""
    size = file_path.stat().st_size
    meta: Dict[str, Any] = {
        "filename": file_path.name,
        "extension": file_path.suffix.lower(),
        "size_bytes": size,
        "parent_dir": file_path.parent.name,
        "media": True,
    }
    # ffprobe is optional: if absent or slow, metadata stays complete enough.
    try:
        import shutil
        import subprocess

        if shutil.which("ffprobe"):
            proc = subprocess.run(
                ["ffprobe", "-v", "error", "-show_entries",
                 "format=duration,size:stream=codec_name,width,height",
                 "-of", "json", str(file_path)],
                capture_output=True, text=True, timeout=5,
            )
            if proc.returncode == 0:
                info = json.loads(proc.stdout or "{}")
                fmt = info.get("format") or {}
                if fmt.get("duration"):
                    meta["duration_seconds"] = float(fmt["duration"])
                for stream in info.get("streams") or []:
                    if stream.get("codec_type") == "video":
                        meta["width"] = stream.get("width")
                        meta["height"] = stream.get("height")
                        meta["codec"] = stream.get("codec_name")
                        break
    except Exception:  # silent-ok: ffprobe es opcional; sin metadatos el nodo media se ingesta igual con nombre y tamano
        pass
    content = (
        f"[Media] {file_path.name} ({size} bytes). "
        "Metadata only; no transcode or transcript."
    )
    return content, meta


def _extract_for_ingest(file_path: Path) -> tuple[str, Dict[str, Any]]:
    if _is_media(file_path):
        return _extract_media_meta(file_path)
    return _extract_text(file_path)


def _should_ignore(file_path: Path) -> bool:
    return any(part in IGNORE_DIRS for part in file_path.parts)


@mcp.tool()
async def ingest_file(path: str, create_node: bool = True) -> str:
    """Ingest a single file into SilvaDB as a document node.

    Args:
        path: Absolute path to the file.
        create_node: Whether to store in SilvaDB (default True).

    Returns:
        JSON with status, metadata, and node_id if created.
    """
    # U-GUILD-RUTAS: sin guarda ingeria (y devolvia preview de) cualquier
    # fichero de fuera. La exencion de extension es solo para los formatos
    # que este guild existe para ingerir (PDF/media); nombres sensibles no.
    _permitida, _motivo = utils.ruta_lectura_permitida(
        path, permitir_exts=ALLOWED_EXTENSIONS
    )
    if _motivo:
        return json.dumps({"status": "error", "error": _motivo})
    file_path = _permitida

    if not file_path.exists():
        return json.dumps({"status": "error", "error": f"File not found: {path}"})
    if not file_path.is_file():
        return json.dumps({"status": "error", "error": f"Not a file: {path}"})
    if not _is_allowed(file_path):
        return json.dumps({"status": "error", "error": f"Type not supported: {file_path.suffix}"})
    limit = MAX_MEDIA_SIZE if _is_media(file_path) else MAX_FILE_SIZE
    if file_path.stat().st_size > limit:
        return json.dumps({"status": "error", "error": f"File too large ({file_path.stat().st_size} bytes, max {limit})"})
    if _should_ignore(file_path):
        return json.dumps({"status": "skipped", "reason": "Path is in ignore list"})

    content, meta = _extract_for_ingest(file_path)
    meta["preview"] = content[:500]
    meta["line_count"] = content.count("\n") + 1

    node_id: Optional[str] = None
    if create_node:
        node_id = add_node(
            content=content,
            node_type="media" if _is_media(file_path) else "document",
            tags=[file_path.suffix[1:], file_path.parent.name],
            metadata=meta,
        )

    return json.dumps({
        "status": "success",
        "path": str(file_path),
        "content_length": len(content),
        "node_id": node_id,
        "metadata": meta,
    })


@mcp.tool()
async def ingest_directory(
    directory: str,
    recursive: bool = True,
    max_files: int = 100,
    create_nodes: bool = True,
) -> str:
    """Ingest all supported files from a directory into SilvaDB.

    Args:
        directory: Path to the directory.
        recursive: Process subdirectories (default True).
        max_files: Hard cap on files processed (default 100).
        create_nodes: Store each file as a SilvaDB node.

    Returns:
        JSON summary with counts and per-file results.
    """
    _permitida, _motivo = utils.ruta_lectura_permitida(directory)
    if _motivo:
        return json.dumps({"status": "error", "error": _motivo})
    dir_path = _permitida
    if not dir_path.exists() or not dir_path.is_dir():
        return json.dumps({"status": "error", "error": f"Directory not found: {directory}"})

    glob = dir_path.rglob("*") if recursive else dir_path.iterdir()
    candidates = [
        p for p in glob
        if p.is_file() and _is_allowed(p) and not _should_ignore(p)
        and not utils.ruta_lectura_permitida(
            str(p), str(dir_path), permitir_exts=ALLOWED_EXTENSIONS
        )[1]
    ][:max_files]

    results = []
    for file_path in candidates:
        try:
            limit = MAX_MEDIA_SIZE if _is_media(file_path) else MAX_FILE_SIZE
            if file_path.stat().st_size > limit:
                results.append({
                    "status": "error",
                    "path": str(file_path.relative_to(dir_path)),
                    "error": f"File too large ({file_path.stat().st_size} bytes, max {limit})",
                })
                continue
            content, meta = _extract_for_ingest(file_path)
            meta["preview"] = content[:300]
            node_id: Optional[str] = None
            if create_nodes:
                node_id = add_node(
                    content=content,
                    node_type="media" if _is_media(file_path) else "document",
                    tags=[file_path.suffix[1:], file_path.parent.name],
                    metadata=meta,
                )
            results.append({
                "status": "ok",
                "path": str(file_path.relative_to(dir_path)),
                "size": meta["size_bytes"],
                "node_id": node_id,
            })
        except Exception as e:
            results.append({
                "status": "error",
                "path": str(file_path.relative_to(dir_path)),
                "error": str(e),
            })

    ok = sum(1 for r in results if r["status"] == "ok")
    errors = len(results) - ok

    return json.dumps({
        "status": "complete",
        "directory": str(dir_path),
        "found": len(candidates),
        "ok": ok,
        "errors": errors,
        "files": results,
    })


@mcp.tool()
async def list_allowed_types() -> str:
    """List supported file extensions and ingest limits."""
    return json.dumps({
        "allowed_extensions": sorted(ALLOWED_EXTENSIONS),
        "ignore_directories": sorted(IGNORE_DIRS),
        "max_file_size_mb": MAX_FILE_SIZE // (1024 * 1024),
        "max_media_size_mb": MAX_MEDIA_SIZE // (1024 * 1024),
    })


if __name__ == "__main__":
    utils.safe_mcp_run(mcp)
