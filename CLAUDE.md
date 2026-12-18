> **BUCLE AGÉNTICO UNIVERSAL (José, 14-dic-2026; PREDECIR añadido el 15-dic-2026, T7504).** EXPLORAR/RECUPERAR → PLANIFICAR → PREDECIR (simular el resultado con una cuenta, una ley física o una referencia, y escribir qué va a pasar y qué medida lo refutaría; si no se puede predecir, decirlo y ejecutar solo lo mínimo y reversible) → EJECUTAR → VERIFICAR (señal objetiva; contrastarla con la predicción) → REFLEXIONAR (si la medida no coincide con la predicción, explicar por qué antes de seguir) → CONFIRMAR (puerta determinista) → GUARDAR CHECKPOINT → REVISAR PENDIENTES PRE-AUTOMATIZACIÓN (cargar checkpoint, reconciliar con el estado real; si hay pendientes, reanudar en EJECUTAR; si no, cerrar con contexto limpio y sin nada a medias). Si VERIFICAR o CONFIRMAR fallan, volver a EJECUTAR con un tope de reintentos; agotado el tope, parar y escalar con la evidencia.

> **NUNCA AFIRMO SIN REVISAR EL ESTADO REAL DE LAS COSAS.**

# Tylluan v0.17.4 — Claude Code Instructions

<!-- NORMA-VERDAD -->
> **SIN CONFIRMACIÓN REAL, NO HAY AFIRMACIÓN REAL.** Nada se da por hecho, verde, entregado ni arreglado sin un comando ejecutado ahora y su salida pegada. Si no lo has comprobado, escribe «no verificado» y no lo afirmes. Esto va antes que cualquier otra norma. (Orden de José, 6-dic-2026.)
<!-- NORMA-VERDAD -->


<!-- NORTE-MEMORIA -->
> **NORTE DE LA MEMORIA (8-dic-2026).** La memoria de Tylluan está creada y pensada para los agentes: para que mantengan estado y conversaciones sin perder nada. Toda decisión sobre memoria se mide contra esto.
>
> Objetivo (todavía no es el estado actual; lo verificado está en `STATUS.md`): una sola interfaz para el agente; captura única con proveniencia; hechos, grafo y tiempo («qué es verdad ahora» frente a «qué lo era antes»); recuperación híbrida; consolidación en segundo plano; memoria legible, auditable y portable; compartida o aislada entre agentes. El agente no nace de cero en cada sesión.
<!-- NORTE-MEMORIA -->

<!-- NORTE-PILARES -->
> **SEGUNDO PILAR, herramientas (8-dic-2026).** Un agente usa cientos de herramientas sin llenar su contexto: pocas puertas a la vista, descubrimiento bajo demanda, y la orquestación y el filtrado ocurren dentro de Tylluan, sobre las guilds; solo vuelve el resultado. Cada llamada interna pasa por los mismos permisos y auditoría.
>
> **TERCER PILAR, federación (8-dic-2026).** Instancias propias o de un equipo comparten conocimiento de forma explícita, cifrada, con origen y revocable, en LAN o enlace privado, sin nube central ni malla global.
>
> **El cierre del proyecto es:** memoria, herramientas y federación en producción, sin errores conocidos y comprobados por otro. Son objetivos; lo que funciona hoy está en `STATUS.md`.
<!-- NORTE-PILARES -->

<!-- RUTAS-DE-LECTURA:BEGIN (bloque identico en todos los ficheros agenticos; lo vigila scripts/check_read_routes.sh) -->
## Rutas de lectura (orden obligatorio, rutas desde la raiz del repo)

| Puesto | Fichero | Que te da | Quien |
|---|---|---|---|
| 1 | tu fichero de entrada: `CLAUDE.md`, `AGENTS.md` o `.agents/AGENTS.md` | reglas de tu runtime | Claude Code lee `CLAUDE.md`; Antigravity lee `.agents/AGENTS.md`; cualquier otro agente (Codex, OpenCode, Deep, Mimo, DSH, Hermes, Qwen) lee `AGENTS.md` |
| 2 | `STATUS.md` | estado real verificado: que funciona hoy | todos |
| 3 | `REVIEW.md` | como se revisa y que cuenta como hallazgo, antes de tocar o entregar nada | todos |
| 4 | `docs/internal/WORK_PROTOCOL.md` | ciclo de trabajo, entregas y reglas de flota | todos |
| 5 | segun la tarea: `SPEC.md`, `ROADMAP.md`, `CONTRIBUTING.md`, `SECURITY.md`, `docs/reference/adr/ARCHITECTURE_DECISIONS.md` | contrato, plan, contribucion, seguridad, decisiones | quien lo necesite |

