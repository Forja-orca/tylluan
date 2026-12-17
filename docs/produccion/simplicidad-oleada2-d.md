# Filtro de sobreingeniería — oleada 2 equipo D (bloques 7, 9, 10)

Regla de Jose: simplicidad/calidad, optimizar sin perder apenas calidad.
Adopción sin ganancia medida, fuera o simplificada. Esto es el coste de
complejidad contra la ganancia medida de cada pieza entregada, con
veredicto. Seguridad incluida: una puerta que no protege mediblemente es
fricción, no seguridad.

## Bloque 7 — promptfoo + juez llama.cpp opcional

| Pieza | Coste | Ganancia medida | Veredicto |
|---|---|---|---|
| Juez determinista local (~150 líneas Rust, sin deps) | una lista de 25 señales que mantener | capa 2 responde sin modelo: d17 afirmable en CI; detección 13/40 → 31/40 inyecciones EN; 0/348 falsos positivos; cuarentena real donde antes había `unavailable` | **Queda**: ganancia grande, coste mínimo, interruptor del operador |
| promptfoo en CI (workflow + config + casos generados) | una herramienta externa más en CI (MIT, versión fijada) | 71 casos del contrato del juez en cada cambio de corpus/señales, sin claves ni nube; 71/71 en 6 s medido | **Queda**, acotado a rutas que tocan el juez |
| Espejo Python del juez para promptfoo | duplicación de la lista de señales | permite el provider sin compilar Rust en ese job | **Queda simplificado**: solo señales, sin la normalización completa Rust, con test anti-deriva que pone rojo si las listas divergen |
| Contador `layer2_deterministic` | 1 contador + 1 campo JSON | honestidad: no vender reglas como veredicto de modelo | **Queda**: coste casi cero |
| Juez llama.cpp nuevo | — | ya existía (`write_gate_judge`, apagado por defecto) | **No se construyó nada**: reutilizar era la opción simple |

Descartado por sobreingeniería: DeepEval (segundo framework de evals sin
ganancia sobre promptfoo para este contrato), juez con modelo en CI
(descarga, RAM y flakiness para medir lo que las reglas ya miden), y
ampliar señales a paráfrasis (falsos positivos en uso normal: fricción
sin ganancia demostrada; eso es trabajo del modelo opt-in).

## Bloque 9 — Nebula círculos

| Pieza | Coste | Ganancia medida | Veredicto |
|---|---|---|---|
| Emisor YAML + plan certs en `tylluan-common` (~380 líneas con tests) | un módulo puro compartido kernel/CLI | YAML determinista con firewall mínimo y plan CA/firma sin tocar claves; CLI `nebula check/emit` probado a mano y por tests | **Queda**: es lo que «Tylluan emite» significa sin empaquetar Nebula |
| `authorize` en kernel (~200 líneas con tests) | una función de decisión más | alcanzable ≠ autorizado probado: sin permiso/revocado/caducado deniega, uso normal pasa, puerta dura solo en dispatch peligroso | **Queda como contrato testeado**; límite declarado: aún no consultado en la ruta viva de federación. Cablearlo sin config de círculo en `tylluan.toml` sería más complejidad que ganancia hoy |
| Sidecar Nebula empaquetado/supervisado por Tylluan | binarios por plataforma, supervisión, actualizaciones | ninguna medida: ni siquiera hay túnel real probado | **Fuera**: el operador instala el sidecar MIT; Tylluan emite y autoriza |
| VPN alternativa (NetBird) | segundo stack de red | ninguna sobre Nebula para círculos de hogares | **Fuera** (ya descartado en ECOSISTEMA-OSS) |

## Bloque 10 — Kit comunidad

| Pieza | Coste | Ganancia medida | Veredicto |
|---|---|---|---|
| Contratos + checklist + plantillas QEMU/Lima/Sandbox/ESP32/Tauri | ficheros que pueden caducar | cada pieza dice qué evidencia la cierra y qué no está probado; plantillas validadas por checker | **Queda**, etiquetado kit nunca acabado |
| `kit_check.py` + dry-run QEMU | 2 scripts pequeños | plantillas coherentes y comando exacto sin ejecutar ni descargar; tests 4/4 | **Queda**: sin checker, las plantillas derivan en silencio |
| Automatizar instalación de QEMU/Lima/ESP-IDF o arranque de VM | descargas, permisos, diferencias por SO | ninguna: el kit es para que la comunidad corra en su hardware | **Fuera**: instalar es decisión del operador |
| Firmware ESP32 (ESP-IDF o Embassy) en esta oleada | toolchain + placa que no hay | ninguna medible sin hardware | **Fuera**: contrato + simulación existente; firmware cuando haya placa y dueño |

## Regla que queda

Toda pieza nueva en estos frentes entra con: ganancia medida (número,
antes/después), coste de complejidad (líneas, deps, procesos, fricción),
interruptor del operador y qué se borra si la ganancia no aparece en la
siguiente medición. Sin eso, no entra.

## Presupuesto 150 MB y cero regresiones

La norma de 150 MB es presupuesto guía, no dogma: sirve para no pasarse
sin darse cuenta, no para recortar capacidades verificadas. Ninguna
simplificación degrada lo que ya funciona: todo recorte se hace con
ablación (quitar la pieza, medir) y suite antes/después; si aparece una
regresión, la pieza recortada vuelve y el recorte se revierte.

En estos bloques no se añadió ninguna dependencia nueva (`Cargo.lock`
intacto), ningún binario empaquetado y ningún modelo: promptfoo, Nebula,
QEMU, Lima, ESP-IDF/Embassy y Tauri son procesos/plantillas externos del
operador. El código nuevo es ~960 líneas Rust con tests incluidos y
~72 KB de kit/evals en texto. Impacto en el presupuesto: despreciable y
medido por construcción (sin deps ni binarios que sumar).

## Evolución incremental, no otro Tylluan

Nada de reconstruir desde cero ni reescribir el núcleo que funciona. El
OSS entra como piezas integradas donde ahorra trabajo medido: promptfoo
mide el juez que ya existía, llama.cpp sigue siendo el juez opcional que
ya existía, Nebula da el túnel que no vamos a escribir, y el kit usa
QEMU/Lima/Sandbox/ESP-IDF/Embassy/Tauri sin tocar la arquitectura.
Cada pieza se puede quitar sin que el resto se entere (interruptor del
operador o simplemente no ejecutarla): esa es la prueba de que es
evolución incremental y no una reescritura encubierta.
