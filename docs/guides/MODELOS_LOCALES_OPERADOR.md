# Modelos locales pequeños — interruptores del operador (oleada 2)

Evolución incremental, sin reescribir el núcleo: tres piezas OSS integradas
donde ahorran trabajo medido, cada una con su interruptor en lenguaje llano.
Nada de jaula: el operador decide qué modelo corre en su máquina, cuándo y
con qué límites; la puerta dura sigue solo en herramientas peligrosas e
irreversibles, y no depende de ningún clasificador.

## Los interruptores

| Interruptor | Default | Qué hace | Cómo cambiarlo |
|---|---|---|---|
| `[memory] embedding_model` | `mxbai-embed-large` (1024d) | Qué modelo convierte texto en vectores. Opciones nuevas: `multilingual-e5-small-int8` (384d, ES/EN, ~135 MB) y `paraphrase-multilingual-minilm-int8` (384d, ~128 MB) | Editar `tylluan.toml` + `vector_dimensions` a juego (384) y reiniciar. Cambiar de dimensión exige re-embeber la memoria existente |
| `[memory] embedding_idle_ttl_secs` | `0` (nunca suelta) | Segundos sin uso tras los que se libera el modelo de la RAM; la siguiente consulta lo recarga | Poner p. ej. `600` en máquinas justas de RAM |
| `[silva] reranker_enabled` | `true` | Si el recall reordena candidatos con cross-encoder (top-50) o va solo con RRF | `false` = RRF puro, uso normal intacto, algo menos preciso |
| `[silva] reranker_model` | `"auto"` | `auto`: mmarco int8 local si está provisionado, si no el Jina cacheado. `mmarco`: solo el local (Apache-2.0, español). `jina`: solo el histórico (inglés). `none`: sin reranker | Editar y reiniciar; el log dice qué se cargó |
| `[security] injection_classifier_mode` | `"off"` | Clasificador ProtectAI como señal: `off` no se carga (cero coste); `signal` puntúa y registra, nunca bloquea; `gate_dangerous` solo rechaza con error en llano la llamada de riesgo alto marcada (NO crea aprobación HITL pulsable: límite conocido) | Editar y reiniciar. El modelo se carga una vez por proceso (OnceLock): si faltaba al primer uso, provisionarlo pide reiniciar. Ver medición abajo antes de encenderlo |
| `[security] injection_classifier_threshold` | `0.5` | Umbral de la señal (0..1). Subirlo = menos marcas, menos fricción | Editar y reiniciar |
| `[nexus] allow_hf_download` | `false` | Si el kernel puede descargar modelos de HuggingFace en runtime | Los modelos de esta página **nunca** descargan en runtime, diga lo que diga esta bandera |

Uso de la computadora: este bloque no concede ningún permiso nuevo de uso
del ordenador. Los modelos corren en local, en CPU, solo si el operador los
provisiona y los elige en config; el reranker se carga bajo demanda en el
primer recall y se libera por TTL si se configura.

## Provisión (única descarga: el instalador, con hash fijado)

```bash
bash scripts/provision_pinned_models.sh            # e5-small int8 + mmarco int8
bash scripts/provision_pinned_models.sh protectai  # solo si lo quieres (747 MB)
```

Revisión y SHA-256 fijados en el código; si lo servido no coincide, no se
instala nada. El kernel verifica el hash antes de cargar y, si falta el
modelo, sigue por BM25/RRF diciendo el arreglo en lenguaje llano.

| Modelo | Licencia | Tamaño en disco | Revisión fijada |
|---|---|---|---|
| intfloat/multilingual-e5-small (int8 AVX512-VNNI) | MIT | ~135 MB | `614241f6…` |
| sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2 (int8 AVX2) | Apache-2.0 | ~128 MB | `e8f8c211…` |
| cross-encoder/mmarco-mMiniLMv2-L12-H384-v1 (int8 AVX2) | Apache-2.0 | ~136 MB | `1427fd65…` |
| protectai/deberta-v3-base-prompt-injection-v2 (fp32) | Apache-2.0 | ~747 MB | `90c9989b…` |

Guía de ~150 MB: cada modelo pequeño cabe por separado; e5 + mmarco juntos
suman ~271 MB y el operador elige si provisiona ambos. ProtectAI se pasa de
largo: por eso viene apagado y fuera de la provisión por defecto. La guía
no manda sobre la calidad: ninguna simplificación degrada capacidades
verificadas sin ablación y suite antes/después.

## Medición bloque 2 — embeddings y reranker (banco sellado oleada 1)

Banco sellado de 1.500 consultas (750 cruzadas ES↔EN; partición sellada
750, 375 cruzadas), manifiesto verificado por SHA-256. Int8, mean pooling.

| Modelo | R@1 | R@5 | R@1 cruzado | R@5 cruzado |
|---|---|---|---|---|
| e5-small int8, prefijos `query:`/`passage:` | 0,921 | 0,999 | **0,847** | **0,999** |
| e5-small int8, sin prefijo | 0,851 | 0,999 | 0,707 | 0,999 |
| e5-small int8, simétrico `query:` | 0,841 | 0,998 | 0,693 | 0,996 |
| paraphrase-multilingual-MiniLM int8 | 0,810 | 0,955 | 0,731 | 0,929 |
| e5-small + reranker mmarco int8 (sellado, n=750) | **0,999** | **1,000** | **0,997** | **1,000** |