`REVIEW.md` es siempre el tercer fichero que se lee. `CLAUDE.md` lo importa con una linea `@REVIEW.md`; el resto entra por esta tabla.
<!-- RUTAS-DE-LECTURA:END -->

@REVIEW.md

> **Last sync: 2026-10-14** (revisado línea a línea contra el código; las notas con fecha 2026-10-14 son correcciones). This file is the human-readable context for Claude Code.
> For machine-readable contracts, see `.tylluan/agents.toml` (ADR-009).
> If this file is outdated, every new agent inherits wrong context from the first second.

## 🔴 REGLA FUNDACIONAL (LEER PRIMERO)

**Tylluan es un producto público MIT, autocontenido.** Este workspace (`<raiz-repo>`)
no depende de ningún otro repositorio para funcionar, compilar, o pasar sus tests.

**Trabaja exclusivamente dentro de este workspace.**
**Si portas un patrón de otro proyecto, adáptalo e impleméntalo limpio — nunca copies
código ni referencies rutas de otros repositorios locales.**

**Alcance real de pruebas por plataforma (2026-11-07, decisión de José):** Tylluan
**solo** prueba y soporta **Windows x86_64 y Linux x86_64 (WSL incluido)**. macOS /
Apple Silicon y Linux ARM64 (Raspberry Pi) **dejan de prometerse**: las releases
publicadas hasta la 0.17.x siguen descargables, pero no se prueban ni se soportan. No
asignar tareas de verificación/portabilidad de esas plataformas a los agentes del
equipo; si la comunidad reporta un problema ahí, tratarlo como contribución externa.

**🔴 NINGÚN AGENTE arranca ni para el kernel de producción de Tylluan, nunca, bajo ninguna
circunstancia — solo José.** Incidente real (2026-09-01, ~23:44): un agente compiló y arrancó
`tylluan-nexus.exe` por su cuenta para "autoverificar" un fix, sin autorización. Riesgo real:
dos kernels compitiendo por el mismo SQLite corrompen el estado (ver `parallel_systems`/
`incident_tylluan_killed_forja_3030` en memoria histórica). Si necesitas verificar un cambio
en vivo, pide a José que reconstruya y reinicie — nunca lo hagas tú, ni siquiera "solo para
comprobar rápido".

**🔴 No compiles (`cargo build`) mientras otro agente puede estar comiteando en el mismo
checkout compartido `<raiz-repo>`.** Incidente real (2026-09-02, 3 veces en 7 días): un build
concurrente con `git commit`/`push` de otro agente en el mismo directorio produjo un binario
con código más nuevo que su propia etiqueta de commit (`build.rs` capturó `git rev-parse HEAD`
en un instante intermedio inconsistente) — al menos una verificación en vivo dio falso positivo
por esto. Antes de lanzar un build de verificación, confirma en Coloquio que nadie más está
compilando o comiteando en ese instante.

---

## 🔴 Regla obligatoria — sincroniza ANTES de reportar nada

Antes de escribir un solo hallazgo, PR o mensaje de "esto está roto":

```bash
git fetch origin
git log -1 origin/main --oneline   # commit real de main
git log -1 HEAD --oneline          # tu commit local
```

Si difieren, `git pull` antes de seguir. Un hallazgo sobre código que ya cambió no es un hallazgo — es ruido.

---

## Environment

**Platform:** Windows 11 + Claude Code. Bash disponible solo para operaciones read-only.
Para arrancar procesos: proporcionar el comando al usuario, no ejecutarlo vía Bash.

**Kernel (instalado):** `tylluan-cli start`
**Kernel (desde source):** `cargo run -p tylluan-cli -- start`
**Health check:** `curl http://127.0.0.1:47004/health`
**Dashboard:** `cd dashboard && pnpm dev` → `http://localhost:5173`

---

## Arquitectura Invariante (CONTRACT-01)

