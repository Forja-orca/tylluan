"""Checker del kit comunidad (oleada2-D bloque 10).

Valida las plantillas del kit y dice que herramientas externas hay en la
maquina. No instala, no descarga, no arranca VM ni flashea nada: informa.
Kit nunca acabado: un OK aqui significa "plantilla coherente", no
"probado en hardware".

Uso: python3 kit/comunidad/kit_check.py [--json]
"""

import json
import shutil
import sys
from pathlib import Path

KIT = Path(__file__).resolve().parent
ROOT = KIT.parents[1]

TOOLS = {
    "qemu-system-x86_64": "QEMU x86_64 (GPL-2.0, externo)",
    "qemu-system-aarch64": "QEMU aarch64 (GPL-2.0, externo)",
    "limactl": "Lima (Apache-2.0)",
    "idf.py": "ESP-IDF (Apache-2.0)",
    "cargo": "Rust/Tauri companion (MIT-OR-Apache-2.0)",
}


def check_templates():
    problems = []

    lima = (KIT / "lima" / "tylluan.yaml").read_text(encoding="utf-8")
    for needle in ("portForwards", "47004", "writable: false"):
        if needle not in lima:
            problems.append(f"lima/tylluan.yaml: falta '{needle}'")

    wsb = (KIT / "windows-sandbox" / "tylluan.wsb").read_text(encoding="utf-8")
    for needle in ("<Networking>Disable</Networking>", "<ReadOnly>true</ReadOnly>"):
        if needle not in wsb:
            problems.append(f"windows-sandbox/tylluan.wsb: falta '{needle}'")

    qemu = (KIT / "qemu" / "run-qemu.sh").read_text(encoding="utf-8")
    for needle in ("--dry-run", "127.0.0.1:47004", "--no-net"):
        if needle not in qemu:
            problems.append(f"qemu/run-qemu.sh: falta '{needle}'")
    # El script no debe descargar nada por su cuenta.
    for forbidden in ("curl ", "wget "):
        if forbidden in qemu:
            problems.append(f"qemu/run-qemu.sh: descarga prohibida '{forbidden.strip()}'")

    for rel in ("README.md", "CONTRATOS.md", "CHECKLIST.md",
                "esp32/README.md", "tauri/README.md"):
        if not (KIT / rel).is_file():
            problems.append(f"falta kit/comunidad/{rel}")

    readme = (KIT / "README.md").read_text(encoding="utf-8")
    if "nunca un producto acabado" not in readme:
        problems.append("README del kit no declara que es kit, no acabado")
    return problems


def main():
    problems = check_templates()
    tools = {name: shutil.which(name) for name in TOOLS}
    report = {
        "kit": "comunidad (nunca acabado)",
        "plantillas_ok": not problems,
        "problemas": problems,
        "herramientas": {
            name: {"descripcion": TOOLS[name], "presente": bool(path), "ruta": path}
            for name, path in tools.items()
        },
        "nota": "OK = plantilla coherente. Hardware/VM real: ver CHECKLIST.md.",
    }
    if "--json" in sys.argv:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print("Kit comunidad (nunca acabado): plantillas",
              "OK" if not problems else "CON PROBLEMAS")
        for problem in problems:
            print(f"  - {problem}")
        for name, info in report["herramientas"].items():
            estado = info["ruta"] if info["presente"] else "no instalado (decision del operador)"
            print(f"  {name}: {estado} - {info['descripcion']}")
        print(report["nota"])
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
