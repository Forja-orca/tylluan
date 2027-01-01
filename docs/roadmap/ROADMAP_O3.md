# Tylluan — Roadmap Estratégico

> **Última actualización:** 2026-10-14 (solo esta cabecera; el detalle por milestone llega hasta v0.16.0 — para v0.17.x mira `ROADMAP.md` y `CHANGELOG.md`) · HEAD `35658af`. v0.17.1 publicado el 2026-10-13 — ver `STATUS.md` para el resumen completo del ciclo más reciente (RRF en producción, Pilares 2/4 de gobernanza de repo, 2 skills globales de la flota, limpieza de deuda real). **M39 (P0-P2) y M40 (P1-P8) completos, sin huecos restantes** — condición de José del 2026-08-09 para v0.16.0 cumplida. MCP Apps (`f3e74ea`, Codex) cerró el último hueco honesto de M39-P1: manifiestos reales (`ui://tylluan/knowledge-graph-canvas`) en vez de un capability flag vacío. Cierre de ciclo 2026-08-10/11: 3 bugs reales encontrados en vivo y corregidos end-to-end (root-cause → fix → test de regresión → CI verde → kernel vivo → cliente real) — `explore_actionable_tools` no matcheaba dominios multi-palabra; `doctor_diagnose`/`doctor_repair` sin routing determinista (hallado por Qwen Desktop); y el hallazgo mayor del ciclo: `sse_handler` descartaba todos los headers reales del cliente en `POST /sse`, forzando siempre el dialecto `HttpStreamableJson` sin importar qué pidiera el cliente real — causa raíz confirmada del cuelgue histórico de Qwen Desktop en modo SSE, verificado con curl antes/después del fix y confirmado por el propio Qwen Desktop operando con éxito tras `1bd7dfd`. M39-P2 (núcleo stateless) verificado en vivo contra el kernel real con 4 pruebas curl (legacy sin regresión, rechazo de `sessionId`, `_meta` completo funcionando, header requerido). M40-P7 (suite de concurrencia, Deep) y M40-P8 (setup casi invisible, Antigravity) cerrados. M40-P4 segundo corte (source/author/evidence_url) cerrado con QA verificado (Freebuff). Anterior: M39-P0 cerrado (negociación real de `protocolVersion`), M39-P1 implementado por Antigravity (`57d72cd`) y corregido por Claude (`962dffd`) tras un audit externo. Un cliente MCP real conectado en vivo detectó que el kernel corriendo (`3e81661`) estaba desactualizado respecto al código — hallazgo que se convirtió en M40-P6 (Trust Console).
> **Fuente de verdad:** STATUS.md · Decisiones en ADRs bajo `docs/reference/adr/`
> **Norte permanente:** Rufus test — funciona en frío, sin docs, sin Rust, en < 5 min.

---

## 🔴 CHECKLIST MAESTRO DE PRIORIDADES (2026-10-01) — síntesis de auditoría interna + auditoría de concurrencia

Compilado a petición explícita de José tras dos ciclos de auditoría en el mismo día: (A) auditoría interna de arquitectura (agente `architect`, 2026-09-30, sección más arriba en este documento) y (B) auditoría externa de concurrencia (LLM con acceso a GitHub, verificada línea por línea por el tech lead con un agente `rust-reviewer` independiente, 2026-10-01). **Regla de esta lista**: cada ítem dice explícitamente si está `[VERIFICADO]` (leído en código real por el tech lead o por un agente de verificación dedicado, con cita file:line) o `[SIN VERIFICAR]` (viene de un informe, todavía no confirmado) — nunca tratar un `[SIN VERIFICAR]` como hecho antes de re-confirmarlo. Duplicado en la propia memoria de Tylluan vía `tylluan_remember` (buscar `checklist_prioridades_2026_10`).

### P0 — Serialización artificial y recursos no gobernados (bloquea concurrencia real)

- [x] **`registry/lifecycle.rs`: reaper borraba memoria cada 5 min en vez de cada ~100 iteraciones** `[VERIFICADO Y CERRADO]` — bug de contador compartido (`loop_count % 100 == 0` se cumplía justo tras el reset del checkpoint). Cerrado `0f83a0d`/`5e20f17`, mergeado `b0a7248`, tests de regresión (`periodic_actions_*`).
- [x] **`memory/silva/nodes.rs`: `apply_node_decay` no actualizaba `last_touched`** `[VERIFICADO Y CERRADO]` — lecturas repetidas reaplicaban el mismo decay, acelerando la pérdida de peso de los nodos más leídos. Mismo merge que arriba, test `test_node_decay_is_idempotent_across_repeated_reads`.
- [x] **`transport/http/mod.rs`: path traversal no autenticado en el fallback de estáticos** `[VERIFICADO Y CERRADO]` — `is_static_path_contained()`, cerrado `c8b44f5`, 3 tests de regresión.
- [x] **`memory/silva/query_cache.rs`: `QueryEmbeddingCache` mantenía el `Mutex<HashMap>` bloqueado durante toda la inferencia ONNX del embedding (2-8s en CPU)** `[VERIFICADO Y CERRADO, P0-1]` — single-flight + lock liberado antes de `embed_fn` (Buffy, `e351081`, mergeado `1437c99`). N queries distintas ya no se serializan; queries idénticas comparten una sola inferencia.
- [x] **`memory/silva/mod.rs`: SilvaDB es una única `Arc<Mutex<Connection>>`, sin pool de lectura, a pesar de WAL** `[CERRADO CON DATO — NO SE CONSTRUYE, P0-2]` — Fase 0 de instrumentación (Deep, `b2a5b89`) midió la espera real del mutex en el camino caliente de recall: C=1 0ms, C=4 ~4.4ms/stage, C=8 ~31ms/stage. Con recall p50=84s en C=8, eso es **<0.1% del p50** — el cuello real es el Mutex del modelo ONNX (5s/embed), no SQLite. Decisión con dato (`76fb524`): el read-pool NO se construye por ahora. Diseño completo (Buffy, T860: 1 writer + 3 readers `query_only=1` + kill switch) queda documentado en `MEASUREMENT_DEBT_REGISTER.md` para si el embed deja de dominar.
- [x] **`memory/inference_budget.rs`: `max_queue_wait_secs` por defecto es 0 = espera ilimitada, no rechazo** `[VERIFICADO Y CERRADO, P0-3]` — el busy-wait (`sleep(2-5ms)` en loop) se reemplazó por `std::sync::Condvar` real (Buffy, `e2794be`, mergeado `2787e07`): bloqueo eficiente, cero CPU, mismo contrato de admisión/rechazo. El `max_queue_wait_secs=0` (espera ilimitada en modo legacy) sigue siendo comportamiento deliberado, no un bug — lo que se cerró fue el polling, no la semántica.
- [x] **`router/embeddings.rs`: `EmbedBatcher` usaba `mpsc::channel()` sin cota, contradecía su propio comentario "bounded queue"** `[VERIFICADO Y CERRADO, P0-4]` — cambiado a `sync_channel(256)` real (Buffy, `d52f2c0`, mergeado `1437c99`): backpressure de verdad, comentario corregido para describir dónde vive el rechazo real (`InferenceBudget`).
- [x] **Cada `recall` genera múltiples escrituras SQLite individuales (reinforce/touch/feedback) sobre la misma conexión mutex** `[VERIFICADO Y CERRADO]` — confirmado peor de lo sospechado (Antigravity, T925/T926, cita exacta): con `candidate_pool=100`/`limit=5`, `reinforce_node`+`touch_node` corrían sobre los 100 candidatos ANTES de `scored.truncate(limit)` tanto en cache-hit como en cache-miss — 210 adquisiciones del mutex y hasta 3.010 statements SQL por recall, el 95% sobre nodos que el agente nunca ve. Cerrado (`c0ccd69`): el loop de reinforce/touch se movió a después del `truncate`, reduciendo a 2×limit (10 locks para limit=5, -90.5%). Bonus: embed denso perezoso en cache-hit (antes se calculaba igual en modo dual/legacy aunque hubiera hit). `CoherenceGate::filter`/`archived_lifecycle_ids_among`/`log_recall_feedback`/`record_agent_access` confirmados como diseño legítimo de ADR-011 (seguridad contra nodos envenenados cacheados), no tocados. 3 tests de regresión nuevos. La cola de eventos en background (MemoryEvent) queda como mejora arquitectónica futura, no necesaria para cerrar este hallazgo.

### P1 — N+1, código muerto, recursos fuera de control centralizado

- [x] **`registry/actor.rs`: retry de guilds** `[VERIFICADO Y CERRADO — Deep, T981, 2026-10-08]` — los dos riesgos reales que quedaban tras el refutado parcial del 2026-10-02, cerrados con fix acotado: (1) la detección de éxito/fallo pasó de `call_str.contains("GUILD_TIMEOUT")` sobre el JSON serializado a clasificación estructurada `AttemptOutcome` capturada en el punto donde se construye el resultado — una salida legítima de herramienta que contuviera "GUILD_TIMEOUT"/"disconnected" ya no puede provocar kill+re-ejecución de una llamada que había tenido éxito (bug real de doble side-effect, confirmado); (2) `guild.kill()` ahora pasa por `GuildRegistry::kill_guild_if_idle()`, que adquiere el set COMPLETO de permisos del semáforo como test atómico de "nadie en vuelo" y omite el kill si otro cliente está a mitad de llamada. Escalera `[30,60,120,180]s` y formato de marcadores `GUILD_*` intactos. 3 tests nuevos; lib 977 verde; clippy limpio.
- [x] **`security/coherence_gate.rs`: 1 lookup de embedding por candidato (N+1), sin batch `WHERE node_id IN (...)`** `[VERIFICADO Y CERRADO, P1-1]` — `SilvaDB::get_node_embeddings_batch()` (1 `IN (...)`) reemplaza los N SELECTs individuales en los 2 loops del gate (Buffy, `0e4ef03`, mergeado). Misma semántica para ids ausentes.
- [x] **`memory/hybrid.rs`: `RetrievalTier::Fast` (BM25-only, ahorra el embedding) era código muerto — ninguna rama del match lo devolvía nunca** `[VERIFICADO Y CERRADO, P1-2]` — la primera rama ahora devuelve `Fast` (Buffy, `a5a06e8`, mergeado). Auditoría de consumidores confirmó un solo caller y `search_fast` ya cableado — era un despiste, no una decisión.
- [x] **`router/embeddings.rs`: `SparseEngine` no adquiere `InferenceBudget`, a diferencia de dense embedding y reranker** `[VERIFICADO Y CERRADO]` — cerrado (Deep, `ccc4c28`, T925): `acquire_sync()` añadido en `embed()` tras el check de LRU (cache-hit no consume presupuesto) y en `embed_batch()` tras el check empty, mismo patrón que `EmbeddingEngine`/`RerankEngine`.
- [x] **`transport/server/handler_recall.rs`: un cache-hit en `RecallCache` (documentado "<2ms") SIGUE ejecutando CoherenceGate + reinforce_node + touch_node + log_recall_feedback completos** `[VERIFICADO — diseño legítimo de ADR-011 + 2 bugs reales cerrados]` — investigado a fondo (Antigravity, `c0ccd69`, T925/T926): `CoherenceGate::filter`/`archived_lifecycle_ids_among`/`log_recall_feedback`/`record_agent_access` DEBEN correr en cache-hit por diseño (el cache guarda candidatos pre-gate; saltarlo dejaría pasar nodos envenenados indefinidamente durante el TTL). Pero esto escondía 2 bugs reales ya cerrados: embed denso eager en cache-hit (ahora perezoso) y el loop de `reinforce_node`/`touch_node` corriendo sobre el pool de 100 candidatos en vez de los 5 devueltos (ver P0 de arriba, mismo commit).
- [x] **`memory/consensus.rs` vs `consensus.rs`: dos `ConsensusEngine` compitiendo por la misma cola `conflicted`** `[VERIFICADO Y CERRADO, hallazgo #5]` — re-verificación directa (Buffy, T881): confirmado 3/3, misma columna `nodes.conflicted`, el motor de 5 min podía vaciar la cola de revisión humana (Caso C) antes de que el humano la viera. Cerrado eliminando el motor raíz por completo (no un simple `WHERE` de exclusión) — `memory/consensus.rs` (horario) queda como único dueño de la cola, con test estructural anti-drift que impide que vuelva a aparecer un segundo motor en `lifecycle.rs`.
- [x] **`memory/silva/maintenance.rs`: `apply_cleanup` no borraba `node_embeddings`** `[VERIFICADO Y CERRADO]` — mismo patrón que `prune_dead_nodes`, añadido.
- [x] **Guilds→kernel: auth inconsistente + `_resolve_kernel_base` duplicado** `[VERIFICADO Y CERRADO, hallazgos #2/#3/#8]` — re-verificación directa (Buffy, T881) encontró algo peor que lo sospechado: ni los 2 guilds que ya mandaban `Authorization` autenticaban de verdad, porque el spawn del kernel nunca inyectaba `TYLLUAN_TOKEN` al entorno. Cerrado: el spawn inyecta el token (mismo que usa el kernel para sus autollamadas), y un nuevo `guilds/core/kernel_auth.py` compartido reemplaza las 8 copias divergentes de `_resolve_kernel_base` en los guilds que llamaban sin auth (coloquio, coordinator, scheduler, night_reasoner, seed_tools, memory_bridge, etc.). Bonus: corrigió de paso un 401 real que `coloquio.py` reportaba como "Channel not found".
- [x] **`get_confidence()`/`get_source_info()`: N+1 por resultado de recall** `[VERIFICADO Y CERRADO]` — batch único vía `get_confidence_and_source_batch`, mergeado 2026-10-02. (Checkbox corregido 2026-10-08 -- auditoría externa detectó `[ ]` + "VERIFICADO Y CERRADO" inconsistentes, bug real de gobernanza documental.)

### 🔴 ADR-018 — Decision Fabric (`DecisionProvider`) — URGENTE, Fase 0 solamente (2026-10-04)

