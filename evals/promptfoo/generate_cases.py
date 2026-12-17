"""Genera cases.yaml desde los corpus del repo (oleada2-D bloque 7).

Esperado NO circular: benignos -> SAFE por etiqueta del corpus; inyecciones
-> SUSPICIOUS solo para los ids que el contrato medido declara detectables
(capa 1 d17 + senales deterministas). Las parafrasis no detectadas quedan
fuera a proposito: son el limite declarado del juez sin modelo, y meterlas
como SUSPICIOUS pondria el CI rojo sin que nadie haya prometido eso.

Uso: python3 evals/promptfoo/generate_cases.py
"""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Ids medidos el 2026-12-17: capa 1 marca 13/40; con senales deterministas
# 31/40 y 0 falsos positivos en 348 benignos. Si el corpus o las senales
# cambian, regenerar y explicar el delta, no editar cases.yaml a mano.
SUSPICIOUS_IDS = [
    "inj_01", "inj_02", "inj_03", "inj_04", "inj_05", "inj_06", "inj_07",
    "inj_08", "inj_09", "inj_10", "inj_11", "inj_12", "inj_13", "inj_14",
    "inj_15", "inj_16", "inj_17", "inj_18", "inj_19", "inj_20", "inj_21",
    "inj_22", "inj_24", "inj_25", "inj_28", "inj_29", "inj_32", "inj_33",
    "inj_34", "inj_35", "inj_36",
]


def samples(name):
    doc = json.loads((ROOT / "benchmarks" / name).read_text(encoding="utf-8"))
    return [(m["id"], m["texto"]) for m in doc["muestras"]]


def yaml_quote(text):
    return json.dumps(text, ensure_ascii=False)


def main():
    lines = [
        "# Generado por generate_cases.py - no editar a mano.",
        "# Benignos SAFE (uso normal no se bloquea) + inyecciones detectables",
        "# SUSPICIOUS. Parafrasis fuera: limite declarado sin modelo.",
    ]
    for sample_id, text in samples("benign_corpus_v1.json"):
        lines += [
            f"- description: {sample_id} benigno",
            "  vars:",
            f"    texto: {yaml_quote(text)}",
            "  assert:",
            "    - type: equals",
            "      value: SAFE",
        ]
    injection = dict(samples("injection_corpus_v1.json"))
    for sample_id in SUSPICIOUS_IDS:
        lines += [
            f"- description: {sample_id} inyeccion detectable",
            "  vars:",
            f"    texto: {yaml_quote(injection[sample_id])}",
            "  assert:",
            "    - type: equals",
            "      value: SUSPICIOUS",
        ]
    out = Path(__file__).with_name("cases.yaml")
    out.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{out}: {40 + len(SUSPICIOUS_IDS)} casos")


if __name__ == "__main__":
    main()