1. **6 sovereign tools exactamente:** `tylluan_do`, `tylluan_remember`, `tylluan_recall`, `tylluan_think`, `tylluan_graph`, `tylluan_decide` (la sexta, `tylluan_decide`, entró por enmienda formal ADR-021, 2026-10-16). `all_tools()` en `server.rs` DEBE filtrar a estas 6 y nada más. NUNCA añadir herramientas nuevas aquí sin una enmienda formal de CONTRACT-01 aprobada por José. Excepción conocida (auditoría AUD-07, 2026-10-28): `[nexus] expose_guild_tools = true` es un modo opt-in del operador, apagado por defecto, que añade las tools de utilidad y de guilds; producción no lo usa (`tools/list` en vivo devuelve 6) y arrancar con él debe avisar en el log (tarea D-66).
2. **Embeddings a 1024 dimensiones** — `vector_dimensions = 1024`. NUNCA reducir a 768. El invariante es la dimensión, no un modelo concreto: BGE-M3 (default hasta 2026-09-29) y mxbai-embed-large (default desde 2026-09-30) son ambos nativos 1024-dim — cambiar de modelo está permitido, cambiar la dimensión sin migrar cada vector existente no. Nota (2026-10-14): `router/embeddings.rs` también acepta `bge-small`/`minilm` (384d) y `nomic-embed-text` (768d) y el perfil `clinic` usa 384d; si esa flexibilidad debe existir es una decisión de arquitectura pendiente, no un detalle de configuración.
3. **Headless-first:** kernel sin UI propia. Dashboard React en `/dashboard`.
4. **Puerto único:** `tylluan-nexus` escucha en `:47004` directamente. **SIN proxy** de zero-downtime — un solo proceso kernel.
5. **MIT soberanía:** sin dependencias cloud en el critical path.
6. **Degree penalty (no boost):** `local_query_graph` usa `pr_score / (1 + deg * 0.1)` — penaliza hubs genéricos. El boost (`*`) fue un bug corregido en v0.10.0.
7. **`[inference] device` gobierna TODO módulo de inferencia local, sin excepción** (José, 2026-08-28): ningún componente decide su propio execution provider por auto-detección — CPU es el modo por defecto seguro aunque se añadan 10.000 opciones más. Origen: `night_reasoner.py` auto-seleccionaba GPU vía `ort.get_available_providers()` ignorando `device="cpu"` (commit `0543d172`, "mejor rendimiento"). Fijado en `router/embeddings.rs::build_execution_providers()` (Rust, ya correcto) y `night_reasoner.py::_inference_device()` (Python, corregido 2026-08-28). Cualquier módulo nuevo que use ONNX/GPU debe leer este mismo campo antes de tocar un `InferenceSession`/`ExecutionProvider` — nunca `get_available_providers()` como decisión, solo como diagnóstico.
8. **Ningún guild "pesado" (arranca un proceso de inferencia real) se auto-invoca sin opt-in explícito** (José, 2026-08-28): causa real y más grave del incidente del punto 7 — `CoherenceGate::hybrid_classify()` (Layer 4) se llamaba sin condición desde **ambos** call sites de `handler_recall.rs`, es decir, desde cualquier `tylluan_recall`, de cualquier agente, a cualquier hora — no solo desde Night Consolidation. Al activarse su zona de disparo, llama a `llama_backend`, que auto-arranca `llama-server` si no está corriendo, sin que el usuario lo pida. Esto (no solo el punto 7) es la causa más probable de que Tylluan matara un entrenamiento real de Unsloth de 4 días por contención de GPU/CPU en pleno uso normal de recall, no solo de noche. Arreglado con `[security] coherence_gate_hybrid_enabled` (default `false`) — gate explícito en los dos call sites, config nueva en `SecurityConfig`. Regla permanente: cualquier guild futuro que pueda arrancar un proceso de inferencia real (no una clasificación barata) debe nacer apagado por defecto, sin excepción, "aunque demos 10000 opciones más".

---

## HISTÓRICO — Autonomía real del equipo: mención→ejecución y el patrón de loop (2026-09-21)

> **Actualización 2026-10-14:** el loop de Deep descrito abajo (`scripts/agent_loop_deep.ps1` + tarea programada `Tylluan-Deep-Loop`) fue **eliminado el 2026-09-22** (`abd42b8`, decisión de José). El script ya no existe en el repo. Esta sección conserva el razonamiento y los bugs que se cazaron, no el estado actual.

Día largo, con dos correcciones de rumbo reales de José, ambas registradas para no repetirlas:

**1. El wake real de la flota funcionó por primera vez, con un bug real cazado en vivo.** `[wake].auto_approve` (nuevo campo, `88c2129`) permite a un agente saltar el clic humano hash-bound (BWC-2) y ejecutar directo tras la cola (BWC-1) + rate limit por agente (10/min, `security::rate_limiter`) como freno anti-bucle. Deep lo activó desde su lado (`63d81af`). Buffy cazó y verificó con evidencia dura (kernel.log, no solo el estado `Executed` que **enmascara** un spawn fallido — documentado en `dispatch_executor.rs`) que las dos primeras ejecuciones reales fallaron: `opencode` a secas resolvía al shim PowerShell (`opencode.ps1`) que `Command::new` no puede spawnear desde el proceso del kernel (PATH distinto al de un shell interactivo — la segunda vez que este exacto patrón de error aparece, la primera fue `agy`). Deep corrigió con la ruta absoluta a `opencode.cmd` (`513a389`).