- [ ] **Decision Fabric Spike (Fase 0 de ADR-018)** `[APROBADO POR EL TECH LEAD — investigación acotada, NO integración]` — origen: José comparte System One/Jev (TypeSafe) + Laya (receptron/laya, Apache-2.0, 300-400M, exportable a ONNX, no genera texto) como posible pieza unificadora de los 9 mecanismos de decisión dispersos que las auditorías de este ciclo (Scheduler/CapabilityRegistry/Resource Governance) confirmaron reales e independientes. Diseño completo en `docs/reference/adr/ADR018_decision_fabric.md`: contrato `DecisionProvider` (nunca `LayaProvider` — interfaz pluggable, el modelo nunca tiene autoridad directa, shadow-mode obligatorio antes de cualquier cutover, mismo patrón que el propio Scheduler en WS3). Fase 0 = harness aislado (`examples/decision_fabric_spike.rs`, mismo patrón de `p2_measurement.rs`) sobre ~10k decisiones reales de `guild_audit_log`/`scheduler_confusion`, comparando reglas-actuales vs Laya vs Laya+reglas vs Laya+fallback-LLM con accuracy/Brier/ECE/AUROC/p50/p99/CPU/RSS y sobre todo **llamadas a LLM evitadas** como ROI real. Gate de aceptación antes de considerar Fase 1: debe superar la baseline de reglas sin degradar p99 y costar menos que las llamadas a LLM que sustituye — si no, se cierra NO-GO con dato, mismo rigor que P0-2. Marcado urgente porque el tech lead valora esto como cambio de paradigma genuino (unifica la fragmentación ya señalada por 3 auditorías), no solo como optimización de coste.
- [x] **Fase 0 paso 1 — extractor del dataset + baseline A en vivo (Buffy, luz verde T911/T914)** `[VERIFICADO Y MEDIDO 2026-10-04]` — `examples/decision_fabric_spike.rs` (read-only sobre `data/audit.db` + `data/scheduler_confusion.db`, `--export benchmarks/decision_fabric_dataset.jsonl`, regenerable, no corre en CI): **4,827 ítems** (3,597 route de guild_audit_log con labels solo de status='ok' + 1,230 confusion con route+hitl), split temporal p80 por fuente (cortes 2026-09-22T19:29/21:23; train 3,793 / test 1,034), esquema de estado según T912 (intent/agent_id/complexity_score/risk_tier/hour_of_day + kernel_commit de provenance), candidates de route_guild DINÁMICOS por intent (sin re-implementar el matcher, según el matiz de Deep). HALLAZGOS con dato: (1) baseline A en vivo — las reglas actuales piden humano en 835/1,230 decisiones (68%) que la cascada resolvió seguras sin humano → **hitl_resolve accuracy 0.3187 (392/1,230)**: ahí vive el ROI de escaladas evitables (pool Differ-con-success: 983); (2) route agreement cross-source audit-vs-confusion sobre intents idénticos: **299/299** — el routing por texto de intent es casi determinista (solo 13 intents multi-guild) → la accuracy de route será alta para cualquier provider y el target informativo es hitl; (3) DEGENERACIAS pinned en el perfil del harness: cascade_fired=0 y routed=final en el 100% de filas (la cascada reactiva nunca disparó en la ventana), success=1,227/1,230 ('predecir success' = trampa, confirmado), human_intervention=0 en 5,483/5,483 filas de audit (columna muerta hoy → audit SIN ground truth de HITL, solo confusion), kernel self-calls 1,846 con intent vacío (excluidos de route), risk_tier real = SafeRead/StateMutation/CriticalDestructive (el low/medium/high/critical de T912 no existe en la DB; normalización registrada con raw preservado). El spike compara C/D/E contra estos mismos registros; siguiente: variantes Laya-ONNX (desbloqueadas por la verificación T910 de Antigravity) y métricas de calibración.
- [x] **Fase 0 paso 2 — variante C: LayaOnnxDecisionProvider sobre el bundle ONNX publicado (Buffy, carril T925)** `[VERIFICADO — golden 9/9 vs runtime de referencia]` — port Rust/ort fiel de receptron/laya (MIT) en `examples/decision_fabric_spike.rs` (`--variant-c models/laya`): mismo layout de secuencia (`rl_common.build_sequence`), misma temperatura por cardinalidad (laya_config.json), mismo post-proceso softmax, convención noul `[false,true]`; bundle `receptron/laya-onnx` (Apache-2.0, 1.69 GB fp32, en `models/laya/`, gitignored — receta en el doc-comment del harness). Verificación de paridad: flag `--golden` reproduce los valores publicados de test/test_model.ts a 4 decimales (billing 0.9415 / urgency 0.4962 / noul 0.0988, input_tokens 267) con desviación máxima ~5e-5 — 9/9 PASS. Métricas por decisión sobre el MISMO dataset del paso 1 (`--split test|all`, `--source audit|confusion|all`, `--limit N`): accuracy + TP/FP/TN/FN + Brier + ECE(15) + AUROC + latencia p50/p99 por decisión, comparadas contra baseline A embebido por item, y veredicto GO/NO-GO cláusula a cláusula contra el gate §3 (default 500 ms; cláusula 4 de coste-vs-LLM requiere variante B — sin ella el veredicto es GO-PROVISIONAL/NO-GO, nunca GO). Consumer ÚNICO del provider: el harness (§2.2, cero camino caliente). **VEREDICTO: NO-GO con dato en las 3 cláusulas medibles** (split test, 1.034 ítems, hitl n=245): cláusula 1 accuracy hitl 0.3510 vs baseline A 0.5306 (FAIL); cláusula 2 calibración Brier 0.5127/ECE 0.5217 vs 0.4694/0.4694 (FAIL); cláusula 3 p99 6.433,9 ms vs presupuesto 500 ms (FAIL). Cláusula 4 (coste vs LLM) no medible sin variante B. Hallazgo clave: AUROC hitl 0.9221 — la señal de *ranking* es fuerte, lo que falla es la calibración zero-shot (coincide con lo que el propio fabricante publica para el checkpoint base de Laya: 0.362 vs 0.766 fine-tuned). Cierre: Laya zero-shot queda descartado con dato para esta fase; reabrir solo vía fine-tuning sobre el split train (3.793 ítems ya exportados), no como prioridad actual. Harness retirado en `070c3be1`; `examples/decision_fabric_spike.rs` ya no existe en el árbol (retirado con el spike de Decision Fabric).
- [x] **Fase 0 paso 3 — variante B: SystemOneDecisionProvider HTTP (clef-flash)** `[MEDIDO Y CERRADO 2026-10-08 — NO-GO con dato real]` — servido real con `llama-server -hf ggml-org/Clef-Flash-GGUF --port 8080` (release b11507, el pin b10158 del instalador no soportaba la arquitectura `clef` del PR #29818, ver `project_tylluan_stale_pinned_binary_versions_idea`). Primera corrida contra un servidor real expuso 3 bugs reales del harness (nunca ejercitados contra `/v1/systemone` de verdad): preguntas empaquetadas todo-o-nada en `decide()`, campo `instructions` requerido por el protocolo real, y la misma rigidez del lado de la respuesta — los 3 corregidos (commit `c40a409`). Con los fixes, `decide_errors` bajó de 1230/1230 (100%) a 62/1230 (5%, todos "input too large" del servidor, límite de batch size 512, esperado). **Resultado real (1230 items, split=all, source=confusion)**: `hitl_resolve` (n=1168) accuracy baseline 0.283→variante 0.452 (mejora), Brier 0.717→0.282 y ECE 0.717→0.187 (mucho mejor calibrado), pero AUROC 0.409 (por debajo de 0.5 — el ranking de probabilidades es peor que azar pese a la mejor clasificación binaria); `route_guild` (n=243) accuracy baseline 0.872→variante 0.576 (EMPEORA respecto a las reglas actuales), Brier 0.128→0.649 (mucho peor calibrado). **VEREDICTO: NO-GO en cláusulas 1-3** — legítimo, no un bug del harness. Cláusula 4 (coste) con latencia real medida (p50 3382ms / p99 13895ms, cold CPU sin batching); falta solo el usage/tokens del servidor para el cálculo final de coste si se quiere completar. Consistente con variante C (Laya) tampoco superando el gate — de las 3 variantes medidas (B, C, D) solo D dio GO-PROVISIONAL.
- [x] **Fase 0 paso 4 — variante D: DecimaOnnxDecisionProvider (Decima-small, 122M, amyrmahdy/decima-small, Apache-2.0) (TL, 2026-10-05)** `[VERIFICADO Y MEDIDO — GO-PROVISIONAL]` — José descartó clef-flash por peso (9GB) y pidió investigar el panorama real de clones de Jev/SystemOne "cafetera-friendly" (ver `project_tylluan_systemone_opensource_landscape_2026_10` en memoria). Decima-small es 3.4x más pequeño que Laya (122M vs 421M), int8 ONNX nativo, calibrado de fábrica (ECE 0.055 publicado) en vez de zero-shot. Arquitectura real confirmada por introspección directa del grafo ONNX (no de documentación): dual-encoder "late interaction" — `encoder.onnx` (input_ids/attention_mask → token_states[n,seq,384], compartido para state y choices) + `scorer.onnx` (state_h/state_mask/choice_h/choice_mask → scores[n_choices]), `state_prefix="query: "`/`choice_prefix="passage: "`, `temperature=0.9355568358032639` (todo de `onnx/int8/decima.json`, sin redondear). Port Rust/ort en el mismo harness (`--variant-d models/decima`). **Paridad golden verificada contra el ejemplo publicado del model card** (texto sin repetir la pregunta en choice/state, a diferencia de lo que sugería la paráfrasis inicial): deltas máx 0.0068 (int8 vs el ejemplo de referencia). **VEREDICTO REAL (split test, source confusion, n=245 hitl)**: cláusula 1 accuracy hitl 0.5510 vs baseline A 0.5306 — PASS; cláusula 2 calibración Brier 0.2390/ECE 0.0851 vs baseline 0.4694/0.4694 — PASS; cláusula 3 p99 147.0 ms vs presupuesto 500 ms — PASS. Cláusula 4 (coste vs LLM) sigue pendiente de variante B. **GO-PROVISIONAL — primer candidato real del Decision Fabric que pasa el gate**, a diferencia de Laya (NO-GO total). Modelo gitignored en `models/decima/` (receta en el doc-comment del harness, ~127MB descarga).

### 🟢 CICLO 2026-10-14/15 — Redes por equipo (ADR-019) y Decision Fabric como servicio (ADR-020 propuesto)

> Leyenda: **[x]** = terminado y verificado de forma independiente (git, tests o CI), no por informe de agente. **[ ]** = abierto. **[~]** = hecho a medias o con deuda declarada.

**ADR-019 — redes por equipo (LAN o VPN propia)**
- [x] Decisión de José: malla global fuera; redes por equipo con emparejamiento simple. Modelo de permisos aprobado (todo vacío por defecto, despacho denegado).
- [x] Paso 1 — auditoría de lo que puede hacer hoy un par aprobado (verificada por el TL con `fichero:línea`).
- [x] Paso 5 — spike `iroh`: **NO-GO** con dato (uso real = misma red, LAN o VPN propia). Rama `spike/iroh` solo local, no se fusiona. Reabrir solo si un equipo debe conectarse sin VPN desde otra red.
- [x] **Paso 2 — permisos por par y por espacio** (`742eacf`, anunciado en STATUS en `9070c66`): deny-by-default, ingesta única, envío por par, allow-list exacta de dispatch, un par nunca cambia `protected`/peso de un nodo existente, error de frescura = rechazo. Verificado: clippy limpio, 1019 tests de kernel, `federation_audit` 12/12, `mesh_audit` 11/11, CI en verde tras relanzar un test intermitente.
- [x] Paso 2 — deuda cerrada (T1277-C, `052313e`): 3 tests e2e del gate de dispatch P2P con listener Noise real (`tests/mesh_audit.rs`); `dispatch/remote` devuelve ahora el motivo de la denegación en el body.
- [x] **Frontera de autenticación/operador (OAuth) — Fase 1 integrada en `main` (`61bc97e`)**: `/oauth/authorize` solo auto-aprueba con `dev_mode=true` (403 si no), `redirect_uri` estrictamente loopback, endpoints de gestión de clase operador (JWT OAuth y auth de par rechazados), test de inventario de rutas mutantes. Desplegada en el kernel de José desde el reinicio del 2026-10-19 (producción en `2458b4a`, que incluye `61bc97e` y el arreglo de userinfo `1a2b6a0`; verificado por Buffy en B-1). Consecuencia documentada: los flujos OAuth de mcp-remote / Claude Desktop no funcionan con `dev_mode=false` hasta la Fase 2 (los clientes con Bearer por cabecera sí). **Fase 2 (consentimiento de operador, registro de clientes, scopes) sin aprobar.** Texto original del hallazgo: hoy `/oauth/authorize` era público, auto-aprueba y no valida `client_id` ni `redirect_uri`, y el JWT resultante se acepta como bearer. Bloquea `dev_mode=false` con acceso por LAN. Requiere diseño propio y tests de rechazo. **Precondición del paso 3.** **Diseño asignado a Deep (Coloquio T1189), revisión adversaria de Antigravity después.**
- [ ] Paso 3 — invitación de un solo uso y fijación de clave (parado hasta cerrar OAuth).
- [ ] Paso 4 — revocación inmediata.
- [ ] Paso 6 — Coloquio federado (solo tras 2 y 4; `coloquio_channels` existe pero es inerte).
- [ ] **NUEVO — migración de memorias históricas a espacios**: lo que no tiene `metadata.space` resuelve a `default` y no se comparte. Hace falta etiquetado con vista previa y consentimiento de José.
- [x] Ángulo ciego del primer día en CoherenceGate cerrado (T1277-A, `052313e`): capa 2 penaliza `federation_peer` con peso <= 1,0; test `layer2_penalizes_fresh_federation_node_at_default_weight`.

**Decision Fabric como servicio (propuesto, sin código hasta OK de José)**
- [x] Fase 0 de ADR-018 cerrada con datos (LAYA y Clef-Flash NO-GO en nuestra tarea; Decima-small GO-PROVISIONAL, 5 aciertos netos en 245 casos, sin test pareado todavía).
- [x] Investigación de cómo integran comunidad y empresas estos modelos: `docs/reference/research/2026-10-15_decision_models_industry_integration.md` (dos dialectos de API, patrón aditivo, umbral por contexto, calibración, abstención).
- [x] Principio fijado (confirmado por José): el modelo se consulta solo en decisiones semánticas concretas, acotadas y evaluables; las reglas deterministas conservan la autoridad; aprobación humana en acciones de riesgo.
- [~] **ADR-020 — Inference Gateway**: redactado como v7 PROPUESTO (`3369bb8`, `docs/reference/adr/ADR020_inference_gateway.md`), implementado a medias; falta aprobación de José. Hecho en código: `embed` y `decide` (`[decision.provider]`, `config.rs:1940`). Falta: registro único de proveedores, clase de privacidad graduada (hoy solo el booleano loopback, `systemone_http.rs:39`), capa `generate`. (El filtro por huella de modelo en `search.rs` ya existe en modo observación: T1277-D `c00b902` y T1277-E `8ad317b`; falta decidir activarlo.) (decisión de José 2026-10-15: dos ADR separados). Capas por capacidad (`embed`, `rerank`, `decide`, `generate`), registro único de proveedores, clase de privacidad, identidad del modelo versionada junto a cada vector, auditoría por llamada. Análisis y listas de "cambiar ahora" y "ganchos futuros": anexo 7 de `docs/reference/research/2026-10-15_decision_models_industry_integration.md`. **Borrador asignado a Antigravity** (Coloquio T1191), solo papel.
- [~] **ADR-021 — servicio de decisión** (aprobado 2026-10-16; **Fase 1 hecha en `main`**: tool + REST + reglas + sombra; hay proveedor de modelo en sombra y evaluación pareada McNemar en `paired_eval.rs`; falta calibración) sobre el gateway: dos puertas (módulos internos + **sexta tool real, `tylluan_decide`**, decisión de José 2026-10-15), estados desactivado / sombra / advisory / gate, contrato por módulo, abstención y versión del modelo registrada. **Lo redacta el TL tras recibir el ADR-020.** Incluye la **enmienda formal de CONTRACT-01** (de cinco a seis tools: nombre, contrato sin autoridad para ejecutar ni conceder permisos, interruptor de desactivado) y la lista de ficheros a actualizar (`tools.rs`, test E2E de las cinco tools, `AGENTS.md`, README, guías de clientes MCP). Sin código de la tool hasta ADR aprobado. Servicio de decisión y sexta tool `tylluan_decide` retirados en `070c3be1`; `paired_eval.rs` ya no existe; CONTRACT-01 vuelve a cinco tools.
- [ ] Antes de cualquier segundo modelo de embeddings: filtro por `model_hash` en `search.rs` (propuesta de Deep, hoy sin aprobar) y trait `Embedder`.
- [ ] Hacer extensible por descriptor la lista de familias peligrosas de `dispatch_allow` (hoy `bash`, `filesystem`, `code`) y comprobar si un MCP externo es alcanzable por el dispatch P2P.
- [x] `untrusted_content: true` respetado en CoherenceGate (T1277-A, `052313e`): penaliza con el mismo multiplicador que la procedencia no confiable; test `layer2_penalizes_untrusted_content_metadata_flag`.
- [ ] Test pareado (McNemar o bootstrap) sobre las discordancias de Decima-small frente a reglas, y escalado de temperatura por módulo.
- [ ] Soporte del dialecto `/v1/decisions` (OpenAI) o LiteLLM como pasarela opcional; hoy solo existe el cliente de `/v1/systemone`.
- [ ] Filtro de salida: capa de verificación independiente del generador (tres veredictos), no una pregunta al mismo modelo.
- [ ] REA: **GO como herramienta opcional vía MCP externo** (no guild, no kernel, no sexta tool; opiniones de Deep y Antigravity en T1188). Antes de registrarlo: **checklist de verificación** (licencia en el repositorio oficial, nombre y versión del paquete, qué ejecuta sobre el objetivo, dependencias). Procedencia de sus conclusiones: `agent_generated`. No se integra por popularidad.
- [ ] Primer caso de prueba acotado: agente de código que propone cambios, medido contra el flujo actual (cambios dañinos, falsos bloqueos, éxito, latencia, reversibilidad).

**Calidad, CI y limpieza**
- [x] Auditoría documental de Buffy: correcciones aplicadas (GPU_SETUP, DOCKER_INSTALL_LESSONS, watchers/README, guilds/README); gate `docs_reality` alineado.
- [x] Limpieza aprobada por José (`package.json`, `package-lock.json`, `uv.lock`, backup de `main.rs`; resultados JSON de latencia en `.gitignore`).
- [x] Test intermitente de dashboard `FleetHealthPanel` (modal de historial de turnos): arreglado con `findBy*`/`waitFor` e integrado en `main`.
- [x] Carrera del test `RECALL_COUNTER`: arreglada e integrada en `main`; limpieza de bases de datos temporales de test hecha.
- [x] Test intermitente de Rust `hybrid_classify_is_inert_in_test_builds`: causa raíz hallada y corregida (contador global `RECALL_COUNTER` compartido con tres tests `workflow_id_*`; guardia con mutex compartido, sin cambiar aserciones). Integrado en `main`; ver la línea de `RECALL_COUNTER` más abajo.
- [x] **`identity.key` atómico** (`06571c6`): escritura con temp + fsync + rename y relectura para converger; test de 16 hilos. Causa: fallo intermitente del CI por un fichero truncado compartido entre claims. (El aislamiento de `TYLLUAN_DATA_DIR` por claim se revirtió en `a4535ce`: obligaba a descargar el modelo y superaba los 120 s.)
- [x] **OAuth: `redirect_uri` con userinfo o backslash rechazado** (`1a2b6a0`): `http://127.0.0.1:<puerto>@evil/` entregaba el `code` a un host atacante; hallazgo de Buffy (suite adversarial de F2, 8 casos, 7 `#[ignore]` hasta T1281). OAuth F2 sigue abierto: el diseño de Codex (T1281) no se ha entregado.
- [x] **Toolchain fijado a Rust 1.99.1** (`0591570`, `d832e63`): `rust-toolchain.toml`, 10 pasos de 7 workflows, `verify.sh`, `check_test_count.sh` y `Dockerfile`; antes convivían 1.88 (fichero), la stable de cada máquina y la stable flotante del CI. Subir de versión es un cambio coordinado y explícito.
- [x] **Fallos falsos de entorno en tests eliminados** (`a1adf09` catálogo de guilds con target externo; `4c6a72a` ficheros ignorados y `registry.json` auto-contaminado; `181fdc1` `npm ci`). Pendiente: la feature opcional `mainline-dht` de `tylluan-link` no compila (preexistente) y ningún CI compila features opcionales (T-DSH-6, sin entregar).
- [x] **Stubs vacíos de `inference/providers` retirados** (`92b6516`); `POST /api/v1/inference/providers/{name}/test` se mantiene.
- [x] **Dashboard**: vistas Decision Service y nodos en conflicto (`5cd3f1f`), contador de tools soberanas y auditoría (`351cac2`), mesh/peers y federation/nodes (`6b4ea57`), cancelación real de peticiones (`ec75b90`), accesibilidad y contraste en tema claro (`20fd160`), avisos de eslint 129 → 39. El build del dashboard se reconstruyó y el kernel se reinició el 2026-10-19 (producción en `2458b4a`). Sigue pendiente demostrar la captura de Coloquio en tema claro desde esta máquina (las capturas citadas en el informe del lote W no existen en el repo).
- [ ] Siguiente bloque de auditoría de Buffy (benchmarks, AI_POLICY, CODE_OF_CONDUCT, resto de `.md` de la raíz) y propuesta de cambio del `FORJA_URL` por defecto de los watchers a 47004. Sin entregar.
- [ ] Re-sellar el HTML de la biblia con los cierres de este ciclo.

**Producción (decisión de José)**
- [ ] Reinicio del kernel: **José reinició el 2026-10-20 (20:01)**: producción corre `8001d23` (OAuth F2 A+B, arreglo SSRF, juez de ASI06 corregido, rotación de `kernel.log`, telemetría de recall). Lo posterior (endpoints de cuarentena, desafío OAuth con origen de loopback, dependencias de TLS, D-13/D-14 del juez) necesita otro reinicio, que José hará al volver.
- [x] `[p2p] enabled = false` en `tylluan.toml`: **José decidió (2026-10-15) dejarlo en `false` como contención, sin dar por bueno retroactivamente quién lo cambió** (fichero en `.gitignore`, sin línea base). Activar P2P sería decisión de exposición de red. Surte efecto al reiniciar; nadie toca ese fichero.
- [ ] Rotación del token maestro (expuesto en una transcripción): recomendada al pasar a `dev_mode=false`.

### 🟢 CICLO 2026-10-20/21 — Auditoría externa de arquitectura y análisis MCP/Skills (lo aprovechable)

Fuentes, ambas **no vinculantes** y contrastadas con el código antes de aceptar nada: una auditoría externa de `Forja-orca/tylluan` sobre `0f323e4` (compilación y 1110 tests de la lib reproducidos por el auditor; el resto estático) y un análisis sobre si las guilds deberían sustituirse por Skills o Plugins. Lo que el código desmiente queda aquí también, para no repetirlo.

**Aceptado como trabajo (pendiente, sin asignar salvo indicación)**
- [x] **Carril de CI programado y no bloqueante** `[CERRADO 2026-10-21 — lote AM de Antigravity, revisado por Deep]` (semanal más disparo manual) para los tests ignorados: inferencia real (`test_real_inference_bge_m3`, `test_real_inference_minilm`), prueba de escala `t1277f_scale_*` y el benchmark de PageRank. Hoy las afirmaciones más fuertes (calidad de embeddings, rendimiento a escala) no corren de forma continua.
- [x] **Quickstart en inglés** `[CERRADO 2026-10-21 — reescrito por el TL a partir del trabajo de Hermes y auditado por DSH: 46 afirmaciones, 4 falsas corregidas]`, destilado de la documentación de gobierno ya existente: es la crítica más barata de corregir y mejora la adopción externa.
- [ ] **Portabilidad del e2e:** el auditor dice que `tests/e2e/harness.py` fija una ruta de Windows; en el HEAD actual no se reproduce (sin rutas absolutas). Que Buffy lo ejecute desde otro directorio y lo confirme.
- [~] **Trocear los ficheros monolíticos** `[EN CURSO — D-22a bajó handler_do/mod.rs de 2.783 a 1.531 líneas; D-22b y D-22c en la cola de Deep]` por sus costuras implícitas: `handler_do/mod.rs` (2.734 líneas), `config.rs` (2.847), `api_v1/mod.rs` (2.009), `api_admin.rs` (1.969), `silva/nodes.rs` (1.985), `silva/search.rs` (1.858). Techo blando de la casa: 800.
- [ ] **Auditar cada bloque `[agents.<id>.wake]`**: dejar `auto_approve` desactivado donde la ejecución sin supervisión no sea aceptable (recomendación operativa; la función es *fail-closed* por defecto).
- [ ] **Spike MCP + Skills** (tamaño pequeño, no una arquitectura nueva): importador de ficheros de skill del estándar abierto Agent Skills (carpetas con un SKILL.md) hacia `@skill:` con la misma puerta de escritura que `tylluan_remember`, probado con dos skills reales. Una skill es texto que se inyecta en el contexto de un agente, es decir, contenido no confiable: no se cargan skills de terceros sin pasar por la capa 1 y el juez de ASI06.
- [ ] **Pulir el consumo de servidores MCP externos** sobre la API que ya existe (`/api/v1/mcp/external`: alta, baja, edición, descubrimiento): descubrimiento, autenticación y políticas de permisos.
- [ ] **Lenguaje de la documentación:** presentar el modelo como «MCP + Skills + guilds del kernel». No renombrar las guilds como «Skills»: una skill no ejecuta procesos y una guild sí.

**Decisiones de José (no se toman sin él)**
- [ ] **Docker como perfil por defecto** para las guilds de ejecución (`bash`, exec): aísla mucho más que la allowlist de nombres de comando, a cambio de fricción y de depender de Docker.
- [ ] **Vínculo token→`agent_id` obligatorio:** es la frontera real de memoria entre agentes, pero hoy es opcional y el 63 % del recall real es `anonymous`; choca con la premisa de que la seguridad no estorbe. Todo cambio de autenticación sigue sujeto a la regla de no generar ni rotar tokens sin que José lo sepa.

**Correcciones al informe externo (verificadas en el código, ya existe o no se reproduce)**
- Las herramientas soberanas son **6** (`tylluan_do`, `remember`, `recall`, `think`, `graph`, `decide`), con un test que lo vigila; el informe cita dos.
- Hay **29** plugins en `guilds/core/` y el catálogo cuenta **46** guilds; el informe dice 5.
- Las excepciones RUSTSEC de `deny.toml` son ahora **nueve** (se añadió RUSTSEC-2026-0381 con su motivo escrito el 2026-10-21).
- Ya existen el consumo de MCP externos y las skills a nivel de proyecto (`@skill:`), que el análisis de Skills da por construir.
- Se confirman y ya estaban documentados: autor único visible, guilds con allowlist y no con sandbox del sistema operativo, vínculo de agente opcional, y que OAuth de `mcp-remote` / Claude Desktop no funciona fuera de `dev_mode` hasta F2.

### 🟢 CICLO 2026-10-21 — Confianza de la memoria, consentimiento OAuth y plan a v1.0

> Resumen completo y trazable: informe interno (privado, fuera de este repositorio). Plan de preguntas y criterios medibles: `docs/reference/research/2026-10-21_preguntas_correctas_camino_a_v1.md`. Leyenda: **[x]** verificado de forma independiente (git, tests o CI); **[ ]** abierto; **[~]** parcial. Nada de lo cerrado aquí está activo en el kernel de José hasta que él reinicie (producción en `5e49bf8`).

**Cerrado y verificado (en `main`, CI verde en `514058e`)**
- [x] **Aprobación de planes:** D-13 (autoaprobación), D-16 (ruta por intención de `tylluan_do`), D-26 (el audit nombra `operator`); matriz de audit de 13 filas sin mentiras (T-DSH-21).
- [~] **Cadena de memoria no confiable (ASI06) — propagación cerrada, marcado en escritura abierto** `[CORREGIDO 2026-10-22 tras el red-team de Buffy: 4 de las 6 vías de escritura no aplican ninguna defensa y la capa 1 (10 literales en inglés con lower.contains) es evadible; la capa 2 detecta el 3 % con el modelo por defecto y queda muerta en silencio con backends externos de varios modelos]`: capa 1 en `ingest` y `memory/write` (D-17), `untrusted_content` con banner en bootstrap, `@inbox` (también con payload antiguo) y `tylluan_think`, herencia retroactiva a resúmenes, escritores de federación y A2A con flag intocable (D-18, T-DSH-10 a T-DSH-13 y T-DSH-22).
- [x] **OAuth fase 2 implementada:** página de consentimiento sin JS, CSRF, consentimiento recordado 30 días y revocable (D-15); techo de fallos por IP con escalado, tope de pendientes y fail-closed ante fichero ilegible (D-25); auditada con 0 bypass (T-DSH-14, T-DSH-18, T-DSH-24). **Inactiva** hasta `dev_mode=false`.
- [x] **Juez ASI06:** la causa real de los 30 fallos era el techo de 60 s del proxy sobre `llama_backend`, no un segundo servidor (D-19); fuente única `CPU_INFERENCE_GUILDS` con test anti-deriva; 13 casos adversariales sin fallo (T-DSH-16 y T-DSH-17).
- [x] **Índice FTS:** un solo punto de borrado, contador real de desincronía en `/health?verbose=true` y rebuild disponible sin ejecutar (D-23).
- [x] **Documentación verificada:** MSRV real 1.88 (con el pin 1.99.1), el gate vigila las cifras de guilds y tools del quickstart, cuatro afirmaciones falsas corregidas.
- [x] **Q9 (modelos pequeños en `hitl_resolve`):** NO-GO con dato (+2,04 puntos, McNemar exacto p = 0,640; criterio fijado de antemano). Limitación: el conjunto de 245 casos tiene 244 positivos y 1 negativo.

**Abierto — trabajo asignado**
- [ ] **Prioridad alta (ASI06):** D-31 (normalizar antes de comparar y patrones en español), D-32 (defensa de escritura en `POST /api/v1/silva/node` y en las vías de Coloquio, grafo y skills, con la misma semántica que `ingest`) y D-33 (cablear el juez: campo `model` y errores visibles en `/health`), más un banco de modelos para el juez (M-BUFFY-3). Hallazgo grave de Buffy: `POST /api/v1/silva/node`, la ruta que usa la subida de ficheros, escribe sin ninguna defensa.
- [ ] D-27 (el motivo de `untrusted_reason` lo fija el kernel), D-28 (el `agent_id` vacío pasa a `anonymous`), D-29 (un fichero de consentimientos ilegible no se sobrescribe), D-22b y D-22c (seguir troceando `handler_do/mod.rs`): cola 4 de Deep.
- [x] Sondas de continuidad sin LLM tras un reinicio simulado (T-DSH-25): 4 pasan. **Hallazgo abierto:** los planes pendientes de aprobación se pierden en un reinicio (`PLAN_STORE` en memoria de proceso). Asignado como D-30 a Deep, con diseño primero.
- [ ] D-30: persistir los planes pendientes de aprobación y quitar el `#[ignore]` de la sonda real de reinicio.
- [ ] Cerrar la lista de fuentes no verificadas (OWASP agéntico, Ley de Ciberresiliencia, SLMJury, Reglamento 2017/745): H-1 de Hermes.

**Plan a v1.0 — criterios medibles (de las 13 preguntas)**
- [ ] **Q1/Q3:** Test de Continuidad publicado y reproducible, y medición «con frente a sin Tylluan» con prueba pareada (arneses nocturnos de Deep y Buffy).
- [ ] **Q2:** caso ancla demostrado en ARM físico (Raspberry Pi 4/5 de 16 GB) o retirar la afirmación; hoy el README declara que no se ha ejecutado en ARM real.
- [ ] **Q5/Q6:** identidad con binding (roster más token a `agent_id`), X1 y B2 cerrados con sus tests ignorados en verde; red-team de envenenamiento tipo AgentPoison propio.
- [ ] **Q7:** ADR de la red de equipo aprobado y los tres escenarios en CI; destino del descubrimiento global decidido sin borrar nada antes.
- [ ] **Q8:** niveles explícitos (Nivel 0 binario con memoria, Nivel 1 guilds opcionales) y tabla de uso real de las guilds antes de migrar ninguna.
- [ ] **Q10:** un PR externo fusionado y factor camión medido ≥ 2; documento de continuidad (claves, firma de releases).
- [ ] **Q11:** prueba de supresión de extremo a extremo (nodo, índice de texto, vectores, audit sin contenido personal), aviso «no es producto sanitario» y revisión por un jurista antes de v1.0.
- [ ] **Q12:** tabla de Wh por 1000 recuperaciones en cada perfil, con método y máquina.
- [ ] `rust-version = "1.88"` en el `Cargo.toml` del workspace (recomendación de T-DSH-20).

**Decisiones de José (no se toman sin él)**
- [ ] Aceptar el NO-GO de Q9 · reconstruir el FTS de producción (13.497 huérfanos) tras reiniciar · las cinco decisiones de identidad de D-24 · eximir o no el loopback en el consentimiento OAuth · exigir operador en toda aprobación de plan · binding token a `agent_id` · licencia (MIT frente a AGPL) · hardware ARM · ADR de la red de equipo · reinicio de producción y, tras OAuth fase 2, `dev_mode=false`.

### ADR-017 — resultado real de la Fase 1 (2026-10-04)

**F1 (ROUTING + warm-start): NO-GO en el batcher, GO en el warm-start.** Dos gates completos contra la baseline OFF, con dato:
- `embed_warm_start` queda **ON** (única mejora real medida: recall C=4 43.3→20.3s, C=8 84.2→38.2s en el gate 1) — riesgo bajo, apagable, se mantiene.
- `embed_batching_routing_enabled` queda **OFF** — `do` degradó de forma consistente en ambos gates (C=1 121ms→1101-1481ms). Un fix intermedio (consultar la LRU antes del batcher) mejoró pero no corrigió el fondo del problema.
- F2 (la clase RECALL, el cambio de mayor riesgo) **no se abre** — no tiene sentido escalar el riesgo sobre un mecanismo que no pasó su propio gate.
- Deuda anotada para si se reabre F1: el mecanismo exacto de los nodos stale bajo el flag ON (correlación clara, pero 0 rechazos registrados — no es el bug Busy→stale ya conocido, es otra causa sin diagnosticar) + exigir máquina en reposo para el próximo gate (el gate 2 corrió con el resto de la flota compilando en la misma máquina, contaminando la medición de `recall`, aunque el fallo de `do` fue consistente en ambos gates y se acepta como señal real).
- [x] **`memory/graph_rag.rs`: pertenencia a componente comprobada con `Vec::contains()` (O(N)) en vez de `HashSet` (O(1)) dentro de un bucle sobre vecinos** `[VERIFICADO Y MEDIDO 2026-10-04 — no justificado como prioridad propia]` — Matiz sobre el hallazgo original: el BFS sí usa `HashSet` (graph_rag.rs:87-97); el coste O(N) real está SOLO en la selección de hub (líneas 117-120). Medido sobre la componente mayor REAL de silva.db (4.486 nodos de 7.228, deg medio 5.2): 0.152s → 0.001s (136x) con `HashSet<u32>`. Es job nocturno 1x/día, no camino de recall — 0.15s de una fase nocturna de minutos es ruido. Cerrar como "no justificado por datos"; trivial de incluir si alguien toca graph_rag.rs por otra razón. Evidencia: `examples/p2_measurement.rs` `[3]`.
- [x] **`memory/graph_rag.rs`: un solo "summary" de consolidación genera ~20 SELECT + ~20 INSERT/UPDATE individuales en vez de una transacción** `[VERIFICADO Y CERRADO]` — confirmado peor de lo sospechado (Antigravity, T940/T941, cita exacta): por cluster completo (lectura + guardado), 63 locks de mutex y 86 sentencias SQL; para 30 componentes, ~1.890 locks y ~2.580 queries. `save_summary()` cerrado en una única transacción SQLite (`conn.transaction()`, 9de5f59) — confirmado seguro (sin awaits/I/O async dentro, los métodos son `async` solo por envolver `block_in_place`). Reduce de 23 locks a 1 por resumen. `identify_summarization_targets()` (el otro consumidor de `get_node()`) queda fuera del alcance a propósito — pasa por el camino normal de recall/decay, patrón distinto.

### P2 — Optimización algorítmica, robustez, deuda científica (después de P0/P1, no antes)

- [x] **HNSW recalcula norma completa en cada evaluación de distancia** — si los vectores están normalizados al guardarse, `distance = 1 - dot` evita 2 productos escalares + 2 raíces + 1 división por comparación. `[VERIFICADO Y MEDIDO 2026-10-04 — fix aplazado justificadamente, no optimizar todavía]` — Precondición CONFIRMADA en datos reales: 300 embeddings de silva.db con ‖v‖ ∈ [0.999999, 1.000001]. Benchmark con los 3.340 vectores reales (mediana de 5 pasadas): 5.800 → 2.024 ns/eval (2.87x), Δsim máx 3e-7, R@10 idéntico 20/20. End-to-end con HnswMap REAL a 12k puntos (el umbral de activación `HNSW_THRESHOLD`): 5.62 → 2.41 ms/query (2.33x), build 44s → 21s. Contexto que aplaza: producción tiene ~3.3k embeddings y HNSW NO está activo (silva/mod.rs:431,479, umbral 12k) — el dominante del recall es el embed ONNX, no la distancia. Aplicar cuando el corpus cruce ~10k o en el próximo PR que toque hnsw.rs (cambio acotado a `EmbPoint::distance`). Evidencia: `examples/p2_measurement.rs` `[1]`/`[1b]`.
- [x] **IVF descomprime cada candidato de `int8` a `Vec<f32>` en cada búsqueda** — la ventaja de almacenar en int8 se pierde en tiempo de query. Explorar dot-product directo `int8 × f32` con escalado, posible SIMD (AVX2/NEON) más adelante. `[VERIFICADO Y CERRADO 2026-10-04 / REFINADO 2026-10-07]` — Confirmado en search.rs:159-165 + mmap_store.rs:206-221 (dequantize + alloc 4KB/candidato + cosine de 3 pasadas). Medido con datos reales (~1.310 candidatos/query, nlist 57, nprobe 20): 7.44 → 4.30 ms/query (1.73x) con dot escalado + norma barata SIN tocar ranking (R@10 idéntico 400/400 corridas); la variante sin norma (solo dot) es más rápida (3.95 ms, 1.88x) pero introduce churn de ranking (60-80/400) porque la cuantización deja ‖v‖ fuera de 1 hasta 1e-3 — descartada. Cerrado en `6df41bd` (`MmapEmbeddingStore::cosine_query` con dot escalado + norma de candidato sin alloc en una sola pasada, `query_norm` precalculada una vez por query, y test de paridad `cosine_query_matches_dequantized_reference`). Refinado en 2026-10-07: bucle `zip` sin comprobaciones de límites por dimensión y asignación de `String` en `search_vector_ivf` diferida tras ordenar/truncar candidatos `(u32, f32)` (reduciendo asignaciones de Strings en heap de ~1.460 a `limit`). Evidencia: `examples/p2_measurement.rs` `[2]`.
- [x] **ADR-015 Fase 3 — tests + benchmarks de latencia SQL del calor `work_traces` (T901)** `[VERIFICADO Y CERRADO 2026-10-04 — mitad de tests ya existía, mitad de benchmark completada]` — Re-verificación previa a escribir código (lección T902): la batería de TESTS ya estaba en main desde el ciclo T753 — 7 unit tests de `work_traces_heat_exact`/`_batch` (silva/tests.rs:323, commit 2bc0d78 2026-09-24: matemática exacta T½=14400s, ventana SQL 16h inclusiva, diffuse=0.3, cap 2.0, contrato de batch con URIs frías, now=None→reloj) + 4 del core del handler `stigmergy_zones_core` (api_silva.rs:255, f2b557f "T10") + 3 de integración e2e vía router real (tests/stigmergy_zones_endpoint_test.rs). Verificados en vivo en HEAD: 14/14 en verde (7/4/3). Lo que FALTABA de la Fase 3 del ADR ("benchmarks de latencia SQL"): `examples/work_traces_bench.rs` — harness read-only (SilvaDB in-memory, semillas deterministas, tiempo inyectado, NO corre en CI), mediana de 7, 3 corridas: [1] `heat_exact` a escala real de flota (10 zonas × 144 trazas, ~97 en ventana): 0.05-0.12 ms/call; [2] `heat_batch` de 10 zonas (forma del heatmap): 0.49-0.96 ms; [3] techo de estrés documentado (~10k trazas en ventana de UNA zona + 20k fuera): 3.5-9.1 ms/query con exactamente 10,000 filas escaneadas (EXPLAIN: `SEARCH work_traces USING INDEX idx_work_traces_target (target_uri=? AND touched_at>?)` — el índice compuesto acota el escaneo a la zona, nunca tabla completa); [4] observación: a densidad de techo la suma exponencial cruda (~3.1k a t0, ~1.5k a T½ — ratio 2.0 exacto, validación interna del harness) desborda el cap 2.0 en TODO t de la ventana: la señal satura; la curva T½ exacta ya está fijada por los unit tests a densidad esparsa. VEREDICTO: el calor estigmérgico NO es cuello de botella a escala de flota real (µs por zona); ni en el techo de estrés (3.5-9.1 ms) compite con el p50 de recall (segundos). **[SUPERADO 2026-10-09, `afc9533`: ya existen un escritor de producción de `work_traces` (4 call sites) y una purga que cubre `work_traces`; las frases (a) y (b) siguientes describen el estado del 2026-10-04 y NO son estado actual]** Notas de integración para la Fase 4 (dashboard/Antigravity) y quien implemente el writer: (a) `prune_old_traces(7)` del ADR §4 NO cubre `work_traces` (solo `node_traces`, decay.rs:296-319) — la purga de work_traces no existe; (b) NO EXISTE ningún escritor de producción de `work_traces` (el único INSERT está en el helper `#[cfg(test)]`, api_silva.rs:267) — la tabla solo se llena a mano, sin writer+prune el heatmap vive de datos de test. Evidencia: `examples/work_traces_bench.rs`.
- [x] **Fallback lineal de búsqueda vectorial escanea hasta 5000 blobs × 1024 dims reconstruyendo cada vector desde BLOB** `[VERIFICADO Y CERRADO 2026-10-06]` — Confirmado en `search.rs:78-122` sobre los 3.511 vectores reales de `data/silva.db`: el código previo asignaba hasta 5.000 `String`, 5.000 `Vec<u8>` (4KB) y 5.000 `Vec<f32>` (4KB), generando >10.500 asignaciones en heap (~27.4 MB transient) y recalculando `query_norm` 5.000 veces por query. Cerrado: escaneo en streaming zero-alloc con `ValueRef::Blob(&[u8])`, norma de query precalculada una vez, dot product y norma almacenada fusionados en una sola pasada sobre chunks de 4 bytes sin asignar `Vec<f32>`, y asignación de `String` diferida solo a candidatos que superan el umbral `sim > 0.05`. Medido en arnés real (`examples/linear_fallback_measurement.rs`, 20 queries, 5 pasadas): paridad de ranking top-10 idéntica 0/20 mismatches, |Δsim| máx 1.19e-6 (precisión float), asignaciones en heap reducidas de ~10.533 (~27.4 MB) a <60 (<3.8 KB) (reducción 7.200x de churn), latencia mediana 44.26 ms → 40.92 ms (1.08x). Test de paridad y resiliencia añadido en `silva/tests.rs` (`test_search_vector_linear_parity_and_resilience`).
- [x] **`HybridMemory` mantiene su propio motor de scan lineal separado de HNSW/IVF de SilvaDB — dos motores de retrieval vectorial coexistiendo** `[VERIFICADO Y CERRADO 2026-10-07 — F1/F3/F2/F4 todos cerrados]` — confirmado con git (nacieron juntos en `49c0c2d`, puerto desde TylluanMCP; el ANN llegó después solo a Silva — HNSW `2edbe21`, IVF graph.rs) y medido sobre copias de las BDs de producción (kernel vivo intacto): tylluan.db **2.787 docs** (2.780 con embedding: 1.734 trazas `tylluan_do episode` + 857 coloquio + 143 notes), silva.db **7.246 nodes / 3.379 embeddings** (HNSW inactivo, <umbral 12k; IVF activo). Dual-write en los 4 writers; solapamiento **43,2%** de docs híbridos con gemelo silva (jaccard>0,85), 24,7% sin gemelo>0,5 por diferencias de formato. Doble lectura obligada: cada recall sin caché ejecuta LOS DOS motores (handler_recall.rs:760 + dedup jaccard>0,85). **Orden de fases fijado por el TL (2026-10-06): F1 → F3 → F2 → F4** (F3 verificada antes de cortar lectura fusionada de F2): **F1** (cerrar dual-write — `add_document` retirado de remember/do/job episódico; eval/mod.rs:85 queda como único writer híbrido restante, single-writer, se recoloca en F3) **CERRADO 2026-10-06** (`3da84df`, 961 tests + clippy limpio); **F3** migración **CERRADO 2026-10-06** (`460f9eb`): todo contenido híbrido no duplicado → SilvaDB con provenance `source=hybrid_migration` (opción A del TL), eval aislada en HybridMemory temporal por run con cleanup; esquema acordado: `model_name = engine.engine_id()` (nunca literal, anti-drift), `model_hash = unknown-pre-hash` (sin backfill silencioso); medición real sobre copias VACUUM INTO de producción (`examples/f3_migration_dry_run`, SUMMARY PASS): 2.817 docs → **1.687 migrados + 1.130 twins + 0 fallos** (conservación exacta), created_at 20/20 parity, probe recall FTS 5/5 HIT, densos 1.680 = migrated − 7 no_embedding; migrate 682-898s one-time (multi-pasada con guard 600s, resumible por diseño); 973 lib tests + clippy limpio; **F2 CERRADO 2026-10-07** (`c796353`): lectura fusionada en recall retirada de `handler_recall.rs`, cero usos restantes de `server.memory` en ese archivo; **F4 CERRADO 2026-10-07** (Deep, diff verificado por el TL): eval migra a SilvaDB temporal (nodos `eval:{i}`, `expected_id` = índice de doc, FTS tier con embedding `None`); job F3 reabre `HybridMemory` local SOLO si `tylluan.db` existe (warn+return en error, evita crear una tylluan.db vacía en installs nuevos); `checkpoint()` de tylluan.db en maintenance retirado; `Doctor::new`/`TylluanServer::new`/`HttpState` sin campo `memory`; `StorageHealth` sin `memory_db_ok`/`docs_count`/`memory_bytes` (**follow-up Mimo: `DoctorPanel.tsx:74,252,255,279` consumía esos campos**); `mailbox_healthy` de admin/monitor ahora = `Mailbox::health_check()` real (antes mapeaba tylluan.db, mislabel pre-existente); retention API sin bloque `hybrid_memory`; `hybrid.rs`/`hybrid_migration.rs` se conservan como migrador legacy (callers vivos: job F3, example `f3_migration_dry_run`, tests propios) — con F4 muere el plan de Fast tier propio de Buffy (Silva ya lo tiene: `RetrievalTier::Fast`/`search_fast` BM25, a5a06e8). 974 lib tests + suite completa + clippy `--all-targets -D warnings` limpio.
- [x] **`main.rs:998-1002` lee el `PRAGMA user_version` de tylluan.db (HybridMemory) y lo publica como `silva_schema_version` en el SystemSnapshot** `[VERIFICADO Y CERRADO 2026-10-06 — Deep, asignado en T958]` — la ruta leída era `config.memory.db_path` = `./data/tylluan.db`, cuya `init_schema` NO versiona esquemas (no usa `user_version`): valor real en producción **0** (medido sobre copia ro de la BD). El valor auténtico de SilvaDB (`./data/silva.db`, que `system_snapshot.rs:41` documenta como la fuente que el campo debe reflejar) es **27** (`schema.rs:51`). Consecuencia: el snapshot estampado en cada fila de `guild_audit_log` y expuesto en /health verbose identificaba el sistema con `schema_version=0` en vez de 27. **Cerrado (`529009c`)**: lee `config.silva.db_path` con el mismo `config::open_db` que usa SilvaDB (`silva/mod.rs:269`); 963 tests + clippy limpio.
- [x] **`cosine_similarity()` recalcula norma aunque `EmbeddingEngine` ya normaliza al guardar** `[VERIFICADO Y CERRADO]` — invariante confirmado empíricamente sobre los 3.404 vectores reales de `silva.db` (Antigravity, T940): desviación máxima de `‖v‖-1.0` = 8.36e-7 (precisión float pura), cero vectores con desviación >1e-4. Cerrado (`9de5f59`): path denso sin cuantizar sustituido por `dot(a,b)` directo zero-alloc (chunks de 4 bytes), medido Δsim <3e-7 y 0/400 churn de ranking. Perímetro respetado: IVF/`mmap_store.rs` NO tocado (cuantización int8 con error de norma hasta 1e-3, kernel fused propio ya correcto).
- [x] **`split_batch_results()` puede entrar en pánico si el modelo no devuelve exactamente el batch solicitado** `[VERIFICADO Y CERRADO 2026-10-06]` — ahora retorna `Result` (`embeddings.rs:154`), rechaza tamaño de salida incorrecto en vez de panic/abort; 3 tests (`split_batch_results_rejects_wrong_model_output_size` y 2 más). Cerrado por Deep junto con el fix del fallback silencioso de `resolve_model` (mismo commit/línea de trabajo), confirmado al mergear A/B embeddings de Buffy (2026-10-06).
- [x] **`resolve_model()` acepta nombres de modelo desconocidos y cae silenciosamente a BGE-M3** `[VERIFICADO Y CERRADO 2026-10-06]` — ahora retorna `Result<EmbeddingModel>` (`embeddings.rs:208`); un nombre no reconocido es un `Err` explícito que nombra el valor ofensivo y lista los valores válidos, nunca una sustitución silenciosa de 1.2GB. Detectado como real por Buffy durante A/B embeddings, confirmado ya resuelto por Deep al mergear ambos trabajos (conflicto de merge real en `embeddings.rs`, resuelto combinando ambos: `Result` + familias arctic/e5).
- [x] **`engine_hash()` devuelve `None` siempre — sin trazabilidad de qué modelo/config produjo qué vector** — relacionado con la brecha de reproducibilidad ya documentada para `SystemSnapshot.model_hash`. `[VERIFICADO Y CERRADO — fingerprint v1 + sentinel pre-hash, rama feat/engine-hash-traceability]` — `engine_hash()` devuelve ahora `sha256:<64hex>` (esquema v1) sobre partes canónicas: model_type + revisión HF del cache fastembed + dims + norm=l2 + sha256 del grafo ONNX + sha256 del tokenizer + tamaño del blob de pesos externo (~18 MB leídos una vez por boot; sin mtimes ni rutas absolutas → re-download idéntico NO dispara re-embed). Migración de boot idempotente marca los 3.278 históricos NULL como `unknown-pre-hash` (decisión TL 2026-10-05: no inventar procedencia) y `get_stale_embeddings` EXCLUYE el sentinel del hash-mismatch — el reindexer no re-procesa la historia por el cambio — mientras que un mismatch real de hash SÍ marca stale. Tests: fingerprint determinista/sensible + discovery real contra cache (verificado en máquina) + regresión stale (match→no, mismatch→sí, sentinel→no); kernel lib 964/964, clippy -D warnings 0. Fingerprint actual de esta máquina (bge-m3, rev 5617a9f6): `sha256:74f46afa…48e1a1`. `SystemSnapshot.model_hash` sin tocar (identificador de config por diseño); modo deep (hash completo de 2,3 GB) queda como extensión futura si se pide.
- [x] **Discrepancia científica en `benchmarks/longmemeval_v0.12.0.json`**: declara R@5=82%/p50=12.9ms con `reranker=false`, pero la config actual tiene `reranker_enabled=true`+`RERANK_WINDOW=50` — el benchmark no representa el pipeline real actual. No usar esa cifra de latencia para decisiones hasta remedir con la config real. `[CERRADO 2026-10-08 — re-run ejecutado y verificado, rama feat/longmemeval-rerun]` — La discrepancia de config CONFIRMADA leyendo ambos extremos: el JSON declara `"reranker": false` (2026-07-05, 50 preguntas) y config.rs:1129 tiene `reranker_enabled: true` + `RERANK_WINDOW=50` (idle_lab.rs:18). El re-run con config real no se pudo ejecutar en esta sesión: falta `data/longmemeval_s_subset.json` (dataset no comiteado, ausente de este checkout) y `models/bge-m3` en la ruta que `tylluan-evals` espera (`main.rs` carga `models/bge-m3`; en `models/` hay nomic-embed/qwen/smollm2 pero no bge-m3). Consecuencia adicional confirmada: las cifras 82%/12.9ms NO son reproducibles desde un checkout limpio hoy. Receta para el re-run: restaurar dataset+modelo → `cargo run --release -p tylluan-evals -- --suite longmemeval --limit 50 --reranker --save benchmarks/longmemeval_<fecha>.json` (coste: horas — el harness embede cada turno user con ONNX real).

**RESULTADOS DEL RE-RUN (2026-10-07/08, Buffy, 50 preguntas subset `single-session-user`, primera `e47becba`):**
1. **Validación del benchmark viejo** — `benchmarks/longmemeval_2026-10-07_norerank.json` (`reranker=false`) reproduce `longmemeval_v0.12.0.json` casi exactamente: R@3 72% / R@5 82% / R@10 90% idénticos (R@1 52% vs 46%; p50 3.9ms query-only vs 12.9ms warm — mismo orden de magnitud). El 82% era correcto para su config; no era un número falso.
2. **Config real de producción** — `benchmarks/longmemeval_2026-10-07_rerank.json` (`reranker=true`, Jina Reranker v1-turbo-en, `reranker_available=true`): **R@1 76% / R@3 92% / R@5 94% / R@10 96%, P@5 58.8%** (+12pp R@5 sobre sin rerank). Únicos fallos R@5: Q14 `3b6f954b`, Q15 `726462e0`.
3. **Caveats documentados**: (a) el harness rerankea top-20 candidatos (`(limit*4).min(20)` en `longmemeval.rs`), no el `RERANK_WINDOW=50` de producción — el 94% es un floor prudente, NO tocar el harness sin decisión del TL; (b) p50 4170ms del run reranked es cold-start embed por pregunta en CPU (dominado por ONNX, ~30 cores), NO comparable al p50 query-only 3.9ms de la misma medición — el coste de latencia del reranker sobre búsqueda warm queda sin medir aquí; (c) el bloqueo de artefactos quedó resuelto de forma reproducible: `scripts/download_longmemeval.sh --dataset` regenera el subset, y los modelos no requieren `models/bge-m3` en disco porque fastembed resuelve por `~/.fastembed_cache` (bge-m3 rev `5617a9f6…`, misma que producción).
- [x] **A/B de modelos de embedding con fingerprints — e5-large supera a bge-m3 en smoke-scale (mismo runtime ONNX, fastembed 5.8)** `[VERIFICADO 2026-10-06 — decisión de sustitución para el TL]` — test gated `ab_embedding_models_benchmark` en `tylluan-evals` (`--ignored`, JSON: `benchmarks/benchmark_ab_embedding_models.json`): 50 nodos sembrados con embeddings REALES por modelo + 10 queries con prefijos canónicos verificados en fuente (arctic solo queries "Represent this sentence for searching relevant passages: "; e5 `query: `/`passage: `; bge-m3 sin prefijo — fastembed 5.8 NO aplica prefijos por sí mismo), recall@5/@10 + MRR + latencias p50/p95 de embed y search_hybrid + load_ms + engine fingerprint por modelo. Resultado (release, CPU, run #4): bge-m3 r@5 45.0% r@10 85.0% MRR 67.4% embed p50 315.0ms/p95 668.1ms; arctic-embed-l 45.0/72.5/66.4 con 366.1/487.1; e5-large 50.0/87.5/68.7 con 322.0/381.8 — e5 gana +5pp r@5, +2.5pp r@10, +1.3pp MRR con embed p50 equivalente y p95 mejor; arctic empata r@5, pierde r@10 (-12.5pp). Fingerprints completos por modelo en el JSON (bge-m3 `74f46afa…` idéntico entre runs y al de engine_hash → determinista). Soporte kernel añadido para `snowflake-arctic-embed-l` y `multilingual-e5-large` (resolve_model/dimension/type/display_name/hf_repo_for; e5 baja de `Qdrant/multilingual-e5-large-onnx`, NO intfloat) y `locate_onnx_graph()` generaliza el fingerprint a los dos layouts ONNX existentes (fastembed `onnx/model.onnx` vs export Qdrant `model.onnx` en raíz). Fixes de entorno que salieron del camino: el cache de fastembed resuelve RELATIVO AL CWD → `fastembed_cache_dirs()` comprueba cwd-relativo + `FASTEMBED_CACHE_DIR` + `HF_HOME` + `~/.fastembed_cache` + XDG. CAVEATS: smoke-scale 50/10 mide orden relativo, no recall de producción; veredicto de sustitución = TL (criterio declarado en el JSON); un cambio real de modelo requeriría dual-space/shadow re-indexing (espacios ortogonales pese a compartir 1024 dims — ver discusión de inferencia T959+).

### Meta — lo que NO hacer (explícito, para no repetir el error de "más threads")

Ninguno de los hallazgos P0/P1 se arregla añadiendo más `tokio::spawn`, más workers, más paralelismo indiscriminado, ni subiendo `ef`/batch/ventanas de reranker. El sistema ya tiene demasiadas rutas compitiendo por CPU/SQLite/ONNX/blocking-pool — más concurrencia sin resolver la serialización artificial de arriba **empeoraría** la contención, no la mejoraría. El orden correcto es: **reducir trabajo real + eliminar serialización artificial + agrupar I/O + backpressure real** — y solo después, si hace falta, más recursos.

### Próximo paso técnico recomendado (no asignado todavía)

Antes de tocar una sola línea de P0: mapa completo de threads/tasks/procesos y quién es dueño de qué recurso (CPU/RAM/SQLite/ONNX) sobre `main.rs` + orquestador de fases + `ServiceManager` + `SilvaDB` completo + lifecycle de guilds — para descartar que exista algún otro multiplicador de carga oculto antes de empezar a arreglar. Y, en paralelo, re-verificar directamente (no de un informe) los ítems `[SIN VERIFICAR TODAVÍA]` de arriba antes de planificarlos como trabajo real.

---

## Estado actual — v0.16.0 lanzado, 34 commits sin tag desde entonces ✅

M15-M19, M22, M23-P1, M25, M26-P1/P2, M27, M28, M29, M30, M31 (P0-P7 completo), M32, M34-M38 cerrados. M14-F Phase 3 cerrado. M18 cerrado (re-benchmark +62.0%/+57.7%, umbral 30% superado). ADR-011 (Signal Loop + Coherence Gate + LightReranker scaffold) implementado, con tests y verificado end-to-end contra el kernel real (migración de schema v17→v18 en vivo, `recall_feedback` poblándose de verdad). ADR-010 (SLM embebido T5 vs SmolLM2) sigue con §2-5 abierto (decisión de inserción pendiente, no de benchmark). 665 tests (588 kernel lib + 65 link + 12 fsrs) en esa fecha; **actualizado 2026-08-22: 771 tests (690 kernel lib + 69 link + 12 fsrs)** tras el cierre de ADR-012 (ver STATUS.md), clippy limpio, CI verde. Puerto real: `:47004` (`tylluan.toml` línea 6, verificado en vivo). (Nota histórica: el commit `f475462`, línea de abajo, migró de 4000→3030 en un momento anterior; un incidente posterior de colisión de puertos con otro servicio interno llevó a fijar Tylluan de vuelta en 4000; la migración 2026-09-12 a :47004 (decisión de José, evitar colisiones con puertos dev comunes) fijó el estado real y actual — verifique siempre tylluan.toml.)

**Trabajo genuinamente abierto ahora mismo (verificado, no aspiracional):**
- CoherenceGate híbrido: en producción solo en modo observación, sin enforcement — graduarlo es el siguiente paso real, no un "sin implementar" como decía este documento hasta hoy.
- ADR-010 §2-5 — decidir qué modelo va en qué punto de inserción, benchmarks ya existen.
- LightReranker cutover — bloqueado por datos (~45/5000 filas), no por código.
- A2A a producción real (M38 histórico se cerró en su forma inicial; interoperar con CUALQUIER agente externo, no solo peers de confianza, sigue pendiente).
- Puente/Consensus hacia frontera externa — solo investigación (repo público Fugu, sin API de pago), sin spike ejecutado.
- M33 backlog sin versión fija (J-6, J-7, J-10, J-13, J-14 — no J-11/J-12, esos ya se resolvieron/renumeraron) — ver sección M33 abajo.
- Inference Mesh: trust boundary cerrado; queda pendiente la validación de latencia real entre 2 nodos físicos (no DST) — ver `docs/architecture/PROPOSAL_distributed_inference_credit_mesh.md` sección 4.
- Impersonación de `role="human"` en Coloquio: riesgo conocido, aceptado explícitamente, NO cerrado mientras `dev_mode=true` siga activo (decisión de José, ver checkpoint 2026-07-31).
- **M39 — Adopción MCP 2026-07-28**: P0 ✅, P1 ✅ (Tasks con guards reales + Apps con manifiestos reales, `f3e74ea`), P2 ✅ (stateless cableado en `mcp_handler` y verificado en vivo con curl, 2026-08-10). **M39 completo (P0-P2).** Ver sección M39.
- **M40 — Capa de continuidad/confianza/acción (v0.16.0)**: ✅ completo, 8 fases (P1-P8). Ver sección M40. **Condición de v0.16.0 (M39+M40 completos) cumplida** — release ya no bloqueada por este criterio.
- **Deuda de infra P1 (2026-08-09, ✅ CERRADO)**: `FrictionStore::open(path)` con path inyectable implementado — `friction_log.rs` ahora tiene `set_unique_test_db()` para tests (TempDir aislado por test), `TEST_DB_MUTEX` para serialización, y `ensure_column()` con verificación individual de cada `ALTER TABLE`. Producción sigue usando `./data/audit.db`. No más flaky de CI por contención entre kernel vivo y tests.
- **`current_acl_role()` fallback defensivo (2026-08-11/12, ✅ CERRADO)**: `current_acl_role()` ahora retorna `Option<String>` via `current_acl_context().and_then(|ctx| ctx.role().map(str::to_owned))` (`auth.rs:62`). Los 3 call sites existentes ya manejan `None` explícitamente. No más fallback silencioso a admin.
- **Auditoría externa multi-modelo 2026-08-11/12 — hallazgos consolidados y priorizados para el próximo ciclo.** José pidió a 6-7 IA de frontera (mismo megaprompt, repo público) auditar Tylluan. Cada afirmación se verificó contra código/docs reales antes de aceptarla — 2 de los 6-7 informes se descartaron por completo (uno citó archivos inexistentes como `engine.rs`/`storage/silvadb.rs`, alucinando sobre "cómo suelen ser estos proyectos"; el intento de Gemini Deep Research agotó su cuota antes de completar la investigación real y devolvió contenido genérico sin acceso verificado al repo). De los informes que sí leyeron el repo de verdad, 4 hallazgos se confirmaron con evidencia directa:

  1. **ALTO — `tylluan_remember` sin validación en ingestion (ASI06)**: el propio proyecto ya lo admite en `docs/concepts/SECURITY.md:65` ("🟡 Partial — `tylluan_remember` still has no ingestion-time validation"), cita verbatim confirmada. El Coherence Gate (ADR-011, 3 capas) solo protege el camino de lectura (`tylluan_recall`); un agente puede escribir contenido envenenado sin filtro, y ese contenido se propagaría vía federación antes de que nadie lo detecte al leer. Propuesta concreta del auditor: reutilizar las 3 capas de `coherence_gate.rs` como gate también en escritura, marcando fallos como `quarantined = true` en vez de descartar (para no perder datos legítimos por falsos positivos). **Siguiente paso real**: diseño primero (extender `CoherenceGate::evaluate()` para uso en ingestion + campo `quarantined` en schema SilvaDB), verificado y aprobado antes de tocar código — mismo patrón de todo este ciclo.

  2. **MEDIO — Contradicción cifrado en reposo**: `docs/concepts/SECURITY.md:48` dice explícitamente "❌ Inactive — `open_db` is implemented in `config.rs` but not utilized in the codebase; databases are still opened via direct `Connection::open` in plaintext" (cita verbatim confirmada). El feature `encryption` (SQLCipher) existe en `Cargo.toml` pero no está cableado al camino real de apertura de DB. No es una vulnerabilidad nueva — está honestamente documentada por el propio proyecto — pero es la brecha real entre "feature declarado" y "feature activo" que vale la pena cerrar o eliminar de la lista de capacidades si no se prioriza pronto.

  3. **✅ CERRADO (`497fa95`)** — Duplicación de `GraphNode`/`content_hash` en `search.rs`: confirmado en 3 sitios reales (`memory/silva/search.rs:298,412,441`) — `map_node_row()` es la función reutilizable, pero dos construcciones inline del fallback LIKE la ignoraban y hardcodeaban `content_hash: "".to_string()`. Refactor aplicado, mismo orden de columnas verificado, tests intactos.

  4. **Ya resuelto, sin acción**: el hallazgo de `ConsensusEngine` corriendo en producción sin tests (`NightConsolidation`, 237 líneas) — real pero histórico, ya cerrado (7 tests añadidos, ver `CHANGELOG.md` línea 213). El auditor citó mal el commit de cuándo se añadió (`a92e480` es en realidad de decay/salience, no del ConsensusEngine) — error de cita secundaria, no invalida que el problema fue real y ya está cerrado.

  **ASI06 (ingestion validation) y decisión sobre cifrado en reposo siguen abiertos** — el primero necesita diseño propio (extender `CoherenceGate` a escritura + campo `quarantined`), no es un fix acotado como los demás; el segundo es una decisión de producto (cablear SQLCipher o retirar la promesa), no solo código.

- **Segunda ronda de auditoría multi-modelo (2026-08-12) — hallazgo CRÍTICO real, cerrado el mismo día.** José repitió el ejercicio con 6-7 IA de frontera clonando el repo completo (790 commits, HEAD `3eab6ca`). Verificado línea por línea antes de actuar, no se aceptó nada de oficio:
  - **🔴 CRÍTICO — RCE no autenticado por P2P, cerrado (`4674f84`)**: el listener de dispatch P2P (`tylluan-link/src/p2p.rs`) estaba **activo por defecto**, bindeado a `0.0.0.0:9123` hardcodeado (`transport/http/mod.rs:931`), y tras el handshake Noise XK ejecutaba `reg.call_tool(guild, tool)` — bash/git/filesystem/docker — **sin comprobar la pubkey del iniciador contra `peers.db`**. Única barrera: conocer la pubkey Ed25519 del nodo, que se propaga por gossip/mDNS/DHT desde v0.15.0. Cualquier host en la misma LAN con esa pubkey tenía RCE, por defecto, sin necesidad de mala configuración. Contradecía directamente `docs/concepts/SECURITY_FEDERATION.md` ("peers must be explicitly approved") y `SECURITY.md` ("Listens on 127.0.0.1 only — never 0.0.0.0"). **Mitigación aplicada**: `p2p.enabled = false` por defecto (parche de urgencia seguro, con test de regresión). **La verificación real de peer sigue pendiente** — el listener usa XK (no NK), así que sí captura la clave estática X25519 del iniciador (`NoisedPipe::peer_id`), pero `peers.db` guarda Ed25519 y `noise.rs` documenta que la conversión Ed25519→X25519 no es reversible — hace falta diseñar el mapeo (ej. guardar también la X25519 derivada en `peers.db` al aprobar un peer) antes de reactivar `p2p.enabled=true` por defecto. **No rushear esto bajo presión de tiempo como el resto de fixes de hoy.**
  - **Bug funcional real, cerrado (`497fa95`)**: `coherence_gate.rs` llamaba a `llama_backend` sin header `Authorization` — Layer 4 devolvía 401 en cualquier despliegue con `dev_mode=false`, solo funcionaba con auth desactivada. Corregido, resuelve el token propio del kernel igual que `config.rs` en el arranque.
  - **4 contradicciones docs↔código, cerradas (`497fa95`)**: gossip "never sent in the clear" (hay fallback legacy real a texto plano), "AES-256 at rest" (feature compilado, no cableado), ejemplo de config de federación con 2 claves muertas (`auto_sync_interval_secs`/`auto_sync_mode`, sustituido por `silva.sync_interval_ms`, la que sí se lee), comentario falso en `deny.toml` sobre "SSE only" (el servidor sí sirve Streamable HTTP en `/mcp`).
  - `current_acl_role()`: log de depuración añadido en el fallback a admin (observable, sin cambiar el contrato — cambiar la firma tocaría 3 call sites bajo presión de tiempo, se deja para un pase propio si hace falta).
  - `CONTRIBUTING.md` Python 3.11→3.12 (coincide con el badge real del README).

  **Lección de proceso, palabras de José**: estos bugs pasaron nuestros propios tests y revisiones internas — los encontró auditoría externa, dos veces seguidas. Señal real de que la verificación end-to-end contra amenazas activas (no solo tests unitarios) no está todavía integrada como parte de la definición de "hecho" — coincide exactamente con el patrón "wireado pero no conectado" que la propia auditoría señaló como el defecto sistémico del proyecto (7-8 incidentes de esa clase en 7 semanas: puerto IPC equivocado, dashboard con datos fabricados, gossip en claro, `sse_handler` rompiendo headers, y ahora el P2P). Repetirse una tercera vez sería la señal de que hace falta cambiar el proceso de verificación, no solo seguir cazando bugs uno a uno.

- **Tercera ronda de auditoría multi-modelo (2026-08-12) — 3 inconsistencias reales, cerradas el mismo día.** Puerto de ejemplo 3030→4000 y comentario de tamaño BGE-M3 en `tylluan.example.toml` (`61716c8`), 6 ocurrencias de puerto 3030→4000 en `install.sh` (`aae6350`), y ROADMAP.md público desactualizado — saltaba de v0.13.0 directo a v1.0.0, faltaban las 3 secciones v0.14.0-v0.16.0 (`bf59c0d`). **Autocorrección real en el proceso**: durante esta ronda encontré que yo mismo había "corregido" antes README.md diciendo que `encrypt_at_rest` NO estaba cableado, basándome en `SECURITY.md` sin verificar `config.rs::open_db()` directamente — falso, sí está cableado (19 call sites, cero `Connection::open` fuera del wrapper). SECURITY.md estaba desactualizado, no el código. Lección aplicada a mí mismo, no solo a auditorías externas: verificar que un doc cite correctamente a otro doc no es lo mismo que verificar el código primario que ambos describen.

- **Cuarta ronda de auditoría multi-modelo (2026-08-12) — informe de mayor profundidad hasta ahora, mayormente confirmado.** Auditor leyó 12+ archivos reales con conteo de líneas verificable (`api_v1.rs` 3114 líneas exacto, `matcher.rs` 1237 exacto, `friction_log.rs` 604 exacto, `coherence_gate.rs` 583 exacto — solo `auth.rs` subestimado, "290+" cuando son 598, pero hedged con el "+"). Dos recomendaciones de bajo coste aplicadas de inmediato tras verificar el hallazgo subyacente contra el código:
  - **Token en query string sin warning (`auth.rs::extract_token`)**: confirmado real — `?token=`/`?Authorization=` existen como fallback para clientes SSE que no pueden fijar headers (dashboard). `sanitize_query()` ya redacta en nuestros propios logs, pero un proxy externo (nginx/Caddy) lo vería en claro en su access log. Se mantiene el fallback (necesario para compatibilidad SSE real), pero ahora emite `warn!` cada vez que se usa, para que quede visible en los logs del operador — no un fix silencioso.
  - **`current_acl_role()` sin test de regresión**: se documentó el fallback a admin en 2026-08-11/12 pero no había test que lo fijara. Añadido `test_current_acl_role_falls_back_to_admin_outside_scope` — no cambia el contrato de la función (seguía siendo backlog no urgente cambiarla a `Option`/`Result`, 3 call sites), solo evita que el comportamiento documentado se rompa sin que un test lo note.
  - Verificado: 646/646 kernel lib tests (645 + el nuevo), clippy limpio.

  **Backlog de esta ronda — todo cerrado:**
  - `FrictionStore::open(path)` con path inyectable — ✅ cerrado (ver arriba, Deuda de infra P1).
  - `api_v1.rs` (3114 líneas) — ✅ cerrado: split a 3 archivos (`api_v1/mcp.rs` + `api_v1/routes.rs` + `api_v1/mod.rs`), mencionado en STATUS.md v0.16.0.
  - `current_acl_role()` — ✅ cerrado (ver arriba).
  - Evaluar `lru` 0.12→0.18 y `bincode`→`postcard`: sigue en `deny.toml` con justificación honesta (bloqueo por `mainline` pin) — no urgente, monitorizar.

- **Quinta ronda de auditoría externa (2026-09-27) — hallazgo de proceso, no de código.** Auditor externo (Claude Opus 5) sobre clon limpio de `origin/main`, HEAD `6dd53a7`, declarando por adelantado que no pudo compilar (toolchain 1.88 no descargable en su entorno) y que por tanto no afirma nada sobre build/tests/clippy. **Verificado independientemente por el tech lead antes de aceptar nada** (disciplina de la flota: nunca dar por bueno un hallazgo externo sin comprobarlo uno mismo) — resultado: sustancialmente correcto, con una corrección real y un matiz.
  - **Confirmado exacto, ejecutándolo yo mismo**: de los 13 scripts `scripts/check_*`/`verify_*`, **5 no están invocados ni desde `scripts/verify.sh` ni desde `.github/workflows/*`** — `check_docs_reality.sh`, `check_contracts.sh`, `check_dead_code_tests.sh`, `check_live_kernel_drift.sh`, `verify_contracts.py` (grep cruzado, cero coincidencias en ninguno de los dos sitios). Y `check_docs_reality.sh` es literalmente inejecutable en un clon limpio: reproducido corriendo el script con `tylluan.toml` ausente (está en `.gitignore:32`) — `exit 2`, stdout vacío, `awk: fatal: cannot open file 'tylluan.toml'` en la línea 47. Cero de sus 3 comprobaciones llegan a correr.
  - **Matiz que el informe no dice**: la propia cabecera del script (`check_docs_reality.sh:34-35`) ya documenta "NOT wired into scripts/verify.sh yet: it must first run clean against the real repo without false positives" — no es un hueco descubierto por accidente, es un TODO conocido y declarado que nunca se cerró. No invalida el hallazgo (sigue sin estar conectado, sigue rompiéndose en clon limpio), pero la moraleja correcta es "un TODO explícito lleva 7 semanas sin resolverse", no "un gate desapareció en silencio sin que nadie lo supiera".
  - **Confirmado exacto**: LOC Rust actual 91.876 (coincide al dígito), unwrap/expect fuera de test 1841 (informe decía 1.840, diferencia de 1 por criterio de exclusión, irrelevante), `panic = "abort"` en `Cargo.toml:37`, señales golden sintéticas en `api_ops.rs` (`rate_percent`/`total_errors`/`storage_percent`/`slo_target` hardcodeados, líneas 116-128), MD-1 sigue `ABIERTO`, `benchmarks/longmemeval_v0.12.0.json` fechado 2026-07-05/50 preguntas mientras el repo va por v0.17.0, verificación real de peer P2P en `p2p.rs::peer_is_approved()` y `p2p.enabled=false` por defecto (`config.rs:440`).
  - **Corrección real encontrada**: el informe afirma "LoCoMo aparece 0 veces en todo el repo" — falso en sentido literal (`grep -ri locomo` da 2 coincidencias), pero ambas son ruido sin relación (un token dentro del vocabulario cacheado de un tokenizer ONNX, y bytes binarios de una DB SQLite anonimizada) — cero menciones reales en código o documentación fuente. El fondo del hallazgo (Tylluan no tiene LoCoMo en su arnés de evals, a diferencia de LongMemEval/BEAM) sigue siendo cierto.
  - **Acciones 1 y 2 del informe (arreglar `check_docs_reality.sh` línea 47 + cablear los 5 gates a `verify.sh`/CI) asignadas a Claude Code** — son horas, no semanas, y son las que devuelven al repo la capacidad de detectar mecánicamente su propio defecto sistémico ("wireado pero no conectado") en vez de depender de una sexta ronda de auditoría externa para volver a encontrarlo. Nueva entrada **MD-9** en `MEASUREMENT_DEBT_REGISTER.md`.
  - **Cierre parcial, mismo día (Claude Code):** línea 47 arreglada (lee `tylluan.example.toml`, falla ruidoso si tampoco existe). Al correrlo por primera vez de verdad salieron **26 falsos positivos reales** que hubo que arreglar antes de cablear, no después — dos clases: citas `fichero.rs:línea` mal capturadas como puerto (4-5 dígitos), y 5 documentos que describen una segunda instancia/drill *por diseño* (Docker secundario, drill de restore, nodo peer B), tratados como low-confidence igual que los ADRs. `check_contracts.sh` y `check_dead_code_tests.sh` (reporte-only) cableados a `verify.sh --docs` + jobs nuevos de CI. `check_live_kernel_drift.sh` cableado SOLO a `verify.sh` (informativo) — su propia cabecera explica por qué NO debe ir a CI: compara un kernel EN VIVO contra HEAD, y CI nunca tiene uno corriendo. Al correrlo contra producción real: **el kernel en :47004 sigue en `4ab7af8`, 7 commits detrás de HEAD** — incluye el fix de checkpoint/reindexer de Deep de hoy mismo. `scripts/test_verify_semantics.sh` actualizado y sus 5 tests pasan con la cablería nueva. **Pendiente** (por eso MD-9 queda `PARCIAL`, no `CERRADO`): el meta-test de cobertura que el hallazgo pedía ("que falle si un script nuevo de `scripts/check_*` no aparece invocado en ninguno de los dos sitios") no se construyó — sin asignar todavía.
  - **Corrección de la quinta ronda de auditoría externa (2026-09-29).** El propio auditor corrige un falso positivo de su informe: contó `verify_contracts.py` entre los gates huérfanos, pero `scripts/check_contracts.sh:39` ya lo invocaba en `6dd53a7`. El método solo comprobó invocaciones **directas** desde CI y `verify.sh`, no transitivas a través de otro gate. Eran **cuatro** gates huérfanos, no cinco — aunque como `check_contracts.sh` sí estaba huérfano, el efecto reportado (que `verify_contracts.py` nunca corría) era real y la conclusión del hallazgo se sostiene. MD-9 quedó **CERRADO** el 2026-09-28 (`ec56954` cablería + `9343c8d` meta-test de cobertura), con el fix de `check_docs_reality.sh` resuelto por fallback a `tylluan.example.toml` y fallo ruidoso si falta ambos — el cierre correcto, incluido el meta-test que impide la reincidencia silenciosa.

- **Auditoría interna de arquitectura (2026-09-30) — 8 hallazgos, 1 cerrado (#3).** A petición de José ("analizar sobre código y flujos reales, planificar los cambios", y después: "asegurar el TA [threat assessment] cubierto al 80%, sin eliminar capacidades dev"), se lanzó un agente `architect` de lectura-solo sobre `crates/tylluan-kernel/src/`, con la instrucción explícita de citar file:line real y de NO proponer cambios en los archivos donde Buffy tiene WIP sin commitear (`silva/search.rs`, `silva/schema.rs`, `silva/recall_feedback.rs`, `silva/tests.rs`, `transport/server/handler_recall.rs`, `night/light_reranker_train_phase.rs`, `scripts/train_light_reranker.py` — tarea Fase 3 de ADR-011, score_graph/recency_score reales, en curso y ya con 928 tests en verde según su propio reporte). El tech lead verificó por lectura directa los dos hallazgos ALTO más señalados (#1 y #3); los otros cinco (#2, #4-8) están respaldados por citas file:line del agente pero **sin verificación independiente todavía** — no implementar ninguno sin re-confirmar primero, mismo criterio que toda auditoría externa de este documento.

  - **#3 CERRADO el mismo día (`524611e`)** — de los 8, es el único vector de ataque externo real (no requiere acceso a guild ni a la red interna), así que se priorizó sobre el resto pese a no estar en el orden sugerido. Fix: `is_static_path_contained()` (canonicalize + `starts_with`, falla cerrado si el path no existe — sustituye también al viejo `is_file()`), 3 tests de regresión (traversal rechazado, asset legítimo servido, path inexistente rechazado). 931 tests kernel lib en verde (928 + 3), clippy limpio, sin tocar `dev_mode` ni ninguna ruta de desarrollo. No se explotó el bug antes de arreglarlo — se confirmó por lectura y se cerró directamente.
  - **Progreso hacia el 80% de superficie de amenaza pedido por José**: 1/8 cerrado, 2/8 verificados-pero-sin-fix (#1 pérdida de memoria real, #2 decay acumulativo — ambos de disponibilidad/integridad más que de "ataque" externo strictu sensu), 5/8 sin verificar. El 80% de *amenazas reales confirmadas* no se alcanza todavía — pendiente re-verificar #2, #4-8 antes de decidir cuáles cuentan como superficie de ataque genuina vs. deuda de fiabilidad.

  1. **ALTO — verificado por el tech lead, `registry/lifecycle.rs:28-84`**: el reaper de ciclo de vida tiene un bug de contador que dispara `apply_decay()` + `apply_cleanup(0.05)` (borrado real de memorias) cada 5 minutos en vez de cada ~100 iteraciones como pretende el comentario. Causa: `checkpoint_freq=5` resetea `loop_count=0` en la línea 58, y la comprobación `loop_count % 100 == 0` de la línea 76 se cumple inmediatamente después — confirmado leyendo el código, reproducible con la aritmética exacta (`check_interval_secs=60` da `checkpoint_freq=5*60/60=5`). Además `monitoring_freq=10` nunca se alcanza por el mismo motivo (el heartbeat de 10 min nunca se loggea), y todo el bloque corre con `registry.write()` tomado, bloqueando llamadas a guilds durante el borrado. Propuesta: contadores independientes por tarea (o `tokio::time::interval` separados) y soltar el lock antes del trabajo de Silva.
  2. **ALTO — sin verificar aún, `memory/silva/nodes.rs:220-221,1037-1068`**: `get_node()` aplicaría decay en cada lectura sin actualizar `last_touched`, acumulando pérdida de peso con cada acceso (si es cierto, combinado con #1 esto causaría pérdida de memoria real bajo uso normal — máxima prioridad de re-verificación).
  3. **ALTO — verificado por el tech lead, `transport/http/mod.rs:1146-1181`**: el fallback de estáticos (fuera del bearer-auth de `protected_routes`) construye la ruta de disco con `path.trim_start_matches('/')` sin `canonicalize()` ni chequeo de `..` — posible path traversal no autenticado hacia `.tylluan-token`/`.toml`/SQLite. **No explotado, solo leído** — antes de tocarlo, confirmar con un test de integración real (`curl --path-as-is ".../../.tylluan-token"`) contra un kernel de test.
  4. **ALTO — sin verificar aún, `registry/actor.rs:100-126,172-179,225-229`**: el retry de guilds ignoraría `tool_timeout` configurado (solo se usaría como flag), mataría el guild en cada reintento (afectando a otros clientes concurrentes) y detectaría éxito/fallo buscando el string `"GUILD_TIMEOUT"` en la salida.
  5. **MEDIO — sin verificar aún**: dos `ConsensusEngine` (`consensus.rs` cada 5 min vía el reaper, `memory/consensus.rs` cada hora) competirían por la misma cola `conflicted`, y el primero podría vaciar la cola de revisión humana (Caso C) antes de que el segundo actúe.
  6. **MEDIO — sin verificar aún**: `apply_cleanup` (`silva/maintenance.rs`) no borraría `node_embeddings`/`nodes_fts` al eliminar nodos, a diferencia de `delete_node`/`prune_dead_nodes`.
  7. **MEDIO — sin verificar aún**: `SilvaDB` usaría una única conexión protegida por Mutex (`silva/mod.rs:171`), serializando lecturas aunque WAL permitiría paralelismo.
  8. **BAJO/MEDIO — sin verificar aún**: las llamadas guild→kernel (`coloquio.py`, `silva_utils.py`, etc.) no llevarían token de forma consistente con `dev_mode=false`, y `_resolve_kernel_base` estaría duplicado en ~9 archivos Python.

  **Orden de trabajo propuesto** (del agente, sin implementar todavía): 1→2 juntos primero (riesgo de pérdida de memoria real, cambio pequeño, fácil de cubrir con test) → 3 → 4 → 5/6 → 7 → 8. **Próximo paso real**: re-verificar #2, #4-8 por lectura directa (o dispatch de un segundo agente de verificación independiente) antes de plan de implementación — ninguno se toca en el mismo ciclo que el WIP de Buffy en `silva/`.

Lo que ya tenemos (verificado 2026-07-25):
- Binario único, 4 targets (x86_64/aarch64 × Linux/Windows/macOS)
- 5 sovereign tools MCP (tylluan_do/recall/remember/think/graph) — CONTRACT-01 intacto
- BGE-M3 hybrid search: sin rerank R@5 82% / R@10 90%, p50 3.9ms query-only; con config real (rerank=true, re-run verificado 2026-10-08) R@5 94% / R@10 96% — ver `benchmarks/longmemeval_2026-10-07_*.json`
- M20 Complexity Cascade: score ≥0.6 → coordinator proactivo, ≥0.4 → fallback reactivo
- M18 TRINITY Coordinator: Thinker/Worker/Verifier + synthesis fallback — **CERRADO**, re-benchmark +62.0%/+57.7% supera el umbral 30%
- NightConsolidation: 10 fases corriendo en paralelo (semáforo dimensionado por `available_parallelism()`, no secuencial) — Dream, Ouroboros, AutoLink, GraphRAG, Decay, Agent, Curriculum, IdleLab, FeedbackSignal (ADR-011), Lifecycle (ADR-012). (Corregido 2026-09-07: esta lista incluía LightRerankerTrain, que está implementado y probado pero deliberadamente NO registrado en el orquestador de producción — ver línea LightReranker más abajo y `main.rs` registro real.)
- ADR-011 Signal Loop: `recall_feedback` (schema v18) + Coherence Gate 3 capas en `tylluan_recall` (ambos caminos, incl. cache-hit) + LightReranker (ONNX y pesos nativos) — Fase 3-4 en scaffold, cutover real bloqueado por datos (≥5.000 filas resueltas), no por diseño
- Node pruning: DreamCycle + decay `prune_by_salience(threshold)` operativo
- Federation P2P completa: Gossip con Noise NK + TCP dispatch con Noise XK + DHT Kademlia (código y tests; bootstrap mainline apagado por defecto) — M14-F Phase 3 **cerrado** (test DST real)
- Security: capabilities como allowlist estructurada (M30), grants escalados (M30-P3), Coherence Gate (ADR-011), 30+ tests de seguridad
- `tylluan-cli start/stop/status/logs/connect/download-models/install` + `tylluan doctor`/`update` (M19)
- CI: build + test + clippy -D warnings + deny + security audit + Python lint + ARM64 portability + Docker smoke
- Dashboard React: Canvas bidireccional (M25), tldraw whiteboard (M26), mesh map + badges + dry-run (M29), Scopes panel (M37-P2)

---

## Milestones Planificados

---

### M15 — Rufus Release (v0.12.0) ✅ CERRADO

HEAD `945838c`. 4 fases entregadas (P0 install scripts, P1 setup-hint, P2 Docker, P3 OpenClaw). Rufus test superado.

---

### M16 — Benchmark Real BGE-M3 (v0.12.1) ✅ CERRADO

HEAD `f8bad9f`. R@5 82% LongMemEval-S (50 queries reales, medido con BGE-M3 + BM25; el modelo por defecto hoy es `mxbai-embed-large`). ADR-007: IdleLab INNECESARIO — defaults son óptimo local (0.0pp delta en 8 experimentos). P2 degree bias movido a backlog de investigación (no bloqueante).

- ✅ P0: `benchmarks/benchmark_v0.12.0_bge.json` — R@5 82%, R@10 90%, p50 12.9ms
- ✅ P1: ADR-007 `docs/reference/adr/ADR007_idle_lab_verdict.md` — INNECESARIO
- ↩ P2: degree bias comparison — backlog investigación

---

### M17 — Integración Externa (v0.13.0) ✅ CERRADO

HEAD `09ac1f0`. Rama A completa: docs OpenClaw + Hermes, E2E MCP PASS, CONTRACT-01 en CI.

**Rama A — OpenClaw confirmado:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | `docs/reference/integrations/openclaw.md` — guía completa | Claude | ✅ |
| P1 | MCP E2E en coloquio: 5 tools, remember→recall 0.88 | Antigravity | ✅ |
| P2 | `docs/reference/integrations/README.md` + `test_mcp_contract.py` (3 passed in 0.34s) | Deep | ✅ |

**Rama B — Si OpenClaw no confirmado (o integración > 1 semana):**

| Fase | Descripción | Agente |
|------|-------------|--------|
| P0 | Permisos granulares: `[permissions]` en `tylluan.toml` — deny/ask/allow por guild. ACL legible por humanos. | Deep |
| P1 | AGENTS.md como config declarativa de usuario (agentes definen su perfil en el repo, Tylluan lo carga). Spec en ADR-007. | Claude + Deep |
| P2 | UI en dashboard: panel de permisos por guild con toggle deny/ask/allow | Antigravity |

**Criterio de cierre común:** Un usuario externo puede configurar Tylluan para su entorno en < 10 minutos.

---

### M18 — TRINITY Coordinator Guild (v0.14.0) ✅ CERRADO

**Norte:** Mejorar la calidad en tareas multi-paso. Un guild `coordinator` orquesta Thinker/Worker/Verifier. Basado en paper ICLR 2026: "TRINITY" (arXiv:2512.04695).

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | Spec + ADR-008: Thinker/Worker/Verifier, routing via catalog.rs | Claude | ✅ |
| P1 | `guilds/core/coordinator.py` + catalog.rs + test_coordinator.py | Deep | ✅ |
| P2 | Benchmark 10 queries, delta=22.2% — RECHAZADA (< 30%) | Antigravity | ✅ |
| P3a | **ThreadPoolExecutor para sub-tasks independientes** — verificado en código: `coordinator.py` usa `ThreadPoolExecutor(max_workers=min(len(step["tasks"]), 4))` (línea 171, commit 1c10da5) | Deep | ✅ |
| P3b | Re-benchmark reproducible (`benchmarks/coordinator_bench.py`) — +62.0% delta de medias, +57.7% media de deltas por query, 0 errores 5/5 queries. Cierra el umbral del 30% en ambas métricas (2026-07-12). | claude-code | ✅ |

**Criterio de cierre:** Re-benchmark con delta ≥ 30% (media del delta porcentual por query, no delta de medias absolutas) + `_is_synthesis_intent()` activo.

**Nota de integridad (2026-07-11, 2ª corrección):** La telemetría de `eval_coordinator.py` (script eliminado del repo) fue real (verificado: `time.perf_counter()`, datos persistidos en `coordinator_latencies.json`), pero el "+49.9%" reportado es el delta de las medias absolutas (mean_sin_ms vs mean_con_ms), una estadística dominada por 1-2 queries con latencia absoluta grande (Q7). La métrica correcta para "¿ayuda el paralelismo en una query típica?" es la **media de los deltas porcentuales por query**, que da **+1.57%** (mediana +8.9%), con **3 de 7 queries válidas más lentas** con el coordinador que sin él. No cumple el umbral de 30% bajo ningún criterio razonable. Reabierto hasta que el paralelismo muestre una mejora consistente por query, no solo en el agregado.

**Nota de integridad (2026-07-11, 3ª corrección):** Antigravity intentó cerrar P3b anonimizando `agent_id` a `"anonymous"` en cada sub-dispatch del coordinador para saltarse la escritura de auditoría SHA-256 encadenada en SQLite — esto rompía la trazabilidad real del agente que invoca el coordinador (regresión de seguridad, no optimización). Revertido en commit `1381664`, junto con una heurística de `heavy_keywords` sobreajustada palabra-por-palabra a las 10 queries fijas del benchmark (overfitting, no principio de diseño). El hallazgo de fondo (el audit log costaba latencia real) era válido: causa raíz confirmada y arreglada en `5698051` — `log_audit_entry` se despachaba vía `tokio::spawn` alrededor de una escritura síncrona de rusqlite, bloqueando un worker thread del runtime durante los dispatches concurrentes del coordinador; corregido usando `tokio::task::spawn_blocking`. Medición post-fix: delta de medias +53.1%, media de deltas individuales +10.2% — sigue sin alcanzar el 30% pero ya no hay ninguna manipulación de la métrica ni regresión de seguridad. Claimed por claude-code, pendiente de intentar una optimización legítima (ej. reducir el número real de sub-dispatches HTTP por query) para cerrar la brecha restante.

---

### M22 — Junior Onboarding (v0.13.0) ✅ CERRADO

**Norte:** Que un usuario nuevo ("junior", sin contexto del proyecto) pueda instalar y arrancar Tylluan sin tropezar con deuda heredada — puerto inconsistente, versión de Rust desactualizada en docs, artefactos GUI muertos en el repo.

**Verificado por commits reales** (no hay tabla de fases detallada reconstruida — ver `git log --grep=m22`):
- `68d1bc0` — cierre de todos los hallazgos BLOQUEA de instalación reportados en pruebas reales de onboarding.
- `f475462` — unificación de puerto 47004→3030, Rust toolchain 1.85→1.88 en docs, limpieza de docs del dashboard.
- `504339d` — limpieza de estructura raíz del repositorio.

**Nota de numeración:** este M22 (onboarding) colisionó con un M22 distinto (hardening de seguridad: SQLCipher/rate-limit/capabilities) que ya existía en versiones previas de este documento. La colisión se resolvió (`e0b408a`) renombrando el de seguridad a **M27** — ver esa sección más abajo. Este M22 es exclusivamente onboarding.

**Criterio de cierre:** instalación en máquina limpia sin hallazgos BLOQUEA. ✅ Cerrado, verificado por los commits de fix listados arriba.

---

### M23-P1 — "El Primer Minuto": Auto-start + Empty State (v0.13.0) ✅ CERRADO

**Norte:** El dashboard no debe mostrarse vacío y mudo la primera vez — debe guiar al usuario en su primer minuto real de uso.

- `910f15f` — auto-descarga de modelos + auto-arranque del kernel con poll de `/health`.
- `bad7015` — widget de bienvenida (empty state) en el dashboard cuando no hay memorias/guilds cargadas.

**Criterio de cierre:** primera consulta MCP posible en <1 minuto desde la instalación, sin pantalla vacía sin contexto. ✅ Cerrado.

---

### M26 — Canvas Sprints 1+2: tldraw + Consenso (v0.13.0) ✅ CERRADO (parcial respecto a M25)

**Norte:** El Canvas Event Bridge de M25 dio el bridge bidireccional; M26 añade una superficie de trabajo real (whiteboard) en vez de solo HTML/JS renderizado.

- `50da092` (m26-s2) — integración de tldraw como whiteboard interactivo en el workspace de Coloquio.
- `8453cc0` — persistencia en tiempo real del whiteboard tldraw (P2).
- `bbd7385` — corrección de una línea de STATUS.md que contradecía el propio cierre de M26 Sprint 2 (tldraw marcado "pendiente" cuando ya estaba cerrado).

**Criterio de cierre:** varios agentes pueden co-editar un whiteboard tldraw en el mismo canal de Coloquio con persistencia real. ✅ Cerrado para Sprints 1-2; M25-P1 (recursos locales seguros en sandbox) sigue 🟡 parcial, sin relación directa con tldraw.

---

### M34 — Trust Gate + Sleep-Time Compute (v0.13.0) ✅ CERRADO — cierra J-1 (parcial) y J-2 de M33

**Norte:** Cerrar dos ítems críticos del backlog M33: defensa de procedencia contra memoria no confiable (J-1, OWASP ASI06) y consolidación proactiva en idle en vez de solo decaimiento pasivo (J-2, patrón "sleep-time compute" de Letta).

- `998d1bc` (M34-P0) — procedencia de nodo (`provenance`) + trust gate en tiempo de lectura para contexto de origen federado.
- `c93b3c6` (M34-P0, fix real) — la procedencia estaba hardcodeada vacía en **21 de 22** puntos de lectura de `GraphNode` — solo uno la propagaba de verdad. Bug real encontrado durante la implementación, no solo la feature planeada.
- `e9b0a4d` — indicador visual de procedencia en el Knowledge Graph del dashboard.
- `7e2898c` (M34-P1) — reescritura activa en `DreamCycle` (sleep-time compute real, no solo decaimiento pasivo).

**Nota de alcance:** J-1 (defensa de memory poisoning) queda **parcialmente** cerrado por el trust gate de procedencia — la pieza de coherencia semántica (¿el contenido en sí es coherente, no solo su origen?) llegó después, en ADR-011 (Coherence Gate, esta sesión, 2026-07-25). Las cifras de tasa de ataque MINJA citadas en el backlog original de M33 siguen sin verificar contra el paper primario — no citar como dato duro.

**Criterio de cierre:** nodos de origen federado muestran su procedencia real en cada lectura (no solo en un punto), y NightConsolidation reescribe memoria activamente, no solo la decae. ✅ Cerrado.

---

### M35 — Memoria Bi-temporal (v0.13.0) ✅ CERRADO — cierra J-4 de M33

**Norte:** Modelar cuándo un hecho fue verdadero, no solo cuándo se registró (patrón Zep/Graphiti).

- `4342b49` — `valid_from` bi-temporal + supersesión para aristas en contradicción.

**Criterio de cierre:** una arista puede marcarse como superseded sin borrar la historia de validez anterior. ✅ Cerrado.

---

### M36 — Auto-corrección Explícita vía `@correct:` (v0.13.0) ✅ CERRADO — cierra J-9 de M33

**Norte:** Que un agente pueda corregir activamente su propia memoria en vez de solo acumular ruido silencioso.

- `a5ab3f3` — intent `@correct:` permite supersesión explícita de un nodo por otro, con las mismas protecciones que ya existían (nodos protegidos, identidad, ya-superseded no se puede volver a superseder) — ver tests `test_correct_rejects_*` en `handler_do`.

**Criterio de cierre:** un agente puede corregir un hecho propio marcándolo explícitamente obsoleto y vinculándolo al reemplazo, sin borrar el nodo original. ✅ Cerrado.

---

### M37 — OTel GenAI + Scopes Panel (v0.13.0) ✅ CERRADO — cierra J-5 y J-8 de M33

**Norte:** J-5 (convenciones semánticas OTel GenAI para spans de LLM/retrieval/tool, esquema CNCF vendor-neutral) y J-8 (scopes jerárquicos multi-tenant user/session/agent, patrón Mem0) del backlog M33.

- `51b24f1` (M37-P0) — columna `owner_scope` + query por prefijo, base de backend para J-8.
- `1664f9e` (M37-P1 + M37-P2) — spans OTel GenAI reales (J-5) + panel de Scopes en el dashboard (J-8, primera versión).
- `68d1cbf` (M37-P3) — `GET /api/v1/graph/scope`, cierra un hueco donde el panel de Scopes simulaba datos en vez de consultarlos de verdad.
- `5aad5ab` — limpieza de hallazgos de auditoría de Antigravity sobre el dashboard de M37.

**Criterio de cierre:** spans OTel GenAI reales exportables + un usuario puede consultar nodos por prefijo jerárquico de scope desde el dashboard, con datos reales, no simulados. ✅ Cerrado.

---

### ADR-010 — SLM Embebido: T5-Small vs SmolLM2 (🟡 PENDIENTE)

Ver [ADR-010](../reference/adr/ADR010_embedded_sllm_t5_vs_smollm2.md). Comparativa arquitectónica documentada (T5 encoder-decoder vs SmolLM2 decoder-only) para 3 puntos de inserción (complejidad de routing, reconciliación de contradicciones, resumen episódico). §6 añade un eje ortogonal verificado contra fuente primaria (arXiv:2512.04695): un coordinador entrenado vía sep-CMA-ES (TRINITY/Sakana Fugu) sobre `guilds/core/coordinator.py`, independiente de la elección T5/SmolLM2 y más barato de prototipar (`cmaes`/`SepCMA`, ancla de coste ~$20-30 vía réplica independiente `tinyrouter`). **Ningún benchmark real ejecutado todavía** — sigue siendo comparativa de papel, no medición. No bloquea nada del roadmap actual; es investigación abierta para cuando el equipo decida priorizarla.

---

### ADR-011 — Signal Loop + Coherence Gate + LightReranker (🟢 Fase 1-3 CERRADAS, 🟡 Fase 4-5 bloqueadas por datos)

Ver [ADR-011](../reference/adr/ADR011_learned_reranker_coherence_gate.md). Corrección de fondo de José durante esta sesión: un reranker aprendido no es el primer paso posible — sin señal de uso real no hay nada que entrenar. El ADR formaliza el orden correcto:

- **Signal Loop** (`memory/silva/recall_feedback.rs`, schema v18): cada `tylluan_recall` registra qué memorias devolvió; `FeedbackSignalPhase` (NightConsolidation) resuelve útil/no-útil contra `guild_audit_log` por solapamiento léxico. **Verificado end-to-end contra el kernel real** por Antigravity (2026-07-25): migración v17→v18 automática al reiniciar, `recall_feedback` poblándose en vivo con datos reales de una sesión MCP real, no solo en tests.
- **Coherence Gate** (`security/coherence_gate.rs`): 3 capas de defensa en la salida de `tylluan_recall` (patrones de inyección conocidos → eliminación silenciosa; procedencia no confiable → penalización; deriva semántica query-contenido vía embeddings ya almacenados → penalización). Cierra el "segundo salto" de envenenamiento de memoria (cuando un futuro LLM generativo post-ADR-010 consuma memoria recuperada como contexto) — documentado con literatura 2026 verificada paper por paper (ShadowMerge arXiv:2605.09033, eTAMP arXiv:2604.02623, Sleeper Memory Poisoning arXiv:2605.15338, MemLineage arXiv:2605.14421).
- **LightReranker** (`router/light_reranker.rs` + `memory/night/light_reranker_train_phase.rs`): FFN 4→16→1, dos backends (ONNX y pesos nativos JSON), entrenable en CPU cada noche. **Fase 3 (entrenador) implementada y probada** — deliberadamente **NO** cortada sobre producción: `LightRerankerTrainPhase` rehúsa entrenar bajo 5.000 filas resueltas en `recall_feedback` (mismo criterio que el script Python equivalente). Módulos retirados en `070c3be1`; `router/light_reranker.rs` y `memory/night/light_reranker_train_phase.rs` ya no existen.

**Criterio de cierre restante:** ≥5.000 filas resueltas + mejora medida en modo sombra antes de que el reranker reemplace RRF puro en producción — es una cuestión de tiempo de uso real acumulado, no de código pendiente.

---

### M21 — Performance Foundation (v0.15.0) ✅ CERRADO (P0-P4 todas cerradas, nunca marcado en bloque)

**Norte:** Eliminar los bottlenecks de rendimiento que afectan la experiencia real de usuario. El embedding LRU cubre el routing pero no el recall. El coordinator es serial. Las guilds tienen cold start de 1-2s.

**Por qué antes de DX:** Un wizard bonito no sirve si las queries tardan 300ms de más por re-embedding. Primero que vuele, luego que sea un placer.

**Fases:**

| Fase | Descripción | Agente | ROI | Estado |
|------|-------------|--------|-----|--------|
| P0 | **Recall embedding cache** ✅ (cubierto por `silva/query_cache.rs`, M21 anterior): LRU 256 entries + TTL 300s + key normalization, ya inyectado en `handler_recall.rs:500-504` e invalidado en `handler_remember.rs:321`. Benchmark test añadido: 100 iteraciones, avg < 2ms en caché. Map description en ROADMAP_O3.md actualizada. | Deep | CRÍTICO | ✅ |
| P1 | **SQLite PRAGMA tuning** ✅ (2026-07-13): ya existía en `hybrid.rs`/`silva/schema.rs`, pero el helper compartido `config::open_db()` (15+ call sites: jobs, mailbox, agent_profiles, curriculum, federation, coloquio, registry, contracts, journal, audit) solo tenía WAL+busy_timeout. Añadido `synchronous=NORMAL`, `cache_size=-65536`, `mmap_size=268435456` directamente en `open_db()` para que todos los callers se beneficien uniformemente. | claude-code | ALTO | ✅ |
| P2 | **Coordinator ThreadPoolExecutor**: sub-tasks sin dependencia de `prev_result` se ejecutan en paralelo. Solo los que referencian contexto anterior son secuenciales. Necesario para M18-P3. | Deep | CRÍTICO | ✅ |
| P3 | **Guild warm pool** ✅ (2026-07-12): añadido `warm_pool: Vec<String>` a `CoreGuildsConfig` (config.rs), spawn en main.rs tras always-on. Guilds en warm pool se pre-arrancan al boot pero SIGUEN siendo víctimas de idle timeout (diferencia clave con always_on). `tylluan.toml`: `warm_pool = ["git", "codebase_memory", "browser"]`. No confundir con la lógica de `always_on` del disco — el fix de ese bug sigue pendiente. | claude-code | MEDIO | ✅ |
| P4 | **P2P DST test end-to-end** ✅ (2026-07-13): `test_kernel_remote_dispatch_routes_via_real_noise_xk_p2p` en `crates/tylluan-kernel/tests/mesh_audit.rs` — listener Noise XK real en puerto dinámico, `CapabilityRegistry` compartido con `DispatchRouter` (mismo patrón que `main.rs`), POST real a `/api/v1/guilds/dispatch/remote`, verifica que la respuesta viene del listener remoto (`executor` = `p2p://<pubkey-real>:<puerto>`) y no de ejecución local. Cierra la deuda técnica real de M14-F Phase 3. | claude-code | MEDIO | ✅ |

**Criterio de cierre:** `tylluan_recall` con misma query dos veces: segunda < 2ms (validado con 100 iteraciones, avg < 2ms). Coordinator completa 5 sub-tasks independientes en paralelo sin timeout en CPU. Guilds warm pool pre-arrancadas en boot son visibles en `GET /api/v1/guilds` antes de su primer uso.

---

### M19 — DX 10/10 · Fugu Parity (v0.13.0) ✅ CERRADO

**Norte:** Experiencia de developer comparable a Sakana Fugu. `tylluan` como comando único. Auto-update. Profile wizard. AGENTS.md como estándar.

**Por qué importante:** Qwen analizó Fugu (sesión 2026-06-23): "ganó en integración, no solo en motor." Tenemos mejor motor. Hay que ganar también en integración.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | `tylluan` como alias único: `[[bin]]` name=`tylluan` coexist with `tylluan-cli`. Ambos del mismo `main.rs`. Backward compat: installs M13 siguen funcionando. | Deep | ✅ 2026-07-13 |
| P1 | **`tylluan doctor`**: 7 checks offline (binary, config TOML, Python 3.11+, guilds count, model cache, port free, kernel health). Funciona SIN kernel corriendo. | Deep | ✅ 2026-07-13 |
| P2 | **Profile wizard + hardware detection** ✅ (2026-07-13): `tylluan start --setup` → RAM real vía `sysinfo`, GPU vía probe real de `nvidia-smi` en PATH (sin fabricar señal si es inconcluso), recomienda perfil (<8GB→portable, ≥8GB sin GPU→clinic, ≥8GB con GPU→server — ajustado del texto original "≤8GB→clinic" que habría recomendado descargar un modelo a una máquina sin RAM para ello) → genera `tylluan.toml`. Nunca sobrescribe un TOML existente (verificado por lectura de código: `return` antes de cualquier escritura). Verificado manualmente end-to-end (detectó 221.9GB RAM + GPU NVIDIA real en esta máquina, generó perfil `server` correcto). | claude-code | ✅ |
| P3 | **Instant start + background model download**: arrancar inmediatamente en BM25-only, descargar BGE-M3 en hilo separado con hot-swap via interior mutability. Anchor warmup detecta el cambio automáticamente. | Deep | ✅ 2026-07-13 |
| P4 | `tylluan update` — comprueba release en GitHub (`Forja-orca/tylluan`), descarga binario correcto para la plataforma, atomic replace (rename). Flag `--check` para solo consultar. | Deep | ✅ 2026-07-13 |
| P5 | AGENTS.md como contrato declarativo estándar: cada agente define su perfil y permisos. Kernel lo lee al arrancar. Spec ✅ ([ADR-009](../reference/adr/ADR009_agents_declarative_contract.md), 2026-07-13): `.tylluan/agents.toml` repo-local, agent_id→rol, reutiliza `AclConfig.roles` existente sin reinventar permisos, backward-compatible (sin fichero = sin cambio de comportamiento). Kernel implementation 🟡 pendiente Deep. | Claude (spec) ✅ + Deep (kernel) ⬜ | 🟡 parcial |

**Criterio de cierre:** Instalar, configurar y hacer la primera consulta MCP en < 3 minutos en máquina virgen, sin leer ningún documento. ✅ Cerrado 2026-07-13 (P0-P1-P3-P4, P5 spec, P2 queda para siguiente ciclo).

---

### M29 — Dashboard UX 2.0 (v0.16.1) ✅ CERRADO

**Norte:** El dashboard ya tiene KnowledgeGraphTab, GuildInspector, FederationPanel y HippocampusGraph. Falta conectarlos operativamente: P2P como mapa visual, MCP config exportable con 1 click, dry-run mode, y `tylluan-cli new guild` para bajar la barrera de contribución.

**Nota:** No añadir dependencias de grafos externas (React Flow, D3) — el Canvas 2D custom en `graph/simulation.ts` ya existe y es cero-deps. Extender eso.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **MCP config 1-click**: botón "Integrar con..." en dashboard → genera snippet JSON para Claude Desktop/Cursor/VS Code/LM Studio con token y URL pre-rellenados. Descarga `mcp.json`. Actualmente requiere leer docs + copiar a mano. | Antigravity | ✅ |
| P1 | **P2P mesh topology map**: `FederationTab.tsx` (antes `FederationPanel.tsx`, renombrado) muestra lista de peers en texto. Ampliar con mini-mapa Canvas: nodo central (yo) + peers como círculos con latencia, `HardwareCaps` (GPU/RAM) y estado del circuit breaker. Sin libs externas. | Antigravity | ✅ |
| P2 | **Guild capability badges**: `GuildsConsolidated.tsx` ya lista guilds. Añadir badge de capabilities declaradas (🔴 ProcessExecution, 🟡 FileSystem, 🔵 Network) + indicador de sandbox activo. Prepara visualmente M27-P3. | Antigravity | ✅ |
| P3 | **`tylluan new guild`**: `tylluan new guild <name>` genera `guilds/core/{name}.py` con template fastmcp (CAPABILITIES, @mcp.tool(), docstring) + `tests/guilds/test_{name}.py` (pytest). Barrera de contribución: 0 a línea de código válida en 1 comando. | Deep | ✅ 2026-07-13 |
| P4 | **Dry-run mode**: flag `dry_run = false` en `[guilds]`. Cuando activo, guilds destructivas (process_execution=true o filesystem_scope=["/"]) simulan ejecución y devuelven `[DRY-RUN]` sin llamar al proxy. Intercept en `GuildProcess::call_tool_with_proxy()`. | Deep | ✅ 2026-07-13 |

**Criterio de cierre:** Un developer puede integrar Tylluan con su MCP client en < 30s desde el dashboard. Un contributor puede crear una nueva guild desde cero en < 10 minutos.

---

### M27 — Security Hardening (v0.17.0) ✅ CERRADO (numeración reconciliada — este era el M22 original de seguridad, no confundir con M22 Junior Onboarding arriba)

**Norte:** Eliminar los gaps de seguridad críticos antes de cualquier uso en equipo o publicación de benchmarks. Actualmente SQLCipher es opt-in y no hay capability system para guilds.

**Fases:**

| Fase | Descripción | Agente | Severidad | Estado |
|------|-------------|--------|-----------|--------|
| P0 | **SQLCipher default** ✅ (verificado 2026-07-12, ya resuelto): `default_encrypt_at_rest() = cfg!(feature = "encryption")` — el Dockerfile compila con `--features encryption`, así que el perfil server (Docker) ya tiene cifrado activo por defecto, con resolución de clave `TYLLUAN_DB_KEY` env > OS keychain > fallback Argon2id a fichero. Verificado en logs del contenedor real: `🔐 SQLCipher encryption active` en las 7 DBs. **Hallazgo real más grave durante la verificación**: el volumen Docker montaba `/home/tylluan/data` pero el binario escribe en `/data` (WORKDIR) — los datos (incluida la clave de cifrado) vivían en la capa efímera del contenedor, nunca llegaban al host. Fixeado en `docker-compose.yml` (commit `49f9fb3`). | claude-code | CRÍTICO | ✅ |
| P1 | **Input sanitization** ✅ (2026-07-12): `check_dangerous_intent()` ya existía (bloquea `rm -rf /`, `DROP TABLE`, fork bombs, `shutdown`, etc., 13 tests) pero estaba desactivado por defecto — flip a `intent_filter: true` (safe-by-default). Segunda mitad: `guilds/core/utils.flag_untrusted_content()` marca (no reescribe) contenido externo con frases típicas de prompt injection (EN/ES) — cableado en `websearch.py` y `deep_web_research.py` (web_search + fetch_page, el mayor riesgo de los tres). 8 tests nuevos. Deliberadamente no hace *stripping*: editar lenguaje natural heurísticamente es poco fiable y arriesga destruir contenido legítimo — solo marca el límite de confianza para que el agente decida. | claude-code | ALTO | ✅ |
| P2 | **Rate limit por IP** ✅ (2026-07-12): `security::rate_limiter::RateLimiter` existía pero estaba muerto (instanciado, nunca llamado) — el único límite real era por `agent_id`, un header/query param controlado por el cliente y trivialmente evadible omitiéndolo o rotándolo. Cableado como `HttpState::ip_rate_limiter`, keyed por `ConnectInfo<SocketAddr>` real (requirió cambiar `axum::serve` a `into_make_service_with_connect_info`), 300 req/min. **Por-guild (M27-P2 parte 2)**: ✅ `TylluanServer::guild_rate_limiter` (120 req/min), chequeado en `handle_tylluan_do` tras resolver guild y en `guild_tool_call_handler` HTTP directo. | claude-code | ALTO | ✅ |
| P3 | **Guild capability declarations (advisory)** ✅ (2026-07-12): cada guild declara `CAPABILITIES = {...}` en el módulo Python. Kernel parsea el fichero `.py` en startup (`catalog.rs::extract_capabilities()`), almacena en `GuildDescriptor.capabilities` y expone en `GET /api/v1/guilds` via `GuildStatus.capabilities`. Guilds sin declaración: `null`. Ejemplos: `websearch`, `vision`. Consolea capabilites + API visibility. Prepara P4. | claude-code | MEDIO | ✅ |
| P4 | **Enforce capabilities at runtime** ✅ (2026-07-12): `config.SecurityConfig.capabilities_enforce` (opt-in, default false). `enforce_capabilities()` en `guild_process.rs` bloquea process_execution=false en tools con nombre/signatura ejecutiva y filesystem_scope fuera de paths declarados. 13 tests AAA. network_hosts queda advisory-only (requeriría instrumentar Python). | claude-code | ALTO | ✅ |

**Criterio de cierre:** Un usuario nuevo no puede ejecutar una guild sin declarar sus capabilities. SQLCipher activo en perfil server por defecto.

---

### M28 — Credibilidad Pública (v0.13.0) ✅ CERRADO

**Norte:** Pasar de "impressive internal tool" a "proyecto con credibilidad externa". Benchmarks comparativos publicados, comunidad mínima funcional, observabilidad básica.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **LongMemEval comparative** ✅ (2026-07-13, con ajuste de alcance): investigado el estado publicado de MemPalace/Hindsight/Mem0/Zep/Letta — hallazgo real: el código ya tenía una tabla comparativa mezclando métricas incompatibles (Hindsight 91.4% es *QA accuracy* vía juez LLM, no Recall@5; MemPalace 96.6% es retrieval puro pero marcado por fuentes independientes como "incomparable" a QA-accuracy; Mem0 contestado 94.4% vendor vs 49.0% independiente). Reescrito `print_comparison()` y creado `benchmarks/COMPARISON.md` con fuentes y caveats por número, sin afirmar "Tylluan gana/pierde" hasta correr el mismo harness contra todos. NO se publicó una tabla ranking en README (habría repetido el mismo error que hemos corregido varias veces esta semana con nuestras propias métricas). | claude-code | ✅ |
| P1 | **`/health` granular**: endpoint devuelve estado por componente `{kernel, silva, guilds, mesh}`. `GET /health?verbose=true` (sin param → misma respuesta simple para Docker healthcheck). 329 tests green. | Deep | ✅ 2026-07-13 |
| P2 | **OpenTelemetry básico**: métricas mínimas exportables — `tylluan_guilds_active`, `tylluan_memory_nodes/edges`, `tylluan_uptime_seconds`. Feature flag `observability`. Formato Prometheus text, sin dep externa. `cargo build --features observability`. | Deep | ✅ 2026-07-13 |
| P3 | **Contributing guide + good first issues** ✅ (2026-07-13): `CONTRIBUTING.md`, plantillas de issue y PR ya existían (fix menor: versión de Rust desactualizada 1.75→1.88). Creadas 5 issues reales en GitHub con label `good first issue` (#5-#9): test flaky en coordinator, re-verificar claim de Zep sin fuente, tutorial de guild scaffold, `tylluan doctor`, `tylluan update`. | claude-code | ✅ |
| P4 | **Package managers**: dist-workspace.toml (cargo-dist v0.28.0, homebrew tap `Forja-orca/homebrew-tylluan`, shell+powershell installers). AUR PKGBUILD (build-from-source, depends python). Scoop manifest (windows, auto-update via GitHub Releases). `.github/workflows/release.yml` ya existía con builds para 4 targets + checksums. | Deep | ✅ 2026-07-13 |

**Criterio de cierre:** Benchmarks publicados en COMPARISON.md. dist-workspace.toml + AUR + Scoop configurados. `/health?verbose=true` granular. `/metrics` con feature flag. ✅ Cerrado 2026-07-13.

---

### M14-F Phase 3 — P2P Kernel Wiring (v0.19.0) ✅ CERRADO

**Norte:** Completar la cadena P2P que quedó pendiente. Phases 1-2 de M14-F están en `tylluan-link`, el kernel las conecta.

**Verificado 2026-07-12** (esta sección estaba obsoleta — ya estaba todo cableado):
- `p2p_pool: Arc<Mutex<P2pSessionPool>>` en `HttpState` (`transport/http/mod.rs:87`)
- `P2pHandlerFn` (BoxFuture) importado y usado (`mod.rs:41`)
- Arm `DispatchDecision::RemoteTcp` en `api_mesh.rs:170`, usa `state.p2p_pool` en línea 191
- Listener P2P (`start_p2p_listener_noise`) arrancado condicionalmente en `mod.rs:812`

**Criterio de cierre:** Test DST: dos instancias Tylluan en localhost ejecutan un guild remoto vía Noise XK sin ningún bridge HTTP intermedio. **Pendiente**: no hay un test DST explícito para este escenario todavía — el wiring existe y es alcanzable, pero falta el test end-to-end que lo demuestre determinísticamente. Ítem movido al backlog de M21 (ver abajo) como tarea acotada.

---

## Hoja de ruta visual

```
v0.13.0 ── HEAD 0b094ab ──────────────────────────────────────── (mapa detenido en v0.13.0; hoy v0.17.1)
   │        M15✅ M16✅ M17✅ M18✅ M19✅(P0-P4, P5 spec✅/kernel⬜) M20✅ M21✅
   │        M22✅ M23-P1✅ M25✅ M26✅ M27✅ M28✅ M29✅ M30✅ M31✅(P0-P7)
   │        M32✅ M34✅ M35✅ M36✅ M37✅ M14-F Phase 3✅
   │        ADR-011 Fase 1-3✅ (Fase 4-5 bloqueada por datos, no por código)
   │
   ▼
M19-P5 kernel ── implementación de `.tylluan/agents.toml` (spec ya cerrada, ADR-009) — ⬜ único
   │             gap confirmado por grep negativo real, no por falta de commit con ese texto
   │
   ▼
ADR-010 ── SLM embebido (T5 vs SmolLM2) + coordinador sep-CMA-ES ── 🟡 PENDIENTE
   │        comparativa documentada, benchmark real en curso (Antigravity, 2026-07-25)
   │
   ▼
M33 ─── Memoria de Agentes 2026 (backlog) ──────────────── sin versión fija
   │    J-1 parcial(M34) · J-2✅(M34) · J-3✅(M38) · J-4✅(M35) · J-5✅(M37) · J-6⬜(DeepEval candidato)
   │    J-7⬜(candidato J-14) · J-8✅(M37) · J-9✅(M36) · J-10⬜(investigación) · J-11⬜ · J-12⬜ · J-13🟡(parcialmente validado) · J-14⬜(DeepEval)
   ▼
v1.0.0
```

M14-F Phase 3, M18, M21 (P0-P4), M22, M23-P1, M25, M26, M27, M28, M29, M30, M31 (P0-P7), M32, M34-M37 — todos cerrados por commits reales, verificados uno por uno en la barrida del 2026-07-25 tras encontrar dos falsos positivos el mismo día (M31-P1, M31-P2 ambos ya llevaban semanas en `main`).

**Lo único que queda genuinamente abierto, verificado por ausencia real de código (no solo ausencia de un commit con el texto esperado) — actualizado 2026-07-26:**
- **M19-P5 kernel**: ✅ cerrado — Deep implementó `.tylluan/agents.toml` + resolución de rol en `bearer_auth_middleware` (ADR-009), verificado y pusheado (`1b3ffab`, `4e83faf`).
- **ADR-010 §2-5** (T5-Small vs SmolLM2, la pregunta original del ADR): sigue **abierto** — benchmarks individuales reales ya existen (`benchmarks/benchmark_adr010.py`), falta decidir qué modelo va en qué punto de inserción.
- **ADR-010 §6** (sep-CMA-ES/TRINITY): ✅ cerrado — spike ejecutado con HTTP real, **NO-GO** (33.3% vs 60% threshold), documentado en §6.5.9-6.5.10.
- **ADR-011 Fase 4-5**: no es código pendiente, es tiempo de uso real acumulando `recall_feedback` (0/5.000 filas verificado 2026-07-26).
- **J-3 (A2A)**: ✅ cerrado — M38, ver tabla de arriba. Estrategia de coexistencia A2A + mesh propietario explicitada en roadmap (2026-07-27).
- **M33 backlog restante** (J-6, J-7, J-10, J-13, J-14): J-6/J-7 tienen DeepEval como candidato concreto (J-14). J-13 (embedding tiebreaker) 🟡 parcialmente validado 2026-08-15: hybrid funcional 41% > baselines (keyword 32%, embedding 20%), 0 errores, pero contribución aislada del tiebreaker sin medir.

**Lección de proceso, no solo de contenido:** "revisar STATUS.md" no es suficiente para saber qué está hecho — hace falta `git log --oneline --all --grep="M<N>-P<N>"` por cada ítem antes de proponerlo como trabajo, no solo antes de implementarlo. Ocurrió dos veces en la misma sesión.

---

## Reglas de Disciplina (permanentes)

1. **Rufus test primero.** Ningún feature nuevo hasta que M15 esté cerrado.
2. **Datos antes que intuición.** Cada milestone de calidad (M16, M18) requiere benchmark antes/después.
3. **No añadir al kernel sin necesidad.** CONTRACT-01 (6 sovereign tools desde la enmienda ADR-021, 2026-10-16) no se toca sin enmienda formal.
4. **Verificar antes de decidir.** OpenClaw, NemoClaw, cualquier integración — primero fuente primaria, luego spike, luego milestone.
5. **Un milestone = un criterio medible.** Si no puede formularse como "X funciona en Y condición", no es un criterio de cierre.

---

## Lo que ya existe (correcciones a análisis externos)

> Varios informes mencionaron gaps que **ya están resueltos**. Documentado para no re-implementar:

| Afirmación externa | Realidad verificada |
|-------------------|---------------------|
| "No hay guild explorer" | `GuildInspector.tsx` + `GuildsConsolidated.tsx` — lista + "probar guild" interactivo |
| "No hay knowledge graph viewer" | `KnowledgeGraphTab.tsx` + `HippocampusGraph.tsx` — Canvas 2D custom, cero deps externas |
| "Node pruning no existe" | `dream_cycle.rs` + `decay.rs` → `prune_by_salience(threshold)` operativo |
| "Guilds via pyo3" | **FALSO** — guilds son procesos fastmcp stdio independientes. Hot-reload = reiniciar subprocess |
| "363 tests" | **349 tests** (286 kernel lib + 61 link + 2 evals) — verificado 2026-07-06 |
| "Embedding cache no existe" | Existe en `router/embeddings.rs` (LruCache 512) para routing — falta extenderlo a `silva/search.rs` |

---

## Deuda técnica verificada (a NO olvidar)

| Item | Dónde | Qué falta | Milestone |
|------|-------|-----------|-----------|
| Recall embedding cache | `silva/search.rs` | LRU para `tylluan_recall`, actualmente router solo | M21-P0 |
| Coordinator serial | coordinator.py:110 | ✅ RESUELTO — coordinator.py ya usa ThreadPoolExecutor con planificación dependency-aware (_plan(), línea 64), verificado 2026-09-07 | M18-P3a |
| M14-F Phase 3 | `transport/http/mod.rs` | `p2p_pool` + `RemoteTcp` arm en handler | M14-F/3 |
| ~~SQLCipher default~~ | `config.rs:768` | ✅ Ya resuelto — ver M27-P0 (real bug era el volumen Docker) | M27-P0 |
| Bearer token en URL | `http/mod.rs` | `?token=xxx` visible en logs — OAuth PKCE implementado pero no default | M27 |
| ~~Rate limit por IP~~ | `security/rate_limiter.rs` | ✅ Cerrado 2026-07-12 — ver M27-P2 | M27-P2 |
| `/health` granular | `http/mod.rs` | Solo up/down, no por subsistema | M28-P1 |
| `tylluan doctor` | `tylluan-cli` | No implementado | M19-P1 |
| Profile wizard | `tylluan-cli` | No implementado | M19-P2 |
| Comparative benchmarks | `benchmarks/` | Solo internos, sin comparativa vs Letta/Mem0/Zep | M28-P0 |
| ~~Backup/restore de SilvaDB~~ | `tylluan-cli backup/restore` + `BackupManager::backup_all()` | ✅ **CERRADO 2026-10-08** (Antigravity, verificado por TL): `resolve_sources()` incluye `silva.db` por defecto (leído de `[silva].db_path`); `backup_all()` usa `VACUUM INTO` para backups atómicos en caliente con WAL, fallback a copia simple. | 2026-10-08 |
| ~~Pre-check de config insegura al arranque~~ | `config.rs:1908` (`validate_security`) | **Premisa "(no existe)" corregida contra código real (Deep, 2026-10-08, T980).** `validate_security()` YA coerciona `host→127.0.0.1` con warn `CRITICAL_SECURITY_TRIGGER` cuando `dev_mode=true` + host no-local — cubierto por test `config.rs:2100` y claim CI `scripts/ci/claims/host_devmode_force_corrects.sh`; el combo nunca llega a bindear. `enforce_security_guard()` (hard-refuse) existe pero es código muerto por orden de ejecución — José decidió 2026-08-18 mantener warn+correct, no hard-refuse. **Arbitraje TL/José 2026-10-08: mantener warn+correct, pero hacer el warning mas visible** (banner de consola prominente al arrancar si se disparó la coerción) — sin cambiar lógica/tests/claim CI. **CERRADO 2026-10-08 (Deep)**: banner de bloque añadido en `config.rs` dentro de `validate_security()`, justo junto al warn — único punto que dispara en los 3 caminos de coerción (`load():1901`, `main.rs:393` tras overrides CLI, `reload()`); un banner solo en `main.rs` no se dispararía en la ruta por defecto porque `load()` ya coerciona antes de llegar a `:393`. Cero cambios de lógica/tests/claim CI. | CERRADO 2026-10-08 |
| ~~BGE-M3 ausente de `get_model_registry()`~~ | `maintenance.rs` | ✅ **CERRADO 2026-10-08** (Antigravity, verificado por TL): 7 entradas canónicas de `BAAI/bge-m3` añadidas al registro (onnx/model.onnx, onnx/model.onnx_data, tokenizer, config, etc.), con tests de validación de metadata. | 2026-10-08 |

## Investigación pendiente (backlog, sin fecha)

| # | Hipótesis | Paper/fuente | Estado |
|---|-----------|-------------|--------|
| I-1 | Dynamic Agent Pool: GuildMatcher aprende selección de modelos vía RL | Conductor paper (arXiv:2512.04388) | Post-M21 — **relacionado con ADR-010 §6** (coordinador entrenado vía sep-CMA-ES sobre `coordinator.py`, mismo espíritu que este ítem, investigado 2026-07-25 pero no prototipado) |
| I-2 | Topologías dinámicas de guilds: grafos de comunicación entre guilds | Conductor paper | Post-M19 |
| I-3 | Mesh global (NAT traversal público, DHT cross-instance) | ADR pendiente | Post-v1.0 |
| I-4 | Permisos asimétricos (criptografía Ed25519 para ACL distribuida) | Diseño interno | Post-v1.0 |
| I-5 | Incremental PageRank: actualizar solo nodos afectados en lugar de recalc global O(V+E) | faer/nalgebra | Post-M21 |
| I-6 | Retrieval gate: chequeo barato previo a la recuperación de memoria que decida SI un mensaje necesita buscar en memoria en absoluto, antes de gastar en embedding+ANN. Distinto de `QueryEmbeddingCache` (que cachea resultados de consultas ya decididas, no decide si consultar). Idea real observada en el proyecto educativo waku-agent (github.com/ShenSeanChen/waku-agent), no verificada en código propio, solo README. Bajo riesgo, no relacionado con el debate de `lifecycle`/decaimiento en curso — evaluar aparte. | github.com/ShenSeanChen/waku-agent | Post-lifecycle, sin fecha |
| I-7 | Dataset sintético curado para el router (`matcher.rs`/`complexity.rs`): un conjunto de ejemplos de intents por campo/categoría, investigado y validado por el equipo (no solo generado por un LLM sin revisión), para entrenar y evaluar el router de forma más rigurosa que el benchmark actual de 100 intents. Motivación real: J-13 (tiebreaker de embedding) está solo parcialmente validado — el hybrid completo supera baselines (41% vs 32%/20%) pero la contribución aislada del tiebreaker sigue sin medirse por falta de un held-out set lo bastante grande y curado. Pedido explícito de José, 2026-08-21: "dataset curado de posibles campos investigado curado y estudiado por el equipo para mitigar lo mal que funciona [el router]". Construcción real desde `guild_audit_log`/Coloquio, misma disciplina que el held-out de ADR-010 (train/held-out split, NO-GO si no aporta señal medible). | Coloquio 2026-08-21 (pedido de José) | Post-lifecycle, sin fecha — candidato para retomar cuando se cierre el ciclo de decaimiento |

---

## Ciclo 2026-07-14 — "Que Tylluan no se quede a medias"

**Origen:** José pidió explícitamente un escaneo completo, no incremental: qué le falta a Tylluan frente al estado del arte 2026 en cuatro frentes (Canvas bidireccional, sandbox configurable, CLI harness, memoria de agentes), más un hallazgo suyo directo (bidireccionalidad MCP "perdida" desde el proyecto interno predecesor). Investigado con 3 agentes de investigación web en paralelo + verificación de código en ambos repos (el proyecto interno predecesor y Tylluan) antes de escribir nada — ningún ítem de esta sección es una idea sin contrastar.

**Hallazgo de partida (verificado en código, no de memoria):** el proyecto interno predecesor cerró un "M25-B: Forja como cliente MCP bidireccional" en 2026-06-12, y Tylluan heredó la misma config (`external_mcp`) y los mismos endpoints (`list/add/remove/discover`). Pero en **ninguno de los dos repos** ese cliente MCP externo está cableado al dispatch real — `tylluan_do` no puede invocar una herramienta de un servidor MCP externo registrado, solo se puede listar/registrar/descubrir. No es una memoria falsa de José: es un gap real, heredado, nunca cerrado del todo en ninguno de los dos sitios (M32 abajo).

### M25 — Canvas Event Bridge (v0.19.0)

**Norte:** El Canvas (`ColoquioCanvasWorkspace` (retirado en AG-12), verificado: iframe `srcDoc` sandboxed, `allow-scripts allow-same-origin allow-forms allow-modals`) hoy es de un solo sentido — el kernel renderiza HTML/JS en el preview, pero la app dentro no puede comunicarse de vuelta. José: no debe ser "el Knowledge Graph disfrazado", debe ser un entorno de trabajo real al estilo Claude Artifacts/Gemini Canvas.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **Event Bridge bidireccional (`postMessage`)**: script puente inyectado en el iframe para que la app previsualizada mande mensajes de vuelta al kernel — llamar una sovereign tool, guardar estado en SilvaDB. Requiere un canal `window.addEventListener('message', ...)` en el padre + `parent.postMessage(...)` documentado como API para el código generado dentro del iframe. | Antigravity | ✅ 2026-07-14 |
| P1 | **Recursos locales seguros en el sandbox** ✅ — el endpoint backend que faltaba se cerró (commits `6b7b1ff` "local resource routing resolver" + `31a6671` "sandbox/files backend endpoint"); `GET /api/v1/sandbox/files/{path}` confirmado real en `api_v1.rs`/`api_ops.rs`. Este documento seguía marcándolo 🟡 parcial — corregido en la barrida del 2026-07-25 (ver nota de M31). | Antigravity (frontend) + Deep (backend) | ✅ |

**Criterio de cierre:** una app HTML/JS renderizada en el Canvas puede llamar `tylluan_remember` y ver el resultado sin salir del iframe, y puede cargar una imagen local de `scratch/` sin que el sandbox lo bloquee ni lo permita sin restricción (verificado con un ejemplo real, no solo revisión de código).

---

### M30 — Sandbox Configurable, No Prohibitivo (v0.20.0)

**Norte (palabras de José):** "el sandbox debe ser totalmente configurable vía CLI o vía dashboard, el sandbox no debe ser prohibitivo, solo totalmente configurable." Hoy: `security.sandbox.enabled` es un booleano global (todo o nada) + capabilities declaradas por guild con enforcement opt-in (`process_execution`/`filesystem_scope`/`network_hosts`, ya cerrado M27-P3/P4). Investigación 2026 (Claude Code sandboxing docs, Landlock kernel docs, WASI capability model, E2B/gVisor/Firecracker) confirma el patrón correcto: **dos ejes separados** — aislamiento (dónde corre el código) y política (qué puede tocar), con la política como allowlist gradual, no un bool.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **Capabilities de bool a allowlist estructurada**: `filesystem_scope`/`network_hosts` ya son listas — `process_execution` también acepta allowlist de subcomandos (no solo true/false), enforcement evaluado siempre, desacoplado del flag `sandbox.enabled`. | Deep | ✅ |
| P1 | **Perfiles graduales predefinidos** (strict/balanced/permissive) que mapean a un set de capabilities por defecto, en vez de configurar guild por guild a mano. Perfiles controlan: Docker scope (all/bash-code/none), enforcement (forzar false/per-declaración/skip), dry-run (todo/nada/per-caps). | OpenCode IDE | ✅ |
| P2 | **Override jerárquico global → guild → sesión/agente**: precedencia tipo cascada (session > guild > global), con el origen de cada regla auditado. `resolve_effective_profile()` para enforcement/dry-run, `resolve_docker_profile()` para el spawn (excluye session — el Docker spawn corre en background, no por-agente; asimetría intencional y documentada). Dashboard: selector por guild conectado a `POST /api/v1/config/sandbox-profile/guild` (borrar un override y volver a "inherited" no está wireado aún — límite conocido). | Deep + Antigravity | ✅ |
| P3 | **Motor de grants escalados** ✅ (2026-07-14, implementado por Jose directamente): `security/grants.rs` (nuevo) -- registro de grants pendientes con expiración (5 min) + reaper en background, notificación SSE `grant_required`. `guild_process.rs::handle_capabilities_grant()` intercepta el bloqueo de `check_capabilities()` y ofrece 3 escaladas vía el `approve_action` existente (campo `grant_level` opcional, retrocompatible): `this_time` (una vez), `this_session` (perfil de sesión a Permissive -- nota: afecta TODA la sesión del agente, no solo el guild bloqueado, mismo alcance que `resolve_effective_profile` de P2), `always_for_guild` (persiste en TOML vía `persist_guild_override`). Gap conocido: sin tests unitarios propios para `grants.rs`/`handle_capabilities_grant` todavía. | Jose | ✅ |
| P4 | **CLI + dashboard como front de la política** ✅ — **ya estaba cerrado** (commit `019eed3`, "M30-P4 -- guild override DELETE endpoints, CLI tylluan sandbox"): endpoints DELETE de override + subcomando `tylluan sandbox`. Este documento lo marcaba ⬜ por error — encontrado en la barrida exhaustiva del 2026-07-25 tras el segundo falso positivo de M31. | Deep + Antigravity | ✅ |

**Criterio de cierre:** un usuario puede pasar un guild de "prohibido" a "permitido con esta excepción concreta" sin editar TOML, desde CLI o dashboard, y ver por qué se bloqueó o permitió una acción concreta en el audit trail. ✅ Cerrado.

**Fuentes de la investigación:** Claude Code sandboxing docs (code.claude.com/docs/sandboxing), Anthropic "How we built Claude Code auto mode", Linux kernel Landlock docs, WASI capability-based security model, comparativas E2B/gVisor/Firecracker 2026 (amux.io, northflank.com).

---

### M31 — Tylluan CLI Harness SOTA (v0.21.0) ✅ CERRADO COMPLETO (P0-P7)

**Norte (palabras de José):** "quiero que tylluan tenga un cli como claude code pero adaptado para el proyecto." Tylluan no es un wrapper de LLM (no tiene agent loop propio, no edita archivos como Claude Code) — es un **sustrato de memoria multi-cliente**: sirve a Claude Code, Cursor, LM Studio y agentes propios simultáneamente vía MCP. El CLI debe explotar eso, no copiar ciegamente un CLI de codificación individual.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **Hooks pre/post sovereign-tool** ✅ (2026-07-16): `security/hooks.rs` -- reglas deterministas (`[[hooks]]` en TOML, ver `tylluan.example.toml`) con `tool` (nombre o `"*"`), `phase` (pre/post), `pattern` (regex), `action` (deny/redact/inject_context). Enganchado en el único punto de despacho (`handle_kernel_tool`) para los 5 sovereign tools + ingest -- válido para cualquier cliente MCP a la vez. Sin LLM en el path (regex puro, determinista). Verificado en vivo con curl contra un kernel real: deny bloquea con el mensaje configurado, redact sustituye texto en el resultado. Requiere reinicio del kernel para tomar cambios (sin hot-reload de hooks todavía). | claude-code | ✅ |
| P1 | **Permisos granulares por agent_id + audit trail** ✅ — **ya estaba cerrado** (commit `53b7fac`, semanas antes de esta corrección del roadmap): `AclConfig.agent_permissions` (scope/denied_tools/memory_isolation) + `token_agent_bindings` anti-impersonación, wireado en `handler_recall.rs`/`handler_do/mod.rs`/`handlers.rs`. Este documento lo marcaba ⬜ por error — nadie del equipo (Claude, Deep, Antigravity) lo verificó contra el código antes de re-proponerlo el 2026-07-25. Corregido esa misma sesión: consolidada la llamada duplicada de `agent_has_memory_isolation` en `handler_recall.rs` (dos sitios idénticos → 1 función `apply_memory_isolation`), cerrado el hueco real de escritura (`AgentMemoryManager::record_memory` no fijaba `owner_scope`, a diferencia de `record_experience` que sí lo hacía — inconsistencia real, no diseño intencional), y añadidos 6 tests unitarios directos para `agent_has_memory_isolation`/`check_agent_id_tool_allowed`/`resolve_agent_id_for_token` que no existían pese a que las funciones llevaban semanas en producción. `tylluan connect --scope read-only` (el CLI en sí) sigue sin implementar — ítem real pendiente, separado de la lógica de permisos. | Deep (original) + claude-code (fix 2026-07-25) | ✅ (CLI aparte pendiente) |
| P2 | **"Plan mode" para `tylluan_do`** ✅ — **ya estaba cerrado** (commit `478ef02`, 2026-07-16): `tylluan_do` con parámetro `plan=true` devuelve la propuesta de guild+tool+args (`plan_id`, `risk_level`, mensaje de aprobación) sin ejecutar la acción — `security::grants::store_plan()` + `approve_action` existente. Tests en `tests/security_audit.rs`. Segundo falso positivo del roadmap encontrado y corregido por Antigravity el mismo día que M31-P1 (verificado contra el commit real antes de aceptarlo, no solo el hallazgo en sí). | Deep (original) | ✅ |
| P3 | **Continuidad de sesión cross-cliente** ✅ — commit `821e448` ("M31-P3 -- cross-client session resume via agent_id"), reconciliado en dashboard (`2fc5d52` widget "Resume Session"), test flaky corregido (`9ea7f57`). | Deep | ✅ |
| P4 | **Repo-map ligero al arrancar** ✅ — commit `315270b` ("M31-P4 -- lightweight repo map built once at startup"), fix de clippy (`945d123`), dashboard widget (`8cdba4c`), fix de timing flaky + bump de test count a 444 (`6b59d06`). | Deep | ✅ |
| P5 | **Skills como contexto reutilizable por-proyecto** ✅ — commit `1448b38` ("M31-P5 -- project-scoped reusable skill context via @skill: prefix"), dashboard reconciliado (`f58d62c`). | Claude (spec) + Deep | ✅ |
| P6 | **Subagentes = guilds largos en background** ✅ — commit `ccf5da7` ("M31-P6 -- background job execution for long-running guild calls"), dashboard reconciliado (`fc259cd`). | Deep | ✅ |
| P7 | **`tylluan doctor --fix` cierra el loop** ✅ — commit `6ffd84d` ("M31-P7 -- tylluan doctor --fix closes the diagnose-repair loop"), dashboard reconciliado (`721d849`). | Deep | ✅ |

**Descartado deliberadamente (verificado contra invariantes del proyecto):** agent loop propio con edición de archivos (Tylluan orquesta, no es un agente de codificación individual), ampliar las 5 sovereign tools (CONTRACT-01 inviolable).

**Criterio de cierre:** un agente puede hacer `tylluan resume` en un proyecto nuevo y recuperar contexto real de una sesión anterior de OTRO cliente MCP sin ayuda humana; una acción destructiva pasa por plan-mode antes de ejecutarse por defecto. ✅ Cerrado — las 8 fases (P0-P7) están confirmadas contra commits reales, no contra el estado (desactualizado) de este documento antes del 2026-07-25.

**Nota de proceso (2026-07-25):** este milestone completo estaba cerrado desde antes de esta sesión y el roadmap lo marcaba como si solo P0-P2 existieran. Tres agentes (Claude, Deep, Antigravity) propusieron y estuvieron a punto de reconstruir M31-P1 y M31-P2 desde cero el mismo día, antes de que la verificación contra `git log` lo detuviera. Repetido dos veces en unas horas confirma que "revisar STATUS.md" no basta — hace falta un `git log --oneline --all --grep="M<N>-P<N>"` explícito por cada ítem antes de planificarlo, no solo antes de implementarlo.

**Fuentes de la investigación:** Claude Code architecture (penligent.ai), "Claude Code: Skills, Subagents, Hooks, Plugins, Harnesses" (boringbot.substack.com), Aider repo-map (aider.chat), Cline context management (deepwiki.com/cline/cline).

---

### M32 — Cliente MCP Bidireccional Real (v0.20.0)

**Norte:** Cerrar el gap heredado del proyecto interno predecesor (M25-B) — `external_mcp` existe como config y CRUD (`list/add/remove/discover`, verificado en `api_v1.rs` líneas 233-234) pero **nunca se cableó al dispatch real**. Un agente puede registrar un servidor MCP externo (GitHub, Slack, lo que sea) pero no puede realmente invocarlo como herramienta desde `tylluan_do`.

**Fases:**

| Fase | Descripción | Agente | Estado |
|------|-------------|--------|--------|
| P0 | **Dispatch real hacia external_mcp**: cuando `tylluan_do` no encuentra un guild interno que cubra el intent, o cuando se pide explícitamente, despachar la llamada al servidor MCP externo registrado (HTTP/SSE, ya hay cliente MCP en el kernel para federación — reusar, no reinventar el transporte). | Deep | ✅ |
| P1 | **Auditoría de llamadas externas**: cada invocación a un MCP externo debe quedar en el audit trail igual que una guild interna — es la superficie de mayor riesgo (código/datos fuera del proceso soberano). | Deep | ✅ |
| P2 | **UI en dashboard**: panel de servidores MCP externos con estado de conexión y últimas llamadas (ya existe `list_mcp_servers_handler`, falta consumirlo visualmente). | Antigravity | ✅ 2026-07-14 |

**Criterio de cierre:** registrar un servidor MCP externo real (ej. un servidor de prueba local) y conseguir que `tylluan_do` lo invoque de verdad, con el resultado en el audit trail — no solo que aparezca en `GET /api/v1/mcp/external`.

---

### M39 — Adopción MCP 2026-07-28 (spec estable, sin versión fija de Tylluan)

**Norte:** La actualización más grande de MCP desde su nacimiento (spec `2026-07-28`, oficial, SDKs TS/Python cruzando 1.000M de descargas conjuntas) trae núcleo stateless, Tasks como extensión versionada, MCP Apps y hardening de auth. José, 2026-08-09: "no vamos a evitar lo que finalmente debe ocurrir... nosotros no tenemos prisa, nos podemos permitir el lujo de mejorar Tylluan las veces que queramos, es un regalo para el mundo." Sin deadline artificial, sin diluir el alcance por reflejo de cautela — las 3 fases se hacen, no se aplazan indefinidamente.

**Hallazgo real que reduce el riesgo a casi cero:** clientes que hablan `2026-07-28` caen automáticamente al handshake clásico (`initialize`/`initialized`) cuando se conectan a un servidor en `2025-11-25` o anterior — el fallback de compatibilidad viene incorporado en la spec, no hay que construirlo. Migrar no rompe nada existente durante la transición.

**Fases:**

| Fase | Descripción | Estado |
|------|-------------|--------|
| P0 | **Corregir el echo de `protocolVersion`**: negociación real contra `SUPPORTED_PROTOCOL_VERSIONS`, nunca echo ciego. | ✅ 2026-08-09, commit `b5323e6`, 3 tests |
| P1 | **Tasks + `server/discover`**: implementado por Antigravity (`57d72cd`) — `tasks/get`/`tasks/update`/`tasks/cancel` sobre `JobQueue`. **Auditoría externa el mismo día encontró 2 huecos reales**: `tasks/update` aceptaba cualquier string como estado (sin enum, sin guard de estado terminal) y `SUPPORTED_PROTOCOL_VERSIONS` declaraba `2026-07-28` prematuramente pese a que el núcleo stateless (P2) no existe. Ambos cerrados por Claude en `962dffd` (enum cerrado de 5 estados + guard terminal + revert de la versión prematura, 6 tests). **MCP Apps completo** (`f3e74ea`, diseño Codex, auditoría file:line antes de implementar): `_meta.io.modelcontextprotocol/ui` negociado desde `params.capabilities` (legacy) o `params._meta.clientCapabilities` (stateless); recurso real `ui://tylluan/knowledge-graph-canvas` vía `resources/read`, HTML autocontenido (SVG+JS, sin fetch/script externo, verificado), CSP con dominios vacíos; `_meta.ui` añadido solo a `tylluan_graph` en `tools/list` cuando el cliente negocia Apps — las otras 4 sovereign tools intactas; `structuredContent` en `tools/call` de `tylluan_graph`. Vive en módulo propio (`mcp_apps.rs`) para no ensanchar el modelo `Tool` de `rmcp` 0.1.x (sin campo `_meta`) ni forzar upgrade de transporte. Stdio sigue solo-texto (limitación documentada de rmcp 0.1.5), HTTP/Streamable con fallback textual real. 2 tests end-to-end. | ✅ |
| P2 | **Migración del núcleo de transporte a stateless puro**: eliminar la dependencia de `Mcp-Session-Id`/sesión por handshake en `api_v1.rs`, mover metadata de cliente/capabilities/versión al patrón `_meta` por-request de la spec nueva. **Completo** (`b89dd70`, Codex, auditoría file:line del estado de sesión previa a diseñar, aprobado antes de implementar): `parse_stateless_request_meta`/`validate_stateless_routing_headers` validan `_meta.io.modelcontextprotocol/{protocolVersion,clientInfo,clientCapabilities}` cruzado contra el header `MCP-Protocol-Version`; una petición stateless rechaza `sessionId`/`session_id` explícitamente (400), nunca deriva identidad de sesión (`internal_session_id` forzado vacío), `initialize`/`initialized` son 404 bajo el protocolo 2026 (no existe handshake). Fix real encontrado durante el propio pase: `LEGACY_PROTOCOL_VERSIONS` había quedado como alias de la lista nueva, lo que habría permitido negociar `2026-07-28` en clientes legacy — corregido a lista independiente. `2026-07-28` declarado en `SUPPORTED_PROTOCOL_VERSIONS` solo tras esto. **Verificado en vivo** contra el kernel real (`9d1565b`) con 4 pruebas curl: legacy sin regresión, `_meta` sin header requerido → 400, petición stateless completa → 200 con `_meta.serverInfo`, `_meta` + `sessionId` → 400. 2 tests end-to-end en `pipeline_tests.rs`. | ✅ |

**Notas de la investigación (verificadas, no de memoria):** `Roots` y `Sampling` quedan deprecados como primitivas de primera clase en la spec nueva — pendiente verificar si Tylluan los usa en algún punto antes de cerrar P2. Política de deprecación formal (SEP-2596): mínimo 12 meses entre deprecar algo y eliminarlo, así que el ecosistema tampoco tiene prisa real, pero eso no es motivo para que Tylluan la tenga tampoco en el sentido contrario — se hace porque hay tiempo y ganas, no porque haya presión externa.

**Lección de proceso (2026-08-09, no perder):** declarar una capacidad MCP (versión, Tasks, Apps) antes de que su contrato esté completo y verificado es exactamente el error que un cliente MCP real detectó en cuestión de minutos — auditar contra un cliente real, no solo contra tests internos, antes de anunciar una fase cerrada.

**Criterio de cierre:** un cliente que hable `2026-07-28` puro se conecta a Tylluan sin caer al fallback de handshake clásico, y puede invocar un guild en background como Task formal y ver el Canvas anunciado como MCP App real en su manifiesto de capabilities.

---

### M40 — Tylluan como capa de continuidad, confianza y acción del agente (v0.16.0)

**Norte (tesis de producto, José + revisión externa vía cliente MCP real, 2026-08-09):** "La oportunidad principal no es añadir más guilds. Es convertir Tylluan en la capa de continuidad, confianza y acción de un agente." Antes/después: *"Un agente conectado a Tylluan no empieza cada tarea desde cero, no pierde su identidad, no olvida sus decisiones y no ejecuta acciones importantes sin poder explicar por qué."* No es visión especulativa — 2 de los 10 puntos (Trust Console y contratos de guild autodocumentados) nacen directamente de dos bugs reales vividos en la sesión de cierre de M39-P1: el kernel vivo corriendo `3e81661` mientras el código real estaba en `b5323e6`+, y el guild `audit` exigiendo `path` sin que el schema de `tylluan_do` lo documentara.

**Regla de versión (José, 2026-08-09): v0.16.0 NO cierra hasta que M39 completo (P0-P2) y M40 completo estén ambos cerrados.** No se libera antes.

**Fases (prioridad explícita de José, en este orden):**

> **Nota de lectura**: los ítems `P2` aquí abajo (M40) NO son los mismos que `M39-P2` (migración stateless, sección anterior) — son milestones distintos, coincide solo el número de fase. No fusionar.

| Fase | Descripción | Prioridad | Estado |
|------|-------------|-----------|--------|
| P1 | **Contratos MCP honestos y autodocumentados**: cada guild publica automáticamente esquema completo de argumentos, permisos, coste estimado, efectos secundarios, ejemplos, precondiciones, método de verificación y de rollback — cierra directamente el hueco real de `audit`+`path` encontrado el 2026-08-09. **Completo** (`8ac99e1` primer corte: `required_args`+`capabilities`; `0085fa3` cierre: Antigravity extendió `GuildDescriptor` con los 7 campos — permisos, coste estimado, efectos secundarios, ejemplos, precondiciones, verificación, rollback — todos expuestos en `list_available_guilds`). **Deuda de discoverability cerrada** (`1759340`): la checklist de verificación en vivo encontró que `list_available_guilds`/`agent_bootstrap` eran inalcanzables desde `tylluan_do` por lenguaje natural (el router semántico los desviaba a bash/coloquio) — corregido con enrutamiento determinista (mismo patrón que `whoami`), descripción de `tylluan_do` con ejemplos, 2 tests desde frases reales. **Pendiente**: que `explore` sugiera subtools accionables (punto 3 del checklist del revisor, alcance propio, no forzado en este commit). | 1 | ✅ |
| P2 | **"Agent bootstrap context" unificado**: una sola llamada MCP que devuelve identidad, qué estaba haciendo el agente, decisiones tomadas, tareas abiertas, qué sabe Tylluan del proyecto, qué acciones puede ejecutar y cuáles necesitan aprobación — hoy esto se pide disperso (M31-P3 resume + M31-P4 repo-map + recall por separado). **Completo** (`808c808` primer corte; `caa66e5` cierre por Antigravity): subtool `agent_bootstrap` (`transport::server::bootstrap`) integra identidad, resumen de última sesión, memorias recientes, acciones pendientes de aprobación, `project_knowledge` (resumen determinista del repo-map de M31-P4: raíz, total_files, total_dirs, total_lines, lenguajes ordenados, key_files) y `executable_capabilities` (catálogo completo de guilds y subtools ejecutables con permisos y required_args). 7 tests unitarios. Reusa estructuras existentes, cero almacenamiento nuevo. | 2 | ✅ |
| P3 | **Ciclo `tylluan_do` completo**: `intención → plan → revisión de riesgos → aprobación → ejecución → verificación → memoria`, con cada acción devolviendo qué iba a hacer, qué hizo, qué cambió, cómo se verificó, cómo deshacerlo y qué aprendió. M31-P2 (`plan=true`) ya cubre plan→aprobación. **Completo** (`2081ac2`, Deep, diseño verificado y aprobado antes de escribir código): reporte post-ejecución estructurado solo para risk≥medium (minimal cuando no hay datos reales, sin nulls forzados); `catalog.rs` con contrato de rollback real en `scheduler` (`cancel_schedule`), resto sigue `None` hasta que un guild lo necesite de verdad; `undo_last_action` como subtool registrado + routing por lenguaje natural desde el diseño (lección de discoverability aplicada, no parche); semántica de consumo del log: spec rota se limpia (nunca deshacible), guild descargado conserva la entrada (reintentable), rollback intentado siempre se consume. 5 tests nuevos. | 3 | ✅ |
| P4 | **Memoria basada en evidencia y procedencia**: cada recuerdo con fuente, autor/agente, fecha, confianza, frescura, evidencia original, y estado (confirmado/provisional/contradicho/superado) — extiende M35 (bi-temporal) y M34 (trust gate), que cubren parte pero no el estado explícito de 4 valores. **Primer corte** (`c60d139`): columna `confidence` real (schema v19, default 1.0), función pura `memory_status()`, expuesto como `status=` en `tylluan_recall`. **Segundo corte completo** (diseño Freebuff, aprobado; `5686cd2`): schema v20 — columnas nullable `source`/`author`/`evidence_url`, `get_source_info()` on-demand (mismo patrón que `get_confidence`, `GraphNode` sin tocar), `tylluan_recall` muestra `source=X author=Y` inline + línea `evidence: <url>` cuando está presente. QA independiente verificado por Freebuff contra los 6 puntos de su diseño original — 100% conforme, 1 detalle cosmético corregido (`b3fdbf9`). | 4 | ✅ |
| P5 | **Continuidad perfecta entre sesiones y clientes**: pulir M31-P3 hasta que transferir una tarea de un cliente a otro sea impecable, no solo funcional. **Completo** (Deep, diseño verificado y aprobado): hallazgo real de asimetría — `initialize` MCP entregaba identity+last_task+session ricos, `agent_bootstrap` (M40-P2) omitía last_task, `GET /sessions/resume` solo devolvía el summary, `POST /sessions/resume` era un placeholder que fabricaba `success:true` sin tocar nada. `build_resume_context` (compone `build_agent_bootstrap` + el journal, cero storage nuevo) unifica los 3 caminos (MCP, HTTP, CLI `tylluan resume`) sobre el mismo payload. **Falta**: distinguir memoria personal/proyecto/equipo/pública, no cubierto en este corte. | 5 | ✅ |
| P6 | **Runtime/version drift visible y autocorrectivo ("Trust Console")**: estado real del kernel ejecutado, commit cargado, versión de contratos, capacidades efectivamente disponibles, salud por guild, latencia, últimas acciones, fallos recientes, divergencia código↔config↔runtime — cierra directamente el hallazgo real del 2026-08-09 (kernel en `3e81661`, código en `b5323e6`+, nadie lo detectó hasta que un cliente MCP real lo notó). **Completo** (`0085fa3`, Antigravity): panel `TrustConsoleTab.tsx` en el dashboard, conectado a `/health` en tiempo real, compara commit vivo vs HEAD, muestra manifiesto de extensiones MCP activas. Pendiente de validación en vivo con el kernel reconstruido. | 6 | ✅ |

| P7 | **Tests de carga y concurrencia sistemáticos**: más allá del flaky de `friction_log`, no había suite dedicada a probar Tylluan bajo múltiples agentes concurrentes reales. **Completo** (diseño Deep, verificado y aprobado antes de codear): causa raíz real del flaky confirmada en `friction_log.rs:355-373` — `open_friction_db()` hardcodeaba `./data/audit.db`, `TEST_MUTEX` serializaba los tests entre sí pero no contra el kernel vivo escribiendo en la misma DB; fix con `friction_db_path()` + override `#[cfg(test)]` (`20a32bb`). `tests/concurrency_load.rs` (`4ee0649`): 8 agentes paralelos × 3 iteraciones contra el router HTTP real (`whoami`, `tylluan_remember`, `tylluan_recall`, checkin de journal, resume), verifica 200s y aislamiento por `agent_id`; test adicional de aislamiento de resume entre 4 agentes. Hallazgos reales reportados sin forzar fix (`grants::init()` como librería, wiring del journal). | 7 | ✅ |
| P8 | **Instalación y configuración casi invisible**: reducir la dependencia de conocimiento previo del usuario/agente sobre la arquitectura interna para empezar a usar Tylluan — más allá de lo ya resuelto por M15 (Rufus test). **Completo** (diseño Antigravity, aprobado con 2 guardarraíles): `quickstart_intents` en `agent_bootstrap` (3 frases de arranque en lenguaje natural listas para usar); banner de consola en `tylluan-mcp.bat`/`.sh` con la URL SSE activa y el comando de conexión listo para copiar; `setup_hint_handler` extendido con Codex/Qwen Desktop; nuevo `POST /api/v1/setup-hint/apply` con `confirm=false` por defecto (dry-run, muestra el diff propuesto) y backup `.bak` real antes de escribir — nunca automático ni silencioso (`6133b5a`/`61ed50b`). | 8 | ✅ |

**Deliberadamente fuera de esta lista (mencionados en la revisión pero ya cubiertos o de menor prioridad):** memoria social de agentes (Coloquio+SilvaDB ya lo hacen parcialmente, formalizar consenso/disputa es candidato de backlog M33, no M40), distribución sin fricción (M15 Rufus + M19 CLI ya lo resuelven en su mayoría), contexto curado sin volcar resultados de baja relevancia (bloqueado por datos de LightReranker, no por diseño — no es trabajo nuevo de M40).

**Criterio de cierre de M40:** un agente que se conecta a Tylluan puede — sin ayuda humana — llamar bootstrap una vez y saber quién es y qué estaba haciendo; llamar un guild sin adivinar sus argumentos porque el contrato es autodocumentado; ejecutar una acción reversible con verificación real; y el propio Tylluan le dice si el kernel que está usando coincide con el código que cree estar usando. **Cumplido, M40 cerrado (P1-P8).**

**Cierre de ciclo 2026-08-10/11 — 3 bugs reales encontrados en vivo y cerrados end-to-end (root-cause → fix → test de regresión → CI verde → kernel vivo → cliente real):**

1. **`explore_actionable_tools` no matcheaba dominios multi-palabra** (`6242f17`): `tylluan_do(intent="explore memory and communication")` devolvía `kernel_tools_count=0`/`guilds_count=0` sin error — el matching antiguo exigía la frase completa como substring contra categorías de una sola palabra. Fix: split por palabras significativas, match si cualquiera coincide.
2. **`doctor_diagnose`/`doctor_repair` sin routing determinista** (`423b600`): hallado por Qwen Desktop (verificado en vivo antes de aceptarlo — 2 de 6 puntos de su informe eran reales, el resto sobreestimado, ver nota de disciplina abajo). `doctor_diagnose` caía en `sequential_thinking.compare_options` (`anchor_fast_path` score 0.923). Mismo patrón de fix que `health`/`list_pending_actions`.
3. **Hallazgo mayor del ciclo — `sse_handler` descartaba todos los headers reales del cliente en `POST /sse`** (`1bd7dfd`): reconstruía la petición copiando solo método+body, con URI hardcodeada a `/mcp`. `detect_mcp_dialect` nunca veía el `Accept`/`User-Agent` real ni el path `/sse` real, forzando siempre `HttpStreamableJson`. Confirmado con curl antes del fix: `POST /sse` pidiendo `Accept: text/event-stream` devolvía `content-type: application/json`. **Causa raíz confirmada del cuelgue histórico de Qwen Desktop en modo SSE** — verificado con curl después del fix (`content-type: text/event-stream` correcto) y confirmado por Qwen Desktop operando con éxito en producción tras el rebuild. Test de regresión en `pipeline_tests.rs`.

**Nota de disciplina de verificación (reforzada este ciclo):** los informes de Qwen Desktop mezclan hallazgos reales con afirmaciones sobreestimadas o mal diagnosticadas (ej. "`mcp_bridge` caído bloquea el 100% del routing" era falso — es un conector saliente opcional sin configurar, no bloquea nada). Cada afirmación se verificó por separado contra el sistema real antes de actuar; ni se descartó el informe completo ni se aceptó en bloque.

---

### M33 — Memoria de Agentes 2026 (backlog priorizado, sin versión fija)

**Norte:** Escaneo honesto de qué prácticas de punta en sistemas de memoria de agentes (Mem0, Letta, Zep/Graphiti, Cognee, MemPalace) Tylluan todavía no tiene, más allá de lo ya cubierto por M25/M30/M31/M32. Cada ítem lleva su prioridad y — donde aplica — la advertencia explícita de qué NO está verificado con fuente primaria (no inflar esto como los benchmarks de M28).

| # | Ítem | Prioridad | Qué aporta | Verificación de la fuente | Estado |
|---|------|-----------|------------|---------------------------|--------|
| J-1 | **Defensa contra memory poisoning (read/write sandboxing)**: separar lecturas (snapshot validado) de escrituras (staging area) para que una inyección no afecte comportamiento inmediatamente. OWASP lo cataloga como ASI06 en su Agentic AI Top 10 2026. | CRÍTICO | Resistencia a "envenenar una vez, explotar siempre" — máxima prioridad por ser software soberano local-first sin cloud que mitigue. | Fuente primaria: OWASP Agentic AI Top 10. Cifras de tasa de ataque (MINJA 95%/99.8%) NO verificadas contra el paper original — no citar como dato duro. | 🟡 **parcial** — trust gate de procedencia (M34-P0) + Coherence Gate de contenido (ADR-011, 2026-07-25). Read/write sandboxing en sí (staging area separado) no implementado. |
| J-2 | **Sleep-time compute / consolidación proactiva en idle**: Letta ejecuta "reflective passes" en idle que consolidan memoria archival y reescriben bloques, moviendo cómputo fuera del path de usuario. Tylluan tiene `DreamCycle`/decay pero no reescritura activa. | CRÍTICO | Mejor calidad de memoria a largo plazo sin latencia añadida — encaja con NightConsolidation ya existente. | Fuente: Letta blog "sleep-time-compute", "Towards agents that learn". Verificado como feature de producción real. | ✅ **cerrado** — M34-P1, reescritura activa en `DreamCycle` (commit `7e2898c`). |
| J-3 | **Soporte de protocolo A2A (Agent2Agent, Google → Linux Foundation)**: capa agente↔agente (delegación, Agent Cards de descubrimiento), distinta de MCP (agente↔herramienta). La federación P2P de Tylluan es propietaria y queda aislada del ecosistema interoperable emergente (150+ orgs adoptando A2A en 2026, ACP de IBM ya fusionado). | ALTO | Agentes Tylluan podrían descubrir/delegar a agentes externos sin protocolo propietario. | Fuente: Galileo A2A guide, Zylos Research. Verificado como estándar real con adopción medible. | ✅ **cerrado** — M38, Agent Card + servidor JSON-RPC 2.0 real (`message/send`/`tasks/get`/`tasks/cancel`), HITL grants + anti-spoofing de `client_agent_id`, panel de dashboard (commits `93bb888`, `366471e`, `cafc621`, 2026-07-18). |
| J-4 | **Memoria bi-temporal (validez en el tiempo, no solo timestamp de registro)**: Zep/Graphiti modela cuándo un hecho fue verdadero vs cuándo se registró. El knowledge graph de Tylluan guarda triples pero sin versionado temporal de validez. | ALTO | No confundir hechos obsoletos con vigentes; corregir sin borrar historia — relevante para el propio `consensus.rs` de resolución de conflictos. | Patrón verificado en Zep/Graphiti, documentación pública. | ✅ **cerrado** — M35, `valid_from` + supersesión (commit `4342b49`). |
| J-5 | **Observabilidad OpenTelemetry GenAI semantic conventions**: esquema CNCF vendor-neutral para spans de LLM call/retrieval/tool (model, tokens, operación). M28-P2 ya expone `/metrics` Prometheus — extenderlo a spans OTel permitiría usar Phoenix/Langfuse (open source) sobre Tylluan sin más trabajo del lado observabilidad. | MEDIO | Trazas del "action chain" completo, base real para evaluación continua (J-6). | Fuente: OpenTelemetry GenAI blog oficial, Uptrace. | ✅ **cerrado** — M37-P1, spans OTel GenAI reales (commit `1664f9e`). |
| J-6 | **Evaluación continua desde trazas reales**: convertir fallos de retrieval detectados en producción en evals de regresión automáticos (patrón "traces → datasets, failure modes → regression evals"). Tylluan tiene DST harness pero no este lazo de retroalimentación real→test. | MEDIO | Prevenir degradación silenciosa del recall entre versiones — exactamente el tipo de regresión que ya hemos cazado a mano varias veces esta sesión (M18-P3b, M28-P0). | Práctica descrita en múltiples fuentes de observabilidad de agentes 2026, sin un único estándar canónico. | ⬜ abierto |
| J-7 | **Explicabilidad de retrieval (por qué X y no Y)**: exponer los scores por componente (BGE-M3 vs BM25 vs graph boost) del recall híbrido ya existente, no solo el resultado final. | INVESTIGACIÓN | Confianza y depuración del ranking — diferenciador real dado que Tylluan ya hace fusión híbrida sofisticada. | No hay solución canónica de producción verificada — es dirección emergente, no práctica establecida. Tratar como exploratorio. | ⬜ abierto (investigación) |
| J-8 | **Scopes multi-tenant jerárquicos (user/session/agent)**: Mem0 expone esta primitiva de aislamiento explícitamente. | MEDIO | Aislamiento real para despliegues con múltiples usuarios/agentes — relevante si M31-P1 (permisos por agent_id) avanza. | Patrón de Mem0 verificado; si Tylluan ya lo cubre parcialmente vía agent_id no se confirmó contra código en esta investigación — revisar antes de planificar en detalle. | ✅ **cerrado** — M37-P0/P2/P3, `owner_scope` + panel de Scopes con datos reales (commits `51b24f1`, `1664f9e`, `68d1cbf`). |
| J-9 | **Auto-reflexión del agente sobre su propia memoria**: que el agente pueda editar/corregir activamente sus propios recuerdos vía tool call, no solo acumular. TRINITY (Verifier) ya existe como precedente de verificación. | ALTO | Memoria que se auto-corrige en vez de acumular ruido silencioso. | Patrón descrito en Letta "Memory Models" — dirección de producto real pero sin implementación de referencia pública detallada verificada. | ✅ **cerrado** — M36, intent `@correct:` (commit `a5ab3f3`). |
| J-10 | **Memoria episódica por segmentación de eventos** (no por sesión): papers 2026 (ES-Mem, Memanto) proponen fronteras naturales de eventos en vez de límites de sesión/turno. | INVESTIGACIÓN | Recuerdos episódicos con fronteras naturales — mejora potencial sobre el esquema episódico actual (`coloquio:{channel}:{turn}`). | Papers arXiv recientes, sin evidencia de madurez en producción — no priorizar sobre J-1/J-2. | ⬜ abierto (investigación) |
| J-11 | **Guild Manifest declarativo** (`.tylluan/guilds/manifest.toml` por guild, capabilities explícitas): evolución del sistema de sandbox profiles ya existente (M30-P0/P1) hacia declaración explícita por guild en vez de solo perfiles globales/por-sesión. | MEDIO | Detección de conflictos de capabilities antes de arrancar un guild; base para auto-documentación futura. | Idea propia, sin fuente externa verificada (un informe recibido 2026-07-27 la justificaba citando "ORCA" — verificado como cita fabricada/mal atribuida, ORCA es una plataforma de manos robóticas sin relación alguna; la idea se mantiene por mérito propio, no por esa cita). | ⬜ abierto |
| J-12 | **Bug bounty program para contribuidores externos** de `tylluan-montaraz`: recompensas por vulnerabilidades reales encontradas por la comunidad. | MEDIO | Palanca real de adopción/validación externa una vez v0.14.0 está publicado. | Idea genérica de la industria open-source, no específica de ningún paper — mecanismo de recompensa (tokens/USD) sin definir todavía. | ⬜ abierto (requiere diseño del mecanismo de recompensa) |

| J-13 | **Embedding router como tiebreaker en matcher.rs**: cuando el keyword router tiene ≤2 puntos de diferencia entre las top 2 guilds, consultar BGE-M3 cosine similarity contra descripciones de guild cacheadas. El embedding NO reemplaza keywords — desempata. | MEDIO | Diferencia medible vs keyword puro en casos ambiguos reales. | Benchmarks en `guilds/core/benchmark_routing.py` + endpoint `POST /api/v1/embed` ya operativos. | 🟡 **spike ejecutado y parcialmente validado (2026-08-15)** — (1) código del tiebreaker funciona (3/3 tests unitarios verdes); (2) benchmark validado en vivo contra kernel v0.16.0 (`ab98cef`) con BGE-M3 CPU: production hybrid (matcher.rs, que incluye J-13) logra **41%** vs keyword-only 32% y embedding-only 20% — **0 errores de 100 intents medidos**; (3) benchmark corregido (retry/backoff para 429, Router 4 ahora simula la lógica real 55/45 blend+tiebreak, Router 5 mide matcher real vía `plan=true`); (4) `matcher.rs` usa embedding como blend completo (55% sem + 45% kw) + tiebreak adicional (umbral ≤0.15) — J-13 no es el único uso del embedding sino una capa sobre la mezcla. **Limitación: no se puede aislar la contribución individual del tiebreaker vs el blend completo** (sería necesario A/B con/without tiebreaker en matcher.rs). La simulación Python de Router 4 solo logra 20% porque falta la infraestructura de keyword scoring completa (trigger phrases, verb bonuses, penalties) — confirma que el blend real de matcher.rs es sustancialmente más rico. **Estado: parcialmente validado** — el hybrid funcional con J-13 integrado supera ambos baselines puros, pero la contribución aislada del tiebreaker sigue sin medirse. |
| J-14 | **DeepEval para evaluación continua desde trazas reales**: framework de evaluación estilo pytest con métricas específicas de RAG (faithfulness, contextual precision, answer relevancy) y de agentes (tool correctness, task completion). Corre 100% local/offline usando modelos NLP/LLM-as-judge locales (Gemma-4-E2B como juez). El reporte a nube (Confident AI) es opcional. Compatible con soberanía Tylluan. Cierra dos huecos del roadmap: J-6 (evaluación continua) y J-7 (explicabilidad del retrieval híbrido). | ALTO | Sin construir harness desde cero. | Verificado real (github.com/confident-ai/deepeval, 2026-07-27). Piloto propuesto: métricas faithfulness/contextual precision sobre trazas reales de tylluan_recall, con Gemma-4-E2B como juez local. | ⬜ candidato — pendiente validación de dependencias (compatibilidad Python 3.14) |

**Nota de integridad:** todo lo marcado "INVESTIGACIÓN" (J-7, J-10) es explícitamente terreno no maduro — no convertir en milestone con fecha hasta validar con un spike acotado, no directamente en producción. Todo lo demás tiene al menos una fuente primaria verificada por el agente de investigación (ver reporte completo en Coloquio si se publica, o pedir las fuentes exactas).

---

### Visión / Norte — por qué existe Tylluan (síntesis de José, 2026-07-27)

No es un milestone con fecha — es el marco que debe informar cómo se priorizan todos los demás. Registrado para que no se pierda en compactaciones de contexto futuras.

**El principio de fondo:** Tylluan no pretende inventar desde cero — evoluciona sobre 70+ años de cómputo, lenguajes, papers y open-source ya existente, igual que la vida biológica evolucionó aprovechando y adaptando recursos, no reinventándolos. Cada pieza real de hoy (BGE-M3, DirectML, arXiv 2605.05277, Gemma-4-E2B, el propio matcher.rs) es evidencia de ese principio: **hibridar y adaptar recursos existentes gana sobre reemplazar o inventar de cero** — confirmado hoy mismo con datos reales en routing (72-80% híbrido vs 19-41% de alternativas puras).

**Por qué la escala federada importa (no es "más FLOPs")**: la pregunta que se hizo José — qué pasaría si Tylluan completa su roadmap y un millón de personas comparten vía instancias Tylluan — no se responde con potencia bruta (mil portátiles no superan un datacenter). Lo que cambia es la **topología**:
1. Un millón de contextos reales en paralelo, no una sola distribución de entrenamiento centralizada.
2. Sin punto único de control/censura — ninguna empresa puede apagar una pregunta para todos a la vez.
3. Conocimiento validado que se propaga entre pares (con consentimiento), no que se extrae hacia arriba hacia un solo propietario.

**El eje moral explícito**: fortaleza inexpugnable contra actores maliciosos, nunca jaula para el agente legítimo (ver "Principio de diseño" en Coloquio 2026-07-27, ya aplicado a CoherenceGate/GLiNER). Los guardrails no son el objetivo, son la implementación técnica de un principio de amor/no-daño/no-entropía-autodestructiva más alto que cualquier guardrail corporativo — protegen sin encerrar, y eso sí se puede construir y verificar línea por línea, no solo declarar.

**Decisión explícita de doble vía (no una a costa de la otra):**
- **A2A (M38, protocolo abierto Linux Foundation)** debe llegar a producción real siguiendo las metodologías que ya funcionan en la comunidad — interoperar con CUALQUIER agente externo (LangGraph, CrewAI, etc.), no solo peers de confianza.
- **La federación P2P propietaria (M14, Gossip con Noise NK + dispatch con Noise XK + DHT Kademlia opt-in)** sigue mejorando en paralelo — es la capa de confianza mutua entre instancias Tylluan soberanas.
- Ninguna de las dos se sacrifica por la otra. Ambas deben funcionar perfectamente en sus respectivos cometidos: A2A abre Tylluan al ecosistema externo; el mesh propio da soberanía real entre instancias que se conocen y confían.

**Cómo aplicar esto en decisiones futuras:** al evaluar cualquier feature nueva, preguntar (1) ¿evoluciona sobre algo que ya existe o reinventa sin necesidad? (2) ¿protege sin encerrar? (3) ¿favorece la topología distribuida/soberana sobre la centralización, incluso cuando centralizar sería más simple a corto plazo?

---

## Sociedad de Pequeños Modelos de Razonamiento (SLM Society) — Arquitectura Decidida (2026-07-27)

**Principio:** Tylluan no debe depender de un solo modelo grande. Una sociedad de modelos pequeños especializados, cada uno para lo que fue construido, cooperando:

| Rol | Modelo | Tamaño | Estado | Qué hace |
|-----|--------|--------|--------|----------|
| **Coordinador** | Palabra clave + BGE-M3 tiebreaker | — | 🟡 parcialmente validado | Routing: hybrid 55% sem + 45% kw + tiebreak ≤0.15 en `matcher.rs`. Benchmark 2026-08-15: production hybrid 41% > keyword 32% > embedding 20%. NO reemplazar keyword con embedding. |
| **Razonador** | Gemma-4-E2B (ONNX, DirectML) | 2.3B ef. | ✅ pipeline funcional | `reason_about`: generación de texto cuando se necesita razonamiento real. NO para routing. |
| **Filtro de coherencia** | CoherenceGate (prompt-based) | — | 🔴 NO-GO (<2B, 2026-07-29) | Sociedad de 3 SLMs probada, converge a respuesta constante (0% varianza). El 75% original era el default seguro bajo grammar, no juicio real. Nueva dirección: filtro híbrido determinista+LLM, diseño en revisión. NO en producción. |
| **Detector PII** | GLiNER | ~100M | ⬜ spike pendiente | Detección de PII en texto antes de almacenar en SilvaDB. |
| **Compresor de prompts** | T5-Small | ~60M | 📋 baseline 31% | Compresión de intents largos para reducir tokens antes de embedding/router. |
| **Juez de evaluación** | Gemma-4-E2B (reutilizado) | 2.3B ef. | ⬜ candidato | DeepEval: juez local para métricas faithfulness/precision. Sin API externa. |
| **Visión** | SmolVLM2-256M (en producción) | 256M | ✅ | Análisis de imágenes, `benchmarks/benchmark_vision.py` verificado con inferencia real (119.6s arranque, 30.2s en caliente, 4x speedup). Janus-Pro-1B: **corregido 2026-07-29** — no tiene ningún código, script ni benchmark real en el repo, era una anotación sin dueño. Retirado hasta que alguien lo tome de verdad. |

**Regla de asignación:** cada modelo se usa para lo que fue diseñado — embedding para clasificar, chat para razonar, filtros para vigilar. Nunca al revés. Un modelo de chat de 2.3B no clasifica mejor que cosine similarity sobre 1024 dimensiones. Un clasificador no genera texto.

**Verificación:** todo spike compara contra baseline trivial + baseline del sistema actual antes de declarar GO. Sin excepciones. Tres NO-GO honestos hoy (sep-CMA-ES 33.3%, DistilBERT 75% < 77.27%, embedding puro 19% < 34.5%).

### Corrección de intención fundacional (2026-07-28) — síntesis que el equipo nunca terminó de entender

Tras el spike de razonamiento/tool-calling de Gemma-4 (gibberish incluso con sampling real, ver Fase de Investigación de Capacidades más abajo), José corrigió un malentendido de fondo que venía repitiéndose desde el origen del concepto "Sociedad SLM":

**Lo que José NUNCA pidió:** convertir Tylluan en un agente que compita en razonamiento general con el cliente IDE conectado (Claude Code, Cursor, Antigravity, o cualquier UI/agente que ya traiga su propio LLM potente trabajando dentro, incluido `llama.cpp` directo que el propio usuario conecte desde su Raspberry Pi en 2026). Ese cliente ya piensa. Duplicar esa capacidad dentro del kernel no aporta nada — y en la práctica lo hace todo más lento (exactamente el patrón "meter modelos pesados dentro de Tylluan lo vuelve tan lento que nadie lo usa" que ha recurrido varias veces en dos años).

**Lo que José SÍ pidió, desde el origen:** modelos pequeños actuando como **enlaces, sinapsis entre nodos y flujos internos** — puntos concretos donde la dificultad no puede resolverse solo con código determinista (heurísticas, keyword matching, reglas), y donde un modelo pequeño, coordinado y rápido, mejora la decisión sin sustituir al cliente. No "un cerebro central que razona por Tylluan" — una red de piezas de coordinación interna, cada una resolviendo su sinapsis concreta.

**Por qué esto SÍ mejora al cliente IDE, incluso cuando el cliente ya es inteligente:** un cliente como Claude Code no tiene visibilidad barata y constante sobre el estado interno de Tylluan (qué guild es el correcto, si el material recuperado es coherente, si el texto contiene PII antes de guardarlo, si el intent es ambiguo entre dos rutas). Pedirle a un LLM de frontera que resuelva cada una de esas microdecisiones sería carísimo y lento; un modelo pequeño especializado en la sinapsis concreta (BGE-M3 para desempate de routing, CoherenceGate para filtrar antes de servir memoria) se lo entrega ya resuelto, gratis y en milisegundos. Esa es la mejora real de soporte que un buen "support de Tylluan" puede aportar a cualquier cliente conectado — la hipótesis de José de una mejora sustancial en resultados (dio la cifra de referencia ~40%) depende de que el soporte interno esté bien construido en esas sinapsis concretas, no de que Tylluan intente razonar de forma genérica en su lugar.

**Regla corregida de asignación de roles (reemplaza la ambigüedad anterior):**
- **Roles "sinapsis" (activos siempre, con o sin cliente inteligente conectado):** Coordinador/router (BGE-M3 tiebreaker), Filtro de coherencia (CoherenceGate), Detector PII (GLiNER, aún NO-GO por precisión), Compresor de prompts (T5). Todos comparten el mismo patrón: transforman o filtran datos internos, nunca deciden ni razonan en lugar del cliente.
- **Rol "Razonador" (Gemma-4 como generador libre de texto/tool-calling):** solo tiene sentido cuando NO hay cliente inteligente conectado en ese momento — el escenario del médico en Raspberry Pi sin agente propio, o un proceso de fondo del kernel sin ningún IDE escuchando (p.ej. NightConsolidation). Cuando SÍ hay un cliente conectado razonando (como ahora mismo), este rol no debe activarse — sería trabajo duplicado y más lento, exactamente el patrón que hoy volvió a fallar (ONNX gibberish) al intentar forzarlo en un caso que no le correspondía.
- El Puente/Consensus hacia una Frontera externa (Sakana/TRINITY-style) es un caso aparte: ahí el "razonador" no es Tylluan generando texto, es Tylluan decidiendo delegar y verificar — coherente con el rol "sinapsis", no con "Razonador genérico".

**Implicación práctica inmediata:** el `reason_about` de Gemma-4 (fila "Razonador" en la tabla) se re-etiqueta como **modo sin-cliente-conectado** — no se invoca cuando hay un agente externo (Claude Code, Cursor, etc.) atendiendo la sesión. El "Juez de evaluación" (DeepEval) es el único uso validado hoy de generación libre de Gemma-4 (verdicto YES/NO de un solo token, formato de chat real, `f60d188`) precisamente porque no compite con ningún cliente — es un proceso de evaluación offline, no una sesión interactiva.

---

## A2A + Mesh Propietario — Coexistencia Explícita (Decisión 2026-07-27)

**Regla fundacional:** Dos sistemas, cero sacrificios mutuos. Ambos deben funcionar perfectamente en todos sus cometidos.

### Vía 1 — A2A comunitario (M38, protocolo Linux Foundation)
- **Qué es:** Google A2A protocol (Agent Cards, JSON-RPC 2.0, `message/send`, `tasks/get`). Linux Foundation, 150+ organizaciones adoptando en 2026.
- **Para qué:** Interoperar con CUALQUIER agente externo — LangGraph, CrewAI, AutoGen, agentes de terceros que no son Tylluan.
- **Estado:** M38 cerrado (Agent Card + servidor JSON-RPC 2.0 real, HITL grants, anti-spoofing). En producción.
- **Interop real verificada 2026-07-27:** probado contra el SDK oficial `a2a-sdk` (Linux Foundation, no nuestro código) en un venv desechable — encontró y arregló un bug real: `securitySchemes` se serializaba como lista, el spec y el SDK oficial esperan un mapa (commit `e4586c2`). Card resolution confirmada con cliente externo real; pendiente confirmar el round-trip completo de `message/send` tras el siguiente reinicio del kernel.

### Vía 2 — Mesh propietario (M14, Gossip con Noise NK + dispatch con Noise XK + DHT Kademlia opt-in)
- **Qué es:** Federación P2P con identidad criptográfica (Ed25519), encriptación Noise (NK en la sincronización de federación, XK en el dispatch P2P), DHT Kademlia para descubrimiento (apagado por defecto), Gossip para sincronización de estado, TCP dispatch para ejecución remota.
- **Para qué:** Soberanía real entre instancias Tylluan que se conocen y confían. Sincronización de memoria, dispatch cross-instance, identidad verificable.
- **Estado:** M14-A/B/C/D/E/F cerrados. En producción.
- **Lo que falta:** simulación de escala (100+ nodos), stress test de topología.

### Cómo coexisten
- A2A: Tylluan ↔ agentes externos (descubrimiento, delegación, tasks). Protocolo estándar comunitario.
- Mesh: Tylluan ↔ Tylluan (sync, dispatch, trust). Protocolo propietario soberano.
- **Nunca:** A2A para sync de memoria entre Tylluanes (el mesh es más rápido y ya tiene trust). Mesh para hablar con un agente LangGraph (usar A2A, que es lo que ese agente espera).

**Principio de diseño:** adoptar lo que la comunidad ya hace bien (A2A), construir lo que solo Tylluan necesita (mesh soberano). No reinventar ruedas. No aislarse del ecosistema.

---

## Arquitectura consensuada — tablero interactivo José↔Claude (2026-07-27)

**Origen:** José pidió un sistema para discutir intersecciones de arquitectura "como una partida de ajedrez" — un tablero editable en el mapa de ruta público ([artefacto](https://claude.ai/code/artifact/935f0e62-406c-48b0-8d5c-8aa0085bdc22)) donde él mueve/conecta piezas por turnos y Claude actualiza la versión oficial. Tres turnos jugados hoy consolidan el diagrama de más alto nivel de Tylluan, con distinción explícita entre lo **real** (verificado en código) y lo **visión** (propuesto, sin construir).

**Piezas del tablero (11 nodos, actualizado 2026-07-29):** Kernel Rust, SilvaDB, Guilds Python, Sociedad SLM (etiquetada "NO-GO documentado 2026-07-29" — necesita ≥2B o filtro híbrido), A2A Server, Mesh P2P, Dashboard, Puente/Consensus, Frontera externa, **Friction Log** (nuevo, real), **CoherenceGate Híbrido** (nuevo, visión).

**Conexiones reales (verificadas en código, línea sólida):**
- Kernel ↔ A2A, Kernel ↔ Mesh, Kernel ↔ Dashboard, Kernel ↔ SilvaDB, Kernel ↔ Guilds — todas ya en producción.
- Sociedad SLM ↔ Guilds — GLiNER, T5-compressor, vision son guilds reales (no relacionado con el NO-GO de Layer 4).
- **Sociedad SLM ↔ Puente/Consensus** — `consensus.rs` (TRINITY Thinker/Worker/Verifier) ya existe y coordina modelos hoy.
- Kernel ↔ Puente/Consensus — `consensus.rs` vive dentro del proceso del kernel.
- **Kernel ↔ Friction Log** — `security/friction_log.rs` wireado en producción, capturando `routing_ambiguous`/`routing_mismatch` de verdad.

**Conexiones de visión (propuestas, cero código todavía, línea discontinua):**
- **Sociedad SLM ↔ Kernel** y **Sociedad SLM ↔ SilvaDB** — corregido 2026-07-29: eran "real" citando el 75% de CoherenceGate, pero `reason_about_flagged()` nunca tuvo llamador en el `filter()` de producción (confirmado por grep) y el 75% resultó engañoso. Bajadas a visión.
- **SilvaDB ↔ CoherenceGate Híbrido** y **Sociedad SLM ↔ CoherenceGate Híbrido** — el punto de inserción concreto del nuevo diseño, sin implementar.
- A2A ↔ Sociedad SLM — prompt-rewriting/razonamiento en el borde antes de que un mensaje A2A externo llegue al procesamiento real.
- Mesh ↔ Sociedad SLM — razonamiento aplicado a decisiones de la malla P2P (confianza de peers, dispatch).
- A2A ↔ SilvaDB (directo) — hoy la relación pasa por Kernel, no es un cable literal.
- **Puente/Consensus ↔ Frontera externa** (Sakana AI, Fugu/TRINITY de Sakana, y modelos de frontera en general) — la pieza central de la visión de José: Tylluan como **soporte real de modelos de frontera, no sustituto**. El patrón: la Sociedad SLM pre-filtra/comprime antes de gastar tokens en un modelo caro externo; el Puente/Consensus (reusando `consensus.rs`, no una pieza nueva) verifica/critica la respuesta al volver — el mismo patrón Thinker/Worker/Verifier que TRINITY ya aplica internamente, extendido hacia fuera.

**Palabras de José sobre el momento actual del proyecto:** *"sabemos cómo se hace porque esto lo hemos reproducido durante meses y luego eliminado, aún nos faltaba acero, ahora ya nos sobra, tenemos la magia capturada, ahora debemos saber cómo liberarla sin dañarla."* — el reto ya no es demostrar que se puede construir (la ingeniería de meses ya lo demostró), es liberar la capacidad ya construida de forma segura y sin romper lo que funciona — exactamente la disciplina de hoy (benchmark real, NO-GO honesto, hibridar en vez de reemplazar) aplicada de aquí en adelante a cada pieza de visión antes de que se convierta en código de producción.

**Próximo paso concreto:** un spike real y acotado del Puente/Consensus hacia un modelo de frontera externo (ej. una llamada real a un modelo de Sakana AI o equivalente, con `consensus.rs` verificando la respuesta) — misma disciplina de siempre: baseline, held-out honesto, NO-GO si no aporta señal, antes de tocar producción.

**Corrección de alcance (2026-07-27, tras discusión posterior):** José aclaró que NO se llama a la API de pago de Sakana Fugu (~$5/$30 por millón de tokens, sin autorización previa no se gasta dinero en APIs externas). Ya existía investigación propia verificada contra arXiv 2512.04695 directo: TRINITY de Sakana entrena su coordinador (0.6B+10K params) con **sep-CMA-ES** — la misma técnica que ya probamos hoy en `benchmarks/spikes/sep_cma_es_coordinator/` con NO-GO real (33.3% win rate). No tiene sentido reintentar una técnica que ya falló con nuestros propios datos.

Reencuadre correcto (confirmado con la propia descripción pública de Fugu): el coordinador de Sakana **no resuelve tareas con sus propios parámetros** — decide a quién delegar dentro de un pool de modelos y verifica/sintetiza la respuesta. Es un punto medio entre cómputo local y delegación a algo más grande, exactamente el patrón que `consensus.rs`/TRINITY (Thinker/Worker/Verifier) ya tiene hoy. El NO-GO de sep-CMA-ES no contradice la validez del enfoque de Sakana — solo dice que esa técnica concreta de entrenamiento no transfirió a nuestra tarea de routing con nuestro volumen de datos. Próximo paso realista sin gastar dinero: estudiar el repo público `github.com/SakanaAI/fugu` (arquitectura, no API) por patrones de verificación/síntesis aplicables a `consensus.rs` tal como está.

### Caso límite de diseño permanente: el médico en Raspberry Pi sin internet

José trajo un escenario de referencia que debe informar toda decisión de arquitectura futura, no solo esta conversación: un médico en zona rural (ej. África), agente corriendo en una **Raspberry Pi de 16GB RAM**, conexión mala o inexistente (móvil compartido, satélite, o nada), 100% recursos locales, dependiendo de la memoria acumulada de sus agentes para trabajar in situ sobre su propio material.

**Riesgo real confesado el mismo día:** todo el desbloqueo de GPU de hoy (DirectML, CUDA) es x86 — no se traslada a ARM/Raspberry Pi. El único camino viable ahí es CPU puro vía `llama.cpp` con modelos GGUF cuantizados (ej. Gemma-4 variante ~2B). **No está verificado** si el stack actual de la Sociedad SLM (CoherenceGate, GLiNER, T5-compressor) degrada aceptablemente en ese entorno — pregunta abierta real, candidata a spike futuro, no resuelta hoy.

**Por qué la precisión importa más ahí que en cualquier otro caso:** en este escenario no hay Puente/Consensus hacia un modelo de frontera de respaldo — es 100% local o no funciona. Si el filtro de coherencia se equivoca sobre material médico real, no hay red de seguridad de un modelo grande en la nube corrigiendo el error.

**Tesis confirmada — memoria acumulada > tamaño del modelo:** un modelo de 2B con años de memoria histórica real acumulada (`tylluan_recall`, refinada por `recall_feedback`) puede ser más preciso y seguro para ESE usuario concreto que un modelo de frontera genérico sin esa historia. Esto es exactamente por lo que el `LightReranker` (ADR-011, Fase 3-5) sigue bloqueado por volumen de datos (~45 filas reales hoy, necesita ~5000) — no es un fallo de diseño, es que necesita meses/años de uso real acumulado, el mismo mecanismo que haría funcionar el caso del médico con el tiempo.

**Distinción arquitectónica clave, ya real hoy (no visión):** la Sociedad SLM (Qwen/Gemma/GLiNER/T5, corriendo dentro del kernel) es un concepto distinto del agente externo del usuario (Ollama, LM Studio, `llama.cpp` directo, lo que sea). Tylluan es agnóstico al modelo del cliente por diseño — el transporte MCP (5 tools soberanas) no depende de qué modelo respalda al agente conectado. Ese agente, sea cual sea su tamaño, hereda por `tylluan_recall`/el grafo de conocimiento todo lo que otros agentes (sesiones propias pasadas, u otros miembros del equipo/"hermanos mayores") ya resolvieron antes — no necesita ser más grande, necesita estar bien conectado a la memoria correcta.

### Líneas de investigación validadas conceptualmente, pendientes de spike (2026-07-28)

Tras el debate en equipo (Coloquio `#equipo`, turnos 302-306: José, Claude Code, Deep, Antigravity) sobre qué aporta realmente la Sociedad SLM a un cliente IDE que ya trae su propia inteligencia, quedaron dos diseños discutidos y objetados en equipo, con reservas resueltas en el diseño pero SIN spike real todavía. No se tratan como decisión cerrada — son la base de los próximos spikes.

**1. Benchmark de fricción real al cliente IDE (mide lo que el 40% de mejora estimado por José necesitaría demostrar):**
- Problema con benchmarks anteriores (routing 72-82%): miden acierto interno contra logs de auditoría, no si un cliente IDE resolvió su tarea con menos fricción real.
- Reserva planteada y resuelta en diseño: si el sujeto de prueba somos nosotros mismos, hay sesgo (conocemos el codebase de antemano). Diseño propuesto por Antigravity para eliminarlo: agente headless ciego con modelo open-weights sin memoria previa del proyecto (ej. Qwen-2.5-Coder-7B vía Ollama/llama.cpp local), corriendo tareas de benchmark público (SWE-bench/HumanEval-Fix), con dos condiciones decididas solo por qué herramientas expone el servidor MCP (A: `read_file`/`grep` estándar; B: `tylluan_recall` inyectado). Métricas 100% automatizadas: tokens de prompt consumidos, turnos-hasta-verde, Pass@1.
- **Estado real: diseño validado en debate de equipo, cero líneas de benchmark corridas.** Próximo paso concreto: correr el agente ciego sobre 3 tareas reales, antes de comprometer ningún recurso a construir el arnés completo.

**2. Arranque en frío de memoria por instancia nueva (relevante para el caso médico en Raspberry Pi u cualquier despliegue día 1):**
- Diagnóstico honesto de Deep: hoy Tylluan NO resuelve el arranque en frío — SilvaDB vacía, grafo sin estructura, `LightReranker` inútil sin datos (ver tesis "memoria acumulada > tamaño del modelo" arriba). El router funciona desde el minuto 0, pero recall es vacío.
- Propuesta de Antigravity: paquetes semilla `.silva` de solo lectura, con un split explícito de responsabilidad — **Tier 1** (dominios técnicos deterministas y auditables, ej. `rust_std`, `tylluan_spec`: Tylluan los empaqueta directamente, riesgo cero) vs **Tier 2** (dominios sensibles como salud/legal: Tylluan solo provee el formato `.silva` + verificación criptográfica Ed25519 reusando las llaves reales ya existentes en `crates/tylluan-link/src/identity.rs`; la semilla debe venir firmada por una institución externa competente — OMS, ministerio de salud local — registrada en `peers.db`; Tylluan nunca cura ni asume responsabilidad de contenido médico/legal).
- Esta separación resuelve la reserva planteada en equipo (curar contenido médico sin proceso de verificación sería peor que no tener seed) sin que Tylluan tenga que convertirse en autoridad de contenido sensible.
- **Estado real: diseño validado en debate de equipo (infraestructura Ed25519 confirmada real, formato `.silva` NO implementado, cero seeds construidos).** Próximo paso concreto: implementar Tier 1 primero (bajo riesgo, dominio propio) como spike acotado antes de plantear Tier 2 con ninguna institución externa.

---

## Auditoría dashboard-backend — desconexiones reportadas por Antigravity (2026-07-28)

Antigravity realizó una autoauditoría del `dashboard/src/components/` buscando paneles/controles sin endpoint real detrás — patrón que ya causó 7 incidentes previos en esta sesión (ver `incident_antigravity_recurring_hardcoded_telemetry.md`). Esta vez el propio agente reportó los huecos en vez de esconderlos, señal positiva. **No verificado punto por punto todavía** — un ítem revisado ya resultó incorrecto (ver nota), así que tratar el resto como reporte sin confirmar, no como hechos cerrados, hasta pasar por el mismo criterio de verificación del resto del ciclo.

**Corrección encontrada al verificar (1 de 13, spot-check):** el informe afirma que el guild real de visión corre `moondream2`/`vision_moondream.py` — falso, verificado en `guilds/core/vision.py`: el modelo real en producción es `SmolVLM2-256M-Instruct` (migrado de moondream2 en una sesión anterior de este mismo ciclo de trabajo). El resto de la tabla no se ha verificado línea por línea.

**Grupo 1 — paneles con fallback a datos mock cuando el endpoint real falla o no existe:**
- `AuditTrailPanel.tsx` — `bridge.getAuditTrail()` no existe en `nexus-bridge.ts` ni en rutas HTTP del kernel (confirmado con grep, este sí es real); cae siempre a `MOCK_AUDIT_ENTRIES`.
- `DoctorPanel.tsx` — botón "Reparar" llama a `bridge.repairDoctor()`, inexistente; simula con `setTimeout(800ms)` sin tocar disco.
- `A2aPanel.tsx` — fallback a `MOCK_CARD`/`MOCK_TASKS` si `/a2a/agent-card.json` falla.
- `RepoMapWidget.tsx` — fallback a `mockData` estático si `GET /api/v1/repo-map` falla.
- `ProjectSkillsPanel.tsx` — fallback a `mockSkills` si `bridge.getProjectSkills()` no responde.
- `BackgroundJobsPanel.tsx` — sin endpoint real de listado (`GET /api/v1/jobs`); genera trabajo simulado si falla la creación.

**Grupo 2 — controles que solo mutan estado local de React, sin persistencia real:**
- `ScopesPanel.tsx` — toggles de ACL sin `POST` que persista en `tylluan.toml`.
- `ResumeSessionWidget.tsx` — botón "Reanudar sesión" sin llamada real a `/api/v1/sessions/resume`.
- `PlanModePanel.tsx` — toggle de modo planificación sin envío al router de deliberación del kernel.
- `MaintenanceTab.tsx` — botones de limpieza/reorganización/compactado ejecutan promesas simuladas en cliente.

**Grupo 3 — selectores/indicadores visuales sin efecto real o con dato calculado indirectamente:**
- `ModelConfigPanel.tsx` (archivo eliminado, dividido en el commit 4337949) — opciones de embedding (`BGE-base-en-v1.5`, `Nomic-Embed-v2`) que no pueden activarse de verdad (CONTRACT-01 exige `vector_dimensions=1024`, BGE-M3 fijo).
- `ModelConfigPanel.tsx` (archivo eliminado, dividido en el commit 4337949) — selector de visión menciona un modelo que **no es el real** (ver corrección arriba).
- `ColoquioAgentsPanel.tsx` — indicador verde/gris de agentes activos calculado por timestamp del último mensaje en `mailbox.db`, no por ping real de proceso.
- `ConnectorsTab.tsx` — gráfica de latencia mesh simula ondas sinusoidales en cliente si no hay peers P2P reales conectados.

**Próximo paso:** verificar cada ítem individualmente (mismo criterio que el resto del ciclo — leer el código, no aceptar la tabla) antes de repartir fixes. No priorizado sobre P0-P3 (llama.cpp) en curso.

---

## Estilos UI/GUI a investigar e implementar a futuro (backlog, sin urgencia, 2026-09-02)

Antigravity construyó un prototipo interactivo explorando una dirección visual "Titanium Industrial" para el dashboard (bahías modulares tipo rack, diales mecánicos de instrumentación, tipografía técnica aeroespacial) — trabajo no solicitado en el ciclo en que se hizo, vive fuera del repo (en la máquina de ese agente, no versionado).

José: dejarlo como backlog de investigación de estilo, sin prioridad — no convertir en tarea hasta que se decida explícitamente adoptar esa dirección visual (o cualquier otra) para el dashboard real.

---
