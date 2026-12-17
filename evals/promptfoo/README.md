# promptfoo en CI + juez llama.cpp opcional (bloque 7)

Licencias: **promptfoo MIT**, **llama.cpp MIT**. Ambos son procesos
externos opcionales; ninguno se enlaza en el núcleo ni se descarga solo.

## Qué hay

- `promptfooconfig.yaml` + `cases.yaml` (71 casos: 40 benignos `SAFE` +
  31 inyecciones detectables `SUSPICIOUS`, generados desde
  `benchmarks/*_corpus_v1.json` por `generate_cases.py`).
- `provider_deterministic.py`: espejo Python del juez determinista Rust
  (`crates/tylluan-kernel/src/security/deterministic_judge.rs`), con test
  anti-deriva en `tests/python/test_promptfoo_judge.py`.
- CI: `.github/workflows/promptfoo-judge.yml`, promptfoo fijado a
  `0.128.0`, sin claves ni red hacia proveedores de modelos.

Correr a mano (desde la raíz):

```bash
npx -y promptfoo@0.128.0 eval -c evals/promptfoo/promptfooconfig.yaml --no-cache --max-concurrency 4
python3 evals/promptfoo/generate_cases.py   # regenerar casos tras tocar corpus/señales
```

## Juez de la capa 2: interruptores del operador

| Puerta | Config | Defecto | Cómo cambiarlo | Efecto |
|---|---|---|---|---|
| Juez llama.cpp (modelo) | `[security.write_gate_judge] model_path` | apagado (sin modelo no arranca nada) | poner la ruta a tu `.gguf` | veredicto de modelo; entiende paráfrasis mejor que reglas |
| Juez determinista local | `[security] deterministic_judge_fallback` | `true` | `false` en `tylluan.toml` | con `false` y sin modelo, la capa 2 no responde (solo capa 1) |
| Centinela | `[security.sentinel] mode` | `off` | `observe`/`enforce` + `model_path` | puntuación de modelo guardián, opt-in |

El uso normal no se bloquea con ningún valor: el texto benigno pasa
(0/348 falsos positivos medidos) y lo sospechoso solo queda en cuarentena
reversible, nunca borrado. La fricción dura (rechazo) sigue solo en la
capa 1 para escritura de agente.

## Límites declarados

- Sin modelo no hay comprensión de paráfrasis: 31/40 inyecciones EN y
  13/105 ES del corpus; el resto es trabajo del juez llama.cpp/centinela
  si el operador los enciende.
- El espejo Python no reproduce toda la normalización Rust (homoglifos,
  base64, ANSI); eso lo cubren los tests Rust de capa 1.
- promptfoo mide el contrato del juez sobre el corpus; no sustituye la
  suite Rust (`d17_layer1_write_paths`) ni una evaluación con modelo real.