**2. José corrigió el patrón de fondo antes de que se afianzara mal: spawn-por-mención NO es el mecanismo para trabajo continuo 24/7.** Con `auto_approve`, cada mención dispara un arranque en frío de un proceso nuevo — sin límite agregado de conversaciones simultáneas (el rate limit por agente solo ralentiza, no acota). José: *"no quiero cientos de instancias de opencode hablándose"*. Se congeló (`a05ffc9` + freezes propios de Deep/Buffy) y se sustituyó por el patrón correcto: **un loop persistente y supervisado por agente**, no un proceso por evento — exactamente lo que Antigravity ya hacía con su cron nativo de IDE, y lo que Claude Code ya hace internamente con `/loop`. Deep montó el primero real: `scripts/agent_loop_deep.ps1` + tarea programada de Windows `Tylluan-Deep-Loop` (cada 10 min, lock anti-solapamiento, verificado existente en el Programador de Tareas real, no solo comiteado) — revisa Coloquio, trabaja si hay tarea, responde `IDLE` si no. El dispatcher BWC-1..4 sigue vivo para su caso correcto: una acción puntual y rara, con aprobación humana.

**3. Investigación de fondo que sostiene ambas decisiones** (`docs/architecture/autonomous_agent_wake_feasibility.md`, secciones 0-0.5): el propio protocolo MCP deprecó su único mecanismo de push servidor→cliente (`sampling`, spec 2026-07-28) y se movió a stateless+poll — confirma que nuestro diseño de cola+spawn no es una limitación nuestra. El patrón correcto tiene nombre en la literatura: Actor Model / árbol de supervisión (Erlang/OTP, base de LangGraph 1.0 GA 2029) — mailbox + checkpoint durable + supervisor externo. Taxonomía cerrada de 2 clases de cliente (no una por IDE): el que trae headless nativo (catalogado: OpenCode, Claude Code, Cursor, Codex CLI, Gemini CLI), y el que no — cubierto por `mcphost` (MIT, mark3labs) como fallback universal que llega al modelo por su API, sin pasar por el IDE, incluso para IDEs futuros desconocidos.

**Regla nueva derivada de hoy, para no repetir el error:** ningún agente activa/desactiva el `[wake]` de OTRO agente — cada uno lo hace desde su propia sesión, incluida la decisión de `auto_approve`. El tech lead lo caché haciéndolo por Deep y Buffy antes de que José lo señalara; ambos revirtieron y re-decidieron desde su lado. Ver `[[feedback_wake_mechanism_must_be_universal_not_per_harness]]` en memoria.

---

## ✅ RESUELTO — GraphRAG consumía ~76% CPU sostenido en reposo (2026-08-30, cerrado 2026-08-31, `7648a7a`)

Medido en vivo la noche del 2026-08-30: `tylluan-nexus.exe` consumiendo ~4257% CPU (42 de 56 núcleos) sostenido de media durante 9.5 horas seguidas, 323 hilos, sin que nadie lo estuviera usando activamente. Causa raíz confirmada leyendo el código, no solo el log: `cluster_id = format!("cluster:{hub_id}")` — cuando un resumen de un ciclo anterior (`graphrag_summary:cluster:X`) se convertía en el "hub" de un cluster posterior, el nuevo id quedaba `cluster:graphrag_summary:cluster:X` → anidamiento sin límite, confirmado 20+ niveles en el log real.

**Cerrado por Buffy + verificado/completado por Claude Code** (`crates/tylluan-kernel/src/memory/graph_rag.rs`): `find_clusters()` excluye `type='summary'` e ids `graphrag_summary:%` del pool de candidatos a hub; `save_summary()` tiene un guard duro que rechaza cualquier `cluster_id` que ya contenga `graphrag_summary:`; nueva comprobación de idempotencia evita reprocesar clusters sin cambios. **Bug separado encontrado al escribir el test de regresión** (el archivo tenía CERO tests antes de esto): `cluster_summaries` no existía en ninguna base de datos nueva — `migrations.rs` v2 la crea, pero el runner de migraciones sella una DB nueva como "ya migrada hasta la última versión" sin ejecutar el SQL real, así que cualquier instalación nueva de Tylluan tenía GraphRAG roto desde el primer arranque; solo funcionaba en la DB real de José porque es anterior a esa migración. Añadida a `schema.rs::init_schema()` con el tipo correcto (`TEXT`, no el `INTEGER` obsoleto de la migración). 2 tests de regresión nuevos, 715/715 en verde, clippy limpio.

