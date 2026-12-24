#!/usr/bin/env python3
"""U10: SBOM CycloneDX de la release, generado desde Cargo.lock.

Sin dependencias nuevas ni red: parsea los bloques [[package]] del
Cargo.lock (nombre, version, source, checksum, dependencies) y emite un
CycloneDX 1.5 JSON determinista (ordenado por nombre+version, sin marcas
de tiempo variables salvo la que pase el llamador). La release lo adjunta
como `sbom.cdx.json` junto a los tarballs.

Uso: generate_sbom.py [Cargo.lock] [salida]   (defecto: Cargo.lock, stdout)
"""
import json
import re
import sys
from pathlib import Path

_FIELD = re.compile(r'^(\w+)\s*=\s*"(.*)"\s*$')


def parse_cargo_lock(text):
    """Devuelve [{name, version, source?, checksum?, dependencies[]}] ordenado."""
    packages = []
    current = None
    in_deps = False
    for raw in text.splitlines():
        line = raw.strip()
        if line == "[[package]]":
            if current:
                packages.append(current)
            current = {"dependencies": []}
            in_deps = False
            continue
        if current is None:
            continue
        if in_deps:
            if line == "]":
                in_deps = False
            elif line.startswith('"'):
                dep = line.strip('",')
                # "name version" o "name version (source)": quedarse con name+version
                parts = dep.split()
                if len(parts) >= 2:
                    current["dependencies"].append(f"{parts[0]}@{parts[1]}")
                elif parts:
                    current["dependencies"].append(parts[0])
            continue
        if line.startswith("dependencies"):
            if "[" in line and "]" not in line:
                in_deps = True
            continue
        m = _FIELD.match(line)
        if m and m.group(1) in ("name", "version", "source", "checksum"):
            current[m.group(1)] = m.group(2)
    if current:
        packages.append(current)
    packages = [p for p in packages if p.get("name") and p.get("version")]
    packages.sort(key=lambda p: (p["name"], p["version"]))
    return packages


def purl(pkg):
    return f"pkg:cargo/{pkg['name']}@{pkg['version']}"


def build_sbom(packages, root_name="tylluan"):
    by_ref = {}
    components = []
    for pkg in packages:
        ref = purl(pkg)
        by_ref[f"{pkg['name']}@{pkg['version']}"] = ref
        comp = {
            "type": "library",
            "bom-ref": ref,
            "name": pkg["name"],
            "version": pkg["version"],
            "purl": ref,
        }
        if pkg.get("checksum"):
            comp["hashes"] = [{"alg": "SHA-256", "content": pkg["checksum"]}]
        if pkg.get("source"):
            comp["properties"] = [{"name": "cargo:source", "value": pkg["source"]}]
        components.append(comp)
    dependencies = []
    for pkg in packages:
        depends = sorted(
            by_ref[d] for d in pkg["dependencies"] if d in by_ref
        )
        dependencies.append({"ref": purl(pkg), "dependsOn": depends})
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": {"type": "application", "name": root_name},
            "tools": [{"vendor": "tylluan", "name": "generate_sbom.py"}],
        },
        "components": components,
        "dependencies": dependencies,
    }


def main(argv):
    lock = Path(argv[1]) if len(argv) > 1 else Path("Cargo.lock")
    packages = parse_cargo_lock(lock.read_text(encoding="utf-8"))
    if not packages:
        print(f"error: sin paquetes en {lock}", file=sys.stderr)
        return 1
    sbom = build_sbom(packages)
    out = json.dumps(sbom, indent=2, sort_keys=False) + "\n"
    if len(argv) > 2:
        Path(argv[2]).write_text(out, encoding="utf-8")
    else:
        sys.stdout.write(out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