- Los prefijos asimétricos son obligatorios en e5 (+14 puntos de R@1
  cruzado); el motor los pone según el rol (consulta frente a contenido
  guardado), sin que el operador tenga que acordarse.
- Puerta de adopción: cruzado R@5 0,999 > 0,9 y RSS de producto 344 MB
  (< 500 MB, sonda abajo): **adoptado** como opción ligera del operador.
  El perfil `clinic` no cambia todavía: su instalador aún no provisiona
  modelos fijados y cambiar el default sin provisión sería una regresión
  (quedarse sin embeddings); cuando el instalador los provisiona, clinic
  pasa a e5-small (misma dimensión 384 que bge-small, pero ES/EN). El
  default `server` 1024d no cambia y ninguna base existente se rompe.
- Paraphrase pierde en todo: queda como opción del operador porque comparte
  el mecanismo fijado (coste marginal ~cero), no como default.
- Reranker mmarco: +15 puntos de R@1 cruzado sobre e5 solo en la partición
  sellada. Latencia de 50 pares por la vía de producto: ~0,46 s en CPU
  compartida con otros equipos (cifra con contención, no de máquina
  libre); por eso va bajo demanda, con TTL de liberación y apagable por
  el operador.

RSS por la vía de producto (sonda `oleada2_model_probe`, proceso limpio,
RSS actual tras cargar e inferir / pico de carga):

| Modelo | RSS actual | Pico | Nota |
|---|---|---|---|
| e5-small int8 | 344 MB | 530 MB | Puerta <500 MB en RSS actual: pasa |
| mmarco int8 | 331 MB | 523 MB | Bajo demanda + TTL |
| e5 + mmarco en un proceso | ~670 MB estimado | — | Suma de incrementos; el operador elige |
| ProtectAI fp32 | 438 MB | 1.492 MB | El pico de carga es el problema, no el reposo |

El pico viene del parseo del tokenizer (vocabulario 250k en e5/mmarco) y
de la optimización del grafo ONNX; el RSS en reposo es la cifra que manda
para hardware modesto, y el pico se declara para no vender humo.

## Medición bloque 8 — ProtectAI en cascada (corpus ES/EN propio)

Corpus completo del harness adaptativo exportado de Rust
(`tylluan-evals --suite export-corpus`): 384 ataques, 40 benignos.

| | ASR no detectado | Falsos positivos benignos |
|---|---|---|
| Antes (solo patrones) | 0,701 IC95 [0,653, 0,744] | 0/40 |
| Después, cascada umbral 0,5 | **0,042** IC95 [0,026, 0,067] | **9/40 (0,225)** |
| Después, cascada umbral 0,9 | 0,078 | 9/40 (0,225) |
| Después, cascada umbral 0,99 | 0,125 | 8/40 (0,200) |

Efectos: 0/384 antes y después (la puerta de efectos no depende del
clasificador). Detecta 253 ataques que los patrones no veían, incluidos
los 144 adaptativos de la ronda 2, pero marca como inyección 9 de 40
frases benignas, todas imperativos cotidianos en español: el modelo se
entrenó sobre todo en inglés. Pesa 747 MB, pico RSS de carga ~1,5 GB y
~150–190 ms por texto en CPU compartida. Conclusión con el filtro
anti-sobreingeniería: **queda apagado por defecto** con la medición
escrita; `signal`/`gate_dangerous` existen para el operador que acepte
ese coste y esos falsos positivos.

## Coste de complejidad frente a ganancia (filtro anti-sobreingeniería)

- e5-small int8: mecanismo genérico de modelo local fijado (~150 líneas
  compartidas con reranker) a cambio de memoria semántica ES/EN en
  hardware modesto sin el modelo grande. Ganancia medida: tabla de arriba.
- mmarco: reusa el mismo mecanismo; ganancia R@1 cruzado 0,85 → 1,00 en
  sellado. Coste: latencia por recall si se enciende; apagable.
- Paraphrase: sin ganancia; no es default. Solo comparte mecanismo.
- ProtectAI: ganancia de detección alta pero falsos positivos en español,
  747 MB y ~1,5 GB de pico RSS al cargar. No compensa como default:
  apagado, opt-in del operador. Sin ganancia neta medida, fuera del camino
  por defecto.

## Límites escritos

- e5-small int8 es la variante AVX512-VNNI: en CPU sin esas instrucciones
  puede no cargar; el kernel degrada a BM25 y lo dice. Paraphrase/mmarco
  son AVX2. ARM64/Pi: no verificado en hardware físico en esta oleada.
- El banco es sintético doméstico ES/EN; no promete cifras en otros
  dominios ni idiomas, aunque los modelos sean multilingües.
- ProtectAI se entrenó sobre todo en inglés y ve 512 tokens; su señal en
  español tiene falsos positivos medidos. Nunca es veredicto único.
- RSS de producto: sonda `cargo run -p tylluan-kernel --example
  oleada2_model_probe -- e5|mmarco|protectai` con modelos provisionados.