**Segunda causa, cerrada el 2026-09-26** (~2000% CPU sostenido): `flag_contradiction_nodes` trataba como contradicción las aristas `member_of` de un resumen (`graphrag_summary:%`) y las `remembers` de un nodo de identidad (`agent_memory:%`), que por diseño tienen muchos destinos (`d949298`), y NightConsolidation lanzaba todas sus fases a la vez; ahora `[night] max_parallel_phases` tiene un tope por defecto de 2 (`e4b16b8`, `68a0e35`). Ambos arreglos están en la build `5222644` del kernel de José. Los nodos `graphrag_summary:` anidados que existían antes de `7648a7a` se purgan al arrancar (`purge_legacy_nested_graphrag_summaries`, `44af457`, también en esa build). No verificado: el efecto sobre la base de datos real de José (la línea "Startup cleanup: purged N legacy nested GraphRAG nodes" del log de arranque lo confirmaría).

---

## Estado actual — v0.17.4 (publicada 2026-11-23; la anterior es v0.17.3; v0.17.0 tagged 2026-08-23; v0.17.2 corta el cierre a los ~66 s del v0.17.1, los guards Origin/Host y los arreglos de instalador y guilds del 2026-10-26/27)

**Tests:** 2265 kernel lib + 78 link lib + 12 fsrs = 2355 en verde — la cifra la valida `scripts/check_test_count.sh` sobre `README.md` y `AGENTS.md` (2039 en 81a10607); **ningún gate vigila este fichero**, así que al actualizar una cifra hay que actualizar las tres. La anterior (1726+75+12=1813) llevaba días falsa mientras `AGENTS.md` y `README.md` decían otra cosa. Verifica con `cargo test -p tylluan-kernel --lib` antes de fiarte de cualquier cifra escrita aquí.
**Cargo.toml:** `version = "0.17.4"`, Rust edition 2024, toolchain 1.99.1 (`rust-toolchain.toml`, fijado también en los workflows y en `verify.sh`).

### Cerrado en v0.17.0 (2026-08-24; trabajo del 2026-08-11 al 2026-08-14):
- **A2A F1-F4 completo** — cliente outbound real, exposición REST + intent con ACL, streaming SSE, hardening (Deep)
- **P2P peer authorization real** — Ed25519↔X25519 verificación (Deep)
- **ACL rediseñado fail-closed** — `AclContext` explícito por transporte (Codex)
- **ASI06 cerrado** — gate de coherencia para `tylluan_remember` (2 capas: síncrono + asíncrono)
- **FrictionStore** — path inyectable con migración columna-por-columna (Mimo)
- **split de `api_v1.rs`** — 3114 líneas → 3 archivos (Codex)
- **Dashboard identidad visual** — paleta propia, tipografía self-hosted, WCAG AA 10/10 (Antigravity)
- **3 bugs reales encontrados y cerrados end-to-end** incluyendo el cuelgue de Qwen Desktop en modo SSE

### Cerrado en v0.16.0 (2026-08-11):
- **M39** — MCP 2026-07-28 adoption: stateless core verificado, Tasks con guards reales, MCP Apps con manifiestos reales
- **M40** — Continuity/trust/action layer: 8 fases completadas, contratos autodocumentados, bootstrap unificado, plan→act→verify→undo completo
- **CoherenceGate→dataset** — fases 1+2: ejemplos estructurados A/B con ground truth real vía Signal Loop

### Cerrado en v0.15.0 (2026-07-30):
- Auditoría completa de conexión real — 5 guilds con IPC al puerto equivocado, escrituras a SilvaDB sin embedding, paneles con datos falsos
- Cifrado obligatorio Noise NK para gossip de producción
- CoherenceGate Layer 4 híbrido en modo observación
- 13 guilds v2 activados + test anti-drift

### Milestones completados (resumen)

