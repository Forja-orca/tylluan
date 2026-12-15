> **BUCLE AGÉNTICO UNIVERSAL (José, 14-dic-2026; PREDECIR añadido el 15-dic-2026, T7504).** EXPLORAR/RECUPERAR → PLANIFICAR → PREDECIR (simular el resultado con una cuenta, una ley física o una referencia, y escribir qué va a pasar y qué medida lo refutaría; si no se puede predecir, decirlo y ejecutar solo lo mínimo y reversible) → EJECUTAR → VERIFICAR (señal objetiva; contrastarla con la predicción) → REFLEXIONAR (si la medida no coincide con la predicción, explicar por qué antes de seguir) → CONFIRMAR (puerta determinista) → GUARDAR CHECKPOINT → REVISAR PENDIENTES PRE-AUTOMATIZACIÓN (cargar checkpoint, reconciliar con el estado real; si hay pendientes, reanudar en EJECUTAR; si no, cerrar con contexto limpio y sin nada a medias). Si VERIFICAR o CONFIRMAR fallan, volver a EJECUTAR con un tope de reintentos; agotado el tope, parar y escalar con la evidencia.

> **NUNCA AFIRMO SIN REVISAR EL ESTADO REAL DE LAS COSAS.**

# Tylluan — Reglas del Entorno de Desarrollo y Visualización de Arquitectura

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

## 🗺️ Visualizador de Arquitectura (`docs-site`)
Tylluan cuenta con un visualizador técnico standalone construido en Next.js en `<raiz-repo>\docs-site` que corre por defecto en el puerto `3010`. Es la fuente de verdad visual e interactiva del sistema.

### Reglas de Sincronización Obligatorias para Agentes:
1.  **Sincronización de Cambios:** Cualquier modificación a la arquitectura cognitiva (ej. añadir/renombrar MCP tools, cambiar el modelo de base de datos SilvaDB, alterar la federación P2P, o re-estructurar los ciclos de consolidación) **DEBE** verse reflejada inmediatamente en los componentes React de `<raiz-repo>\docs-site\src\components\architecture/`.
    *   **Mapa General:** [architecture-map.tsx](../docs-site/src/components/architecture/architecture-map.tsx)
    *   **FSRS Model:** [fsrs-model.tsx](../docs-site/src/components/architecture/fsrs-model.tsx)
    *   **Retrieval Pipeline:** [retrieval-pipeline.tsx](../docs-site/src/components/architecture/retrieval-pipeline.tsx)
    *   **Federation Mesh:** [federation-mesh.tsx](../docs-site/src/components/architecture/federation-mesh.tsx)
    *   **Sleep/Dream Cycle:** [sleep-cycle.tsx](../docs-site/src/components/architecture/sleep-cycle.tsx)
    *   **Dispatch Flow:** [dispatch-flow.tsx](../docs-site/src/components/architecture/dispatch-flow.tsx)
    *   **Roadmap:** [roadmap.tsx](../docs-site/src/components/architecture/roadmap.tsx)
2.  **Veracidad de Métricas:** Nunca inventar números de tests ni benchmarks en el visualizador o en `STATUS.md`. El conteo de tests real actual es **`388`** (315 kernel + 61 link + 12 fsrs, verificado 2026-07-12). Ante cualquier cambio, corre la suite de pruebas para reportar la cifra exacta.
3.  **Verificación de Compilación:** Antes de finalizar cualquier turno que modifique el docs-site, debes ejecutar el build de producción para certificar que compila limpio y sin advertencias:
    ```bash
    cd <raiz-repo>\docs-site
    pnpm run build
    ```
4.  **Acceso de Desarrollo:** El servidor de desarrollo se levanta con `pnpm run dev` en el puerto `3010`. Se ha configurado `allowedDevOrigins` en `next.config.ts` para autorizar conexiones a `127.0.0.1` y `localhost` sin bloqueos de HMR/CORS.

---

## 🔍 Conectividad y Estado Real de Módulos (Auditoría v0.13.0)
Los agentes deben estar al tanto de las siguientes particularidades del código para evitar falsas asunciones:

1.  **Código Huérfano/Muerto (No reactivar ni duplicar):**
    *   `DreamCycle::start_background_scheduler()` (`memory/dream_cycle.rs`): Inactivo. La consolidación se ejecuta centralizada en `NightConsolidation` vía cron de `main.rs`.
    *   `IdentityManager` (`memory/identity.rs`): Inactivo. Reemplazado por `AgentProfileStore`.
    *   `Sovereign Routine Subsystem` (`main.rs`): Comentarios de rutinas desactivados.
2.  **Duplicidad de ConsensusEngine:**
    *   `consensus.rs` (raíz): Motor de frescura determinista para sincronización de federación.
    *   `memory/consensus.rs`: Motor de consolidación semántica y resolución de conflictos cognitivos.
3.  **Notas de arquitectura:**
    *   Tylluan **NO** tiene proxy local (Hyper proxy de cero tiempo de inactividad), arranca directo en `:4000`.
    *   Tylluan no tiene un daemon SSE deliberativo síncrono tipo `coloquio_watch.rs` (candidato a implementar si se requiere multi-agent debate).
    *   Tylluan cuenta con **FSRS-5** y el módulo `coordinator.py` de orquestación multi-agente paralela.
