#!/usr/bin/env python3
"""Genera update-manifest.json para una release (oleada2-C bloque 5).

El equipo firma despues con su clave minisign (nunca en el repo):
    minisign -Sm update-manifest.json
y sube update-manifest.json + update-manifest.json.minisig junto a los
artefactos de la release. La secuencia debe crecer en cada release y no
reutilizarse nunca (anti-rollback en el cliente).

Uso:
    python3 scripts/make_update_manifest.py --version 0.18.0 --sequence 42 \
        --target x86_64-unknown-linux-gnu \
        --archive dist/tylluan-x86_64-unknown-linux-gnu.tar.gz \
        --out dist/update-manifest.json
"""
import argparse
import hashlib
import json
import pathlib
import sys


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--version", required=True, help="version semver, sin v")
    ap.add_argument("--sequence", required=True, type=int,
                    help="secuencia monotona anti-rollback (crece siempre)")
    ap.add_argument("--target", required=True, help="target triple del artefacto")
    ap.add_argument("--archive", required=True, help="ruta al .tar.gz de la release")
    ap.add_argument("--out", required=True, help="donde escribir update-manifest.json")
    args = ap.parse_args()

    archive = pathlib.Path(args.archive)
    if not archive.is_file():
        print(f"no existe el artefacto {archive}", file=sys.stderr)
        return 1
    if args.sequence < 1:
        print("la secuencia debe ser >= 1 y crecer en cada release", file=sys.stderr)
        return 1
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    manifest = {
        "version": args.version.lstrip("v"),
        "sequence": args.sequence,
        "target": args.target,
        "archive": archive.name,
        "sha256": digest,
    }
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"manifiesto en {out}: {manifest}")
    print(f"firmalo: minisign -Sm {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