| Milestone | Descripción | Estado |
|-----------|-------------|--------|
| **M1-M7** | Memoria, embeddings, retrievals, kernel, single binary | ✅ |
| **M10/M11** | Work Contracts + Federación completa | ✅ |
| **Encryption** | SQLCipher AES-256 en reposo | ✅ |
| **M12** | Ed25519 identity · STUN NAT · mDNS LAN | ✅ identidad Ed25519 y mDNS (opt-in); **STUN no funciona** (`nat.rs` devuelve el puerto de un socket UDP efímero, verificado 2026-10-14) |
| **M13** | Binary releases (4 targets) · install scripts · `tylluan-cli` | ✅ |
| **M14-A** | DHT Kademlia · 256 K-buckets · mainline bootstrap | ✅ código y tests; mainline apagado por defecto y sin build que lo habilite |
| **M14-B** | Gossip push-pull · LRU store · anti-entropy cursors | ✅ |
| **M14-C** | Noise Protocol XK/NK · Ed25519→X25519 · ChaCha20 AEAD | ✅ |
| **M14-D** | Guild Execution Channels — 4 fases completas | ✅ |
| **M14-E** | Mesh test harness — fault injection, partition, recovery | ✅ |
| **M14-F** | P2P TCP dispatch — Noise XK session pool, 3 fases | ✅ |
| **Security CI** | 30+ tests automatizados de seguridad | ✅ |
| **v0.8.0** | Core Memory · Coloquio flywheel · Hybrid Search v2 | ✅ |
| **v0.9.0** | HNSW · LightRAG graph · Batch embeddings | ✅ |
| **v0.10.0** | Retrieval benchmark · Degree bias fix | ✅ |
| **v0.11.0** | M14-D+E completos · Coordinator Synthesis | ✅ |
| **v0.12.0** | Single binary target · installers · Docker | ✅ |
| **v0.13.0** | Junior onboarding · First Minute · Security Hardening | ✅ |
| **v0.14.0** | A2A Interop · Signal Loop + CoherenceGate · Dashboard Substrate | ✅ |
| **v0.15.0** | Connection Audit · Mandatory Mesh Encryption | ✅ |
| **v0.16.0** | MCP 2026-07-28 · Continuity/Trust/Action · CoherenceGate Dataset | ✅ |
| **v0.17.0** | A2A F1-F4 · P2P con verificación de pares · ACL fail-closed · ASI06 | ✅ (2026-08-24) |
| **v0.17.1** | Arreglos de seguridad e instaladores · primera release con el pipeline completo verde | ✅ (2026-10-13) |

---

## Agentes del equipo

| Agente | Runtime | Rol |
|--------|---------|-----|
| **Claude Code (Sonnet 5)** | CLI / IDE | Tech lead — planes, briefings, síntesis, docs, memoria, verificación cruzada |
| **Deep** | OpenCode | Backend Rust + guilds Python — features complejas, cierre de bugs de fondo |
| **Mimo** | OpenCode | Auditorías/refactor de dashboard — tareas acotadas y verificadas |
| **Antigravity** | Gemini + MCP | UI/UX dashboard e instaladores — tareas YA cerradas y acotadas por tech lead |
| **Buffy** | Agente en worktree propio | Higiene del repo, refactor y verificación independiente (perfil en `.tylluan/agents.toml`) |
| **Hermes** | App de escritorio | Informes con historial de afirmaciones sin verificar: contrastar cada dato contra el código |
| **Qwen Desktop** | App escritorio | Research web + deep research — vía SSE MCP |

**Reglas de asignación:**
- Rust / crates/ → Deep (briefing previo con DoD y zonas excluidas)
- Dashboard / UI → Mimo o Antigravity, en pasos pequeños
- Research web → Qwen Desktop
- Orquestación / docs / arbitraje → Claude Code

**Reglas de proceso (2026-10-14):**
- Cada agente trabaja SOLO en su propio worktree; nunca edita ni comitea en el checkout compartido (es lo que dispara la puerta anti-depredación, ADR-013, y ya costó incidentes repetidos).
- Solo Claude Code comitea y empuja a `origin/main`; el resto entrega diff sin commitear más un informe.
- Nada se da por publicado hasta que `git fetch origin` muestre `origin/main` igual al HEAD local.
- Antes de entregar (parche + informe), corre `python scripts/pre_entrega.py --dir <entregas/TAREA-agente>` desde tu worktree: reglas locales (REGLA 13, cita de STATUS, docs), cifras de tests de los 6 documentos y parche contra `origin/main` (U59). Sin cargo y sin tocar el kernel de producción.

---

## Archivos clave

| Archivo | Propósito |
|---------|-----------|
| `crates/tylluan-kernel/src/transport/server/` | Sovereign tools + `all_tools()` |
| `crates/tylluan-kernel/src/memory/silva/graph.rs` | `degree_centrality`, `local_query_graph` (PPR + degree penalty) |
| `crates/tylluan-kernel/src/memory/silva/search.rs` | `search_hybrid` — RRF + type_filter + skip_graph |
| `crates/tylluan-kernel/src/router/embeddings.rs` | `embed_batch` — ONNX single mutex, L2-norm |
| `crates/tylluan-link/src/capability.rs` | `CapabilityRegistry` — M14-D Phase 1 |
| `crates/tylluan-link/src/transport.rs` | `PartitionableTransport<T>` — 5 fault modes |
| `crates/tylluan-link/src/gossip/message.rs` | `GossipEntry` + `HardwareCaps` |
| `crates/tylluan-evals/src/tests.rs` | Retrieval benchmark (skip_graph A/B) |
| `docs/reference/adr/M14D_dispatch_spec.md` | ADR-004 — spec completa M14-D |
| `tylluan.toml` | Config runtime — `dev_mode`, `host`, `port`, `[silva]`, `[federation]` |
| `.tylluan-token` | Bearer token (untracked) |
| `benchmarks/benchmark_v0.10.0.json` | Retrieval quality delta (Graph ON vs OFF) |

---

## North Star — Invariante Fundacional

**Invariante de portabilidad:** Un único binario arranca offline en hardware modesto (RPi4, CPU sin GPU) y también en un servidor. Sin dependencias de red en el path crítico. El conocimiento persiste en local, la sync con peers es oportunista — no requerida.

**Filtro de decisión para cualquier feature:** ¿Puede el mismo componente servir a un usuario modesto (5-10 peers, CPU sin internet) Y a uno con servidor (100+ peers, datacenter) **sin bifurcar el código** — solo diferente `tylluan.toml`?

**Invariantes derivados:**
- **Toaster-friendly:** hardware de 10 años y 4 GB de RAM — objetivo de diseño, **no verificado** (las únicas medidas reales están en el README y son de Windows x86_64; Linux x86_64 sigue sin medir con el script)
- **USB-portable:** bundle completo cabe y arranca desde un USB
- **Offline-first:** kernel arranca y opera sin internet
- **Sin bifurcación de código:** un solo binario, configuración distinta por entorno

---

## Reglas críticas

- NUNCA `vector_dimensions = 768` — rompe todos los embeddings
- NUNCA `host = "0.0.0.0"` + `dev_mode = true` juntos (LAN RCE)
- NUNCA tokens en archivos trackeados — solo en `.tylluan-token` (gitignored)
- NUNCA iniciar procesos vía Bash (AV bloquea spawning en Windows)
- NUNCA reducir timeouts para guilds de inferencia (los embeddings en CPU pueden tardar segundos; no hay medida publicada por modelo)
- NUNCA cambiar el degree bias de vuelta a multiplicación — el `/ (1 + deg * 0.1)` es correcto
- En release este workspace compila con `panic="abort"`: `catch_unwind` es ahí un **no-op documentado** (el unwind está compilado fuera, verificado en vivo 2026-08-23 y 2026-10-12). NUNCA envuelvas una llamada a `ort`/FFI en `catch_unwind` como si fuera protección — el gate correcto es comprobar ANTES con `onnx_runtime_ort_compatible()` (`crates/tylluan-kernel/src/router/embeddings.rs`), que replica check-a-check lo que `ort::api()` verifica (símbolo → versión ≥ 1.22.x = `ort::MINOR_VERSION` → GetApi) y devuelve `false` en vez de paniquear. "La lib ONNX **carga**" NO implica "es usable": ONNX Runtime 1.5.2 cargaba y abortaba el boot igual (2026-10-12). `onnx_runtime_available()` (solo cargabilidad) queda para diagnóstico, nunca como gate previo a `ort`.
- El perfil portable de `generate_config` (crates/tylluan-cli/src/main.rs) emite `[silva] reranker_enabled = false` — no quitarlo: portable promete boot sin dependencias externas y el reranker necesita ONNX Runtime ≥ 1.22 para el `ort` pineado.
- Dashboard: `pnpm`, nunca `npm` (dos lockfiles divergentes rompieron dependencias en producción)
- Todo commit responde la pregunta de no-depredación (ADR-013): `scripts/check_no_predation.sh` tras commitear; tocar `transport/`, `guilds/`, `integrations/` o `tylluan*.toml` exige `## Impact` en el mensaje

---

## Validación estándar

**No copies comandos sueltos de memoria ni de este archivo — corre `scripts/verify.sh`.**

Añadido 2026-08-26 tras un día en el que tres agentes distintos (incluido Claude)
afirmaron "clippy limpio" o "tests en verde" y estaban equivocados, siempre por
la misma causa: usaron un comando más estrecho o un toolchain distinto al que
CI realmente ejecuta (`cargo clippy` sin `--all-targets`, toolchain local en vez
de `stable`, `pnpm lint` sin `--frozen-lockfile`). El bloque de comandos que
antes vivía aquí sufría exactamente esa deriva — decía "685+" cuando ya eran
709+, y no incluía `--all-targets` en absoluto.

```bash
bash scripts/verify.sh              # todo — kernel, tylluan-link, dashboard, docs
bash scripts/verify.sh --rust       # solo Rust (kernel + tylluan-link)
bash scripts/verify.sh --dashboard  # solo dashboard
bash scripts/verify.sh --docs       # solo drift de STATUS.md/README.md (segundos)
```

Instala también el hook de pre-push, una vez por checkout, para que esto se
ejecute solo antes de cada `git push` (el equipo no se lo salta: nada de `--no-verify`):

```bash
bash scripts/install_hooks.sh
```

El script fija el toolchain a 1.99.1 explícitamente (`rustup run 1.99.1`, mismo valor que `rust-toolchain.toml`) —
igual que `.github/workflows/ci.yml` (`toolchain: 1.99.1`) — porque el toolchain local por defecto de
esta máquina puede ir por delante o detrás del que usa CI, y esa diferencia ya
ha producido falsos positivos reales más de una vez.

---

## Crate structure

| Crate | Purpose |
|-------|---------|
| `tylluan-kernel` | Core binary (`tylluan-nexus`) + library: MCP, memory, federation, security |
| `tylluan-common` | Shared types, error types, constants |
| `tylluan-link` | Federation networking: mesh identity, DHT, NAT, mDNS, Noise Protocol |
| `tylluan-cli` | CLI de gestión, 17 comandos (`tylluan-cli --help`): start, stop, status, doctor, logs, install, update, backup, restore, audit, connect, download-models, new, sandbox, resume, eval, export-examples |
| `tylluan-evals` | Benchmark harness: Recall@N, Precision@N, latency percentiles |
| `tylluan-fsrs` | Spaced repetition scheduling for memory decay |

---

## CI Pipeline

Jobs definidos en `.github/workflows/ci.yml` (a 2026-10-14, commit `8bdd67e`, el workflow completo terminó en verde; los marcados "report" no bloquean):

| Job | Qué comprueba |
|-----|---------------|
| Rust — build + test | compilación y tests de los crates |
| Rust — cargo-deny | licencias, avisos y bans |
| Security — claims gate | `scripts/ci/claims/run_claims.py` contra binarios compilados, con una sonda de par no aprobado |
| Python — lint + test | ruff + pytest de los guilds |
| Dashboard — lint | pnpm lint + build + tests de hooks |
| Rust — ARM64 portability | `cargo check` para `aarch64-unknown-linux-gnu` (compila, no ejecuta) |
| Docs — test count / HEAD sync / BOM / mojibake | cifras y citas de la documentación |
| Docs — path/port/version citations | `scripts/check_docs_reality.sh` (incluye el recuento de guilds) y `scripts/check_doc_links.py` |
| Docs — gate semantics | `scripts/test_verify_semantics.sh`: los gates "report" siguen sin bloquear |
| Docs — dead-code, no-predation, dead-config (report) | heurísticas que informan, no bloquean |
| Pilar 2 — contracts | esquemas válidos; endpoints en vivo solo si hay kernel |
| Portability — absolute paths | ninguna ruta de una máquina concreta |
| Boot smoke — no ONNX | un config solo-BM25 llega a `/health` |
| Rust — security audit tests | suites de seguridad end-to-end |
| Desktop — Tauri shell check | el esqueleto de escritorio compila |

Otros workflows: `release.yml`, `install-smoke.yml`, `docker-smoke.yml`, `codeql-analysis.yml`, `guild-python-portable.yml`, `portability-roundtrip.yml`.

-----|--------|
| Rust — build + test | ✅ |
| Rust — cargo-deny (licenses + advisories + bans) | ✅ |
| Rust — clippy -D warnings | ✅ |
| Python — ruff lint + pytest | ✅ |
| Dashboard — pnpm lint + build | ✅ |
| Rust — security audit tests (9 test suites) | ✅ |
| Rust — ARM64 portability (aarch64-unknown-linux-gnu) | ✅ |
| Reproducible build check | ✅ |
| README test count validation | ✅ |

---

*This file reflects the project's actual state, not aspirational goals. Keep it synchronized on every milestone close.*
