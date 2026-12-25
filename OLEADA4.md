# Oleada 4 — entrega sobre el main del equipo

Base exacta de entrega: `d65da4d463c32cc57d7c263f91748d15bcd0ec62`
(main del equipo 2026-12-19: F4 topología clase Operador, T3 attach
OAuth sin error mudo, cargo-deny/OSV en verde con ignores fechados).
La rama integra por merge, sin rebase: oleada 4 sobre `dae36be2`, bloque
K (`b7e5751a`, `f01418cc`, `98777898`) en unión, y merge de `d65da4d4`;
la base es ancestro de la punta. Si vuestro main avanza antes de
fusionar, hay que re-integrar sobre el nuevo main y re-correr la puerta.

## Qué trae

- Reparación de los hallazgos del pentest de oleada 3 (bloques A–D y
  revisión ciclo 2): identidad canónica de agente, capacidades
  fail-closed (B13/B14), federación (permisos canónicos, unicidad de
  pubkey/token B17/B29, replicación transitiva con interruptor B28),
  A2A con egress validado (C17), memoria C45 (ejemplo visible de
  inyección guardado marcado `untrusted_content` sin autoridad, con
  interruptor del operador `[security] allow_injection_examples_in_notes`;
  payload oculto rechazado siempre), backup/restore firmado y confinado
  con anti-rollback fail-closed (B20/B21/B23, B33).
- Engaño defensivo / shell-red (`security/defense_shell.rs`): canarios,
  espejismo efímero, perímetro y equipo-incidente, con rutas REST reales
  y guía en `docs/guides/defense-shell.md`. Todo con interruptores del
  operador en lenguaje llano; puerta dura solo en lo peligroso.
- Panel humano de modos del operador con diff real y vuelta atrás,
  cableado a la defensa `[defense]` real.
- Bloque K (cierre de los 2 bloqueantes de la re-revisión ciclo 2):
  actor de puerta = credencial (el nombre declarado libre ya no
  encuadra a otro agente en MCP/guild); agente stdio del IDE y
  dev-bypass dentro de la puerta, con interruptor del operador
  `[defense] proteger_agente_stdio` (defecto true; false lo exime, en
  llano en guía/panel/ejemplo); cuarentena levantable por el operador
  (`POST /api/v1/security/defense/quarantine/lift`, solo operador);
  persistencia de defensa ruidosa (log/stderr/status, reintento de
  rename en Windows); middleware REST escanea canario en cuerpo JSON
  ≤64 KiB con Content-Length (grande/chunked/no-JSON no se toca,
  declarado en la guía); B05 Digest `response=<hex>` redactado.
- Cableado CI de tests que no corría ningún workflow:
  `cargo test -p tylluan-link --tests`, `cargo test -p tylluan-common
  --tests` y `cargo test -p tylluan-fsrs --tests` en `ci.yml`.

## Puerta completa (2026-12-19, toolchain 1.99.1, `-j 1`, flock)

Comandos tal cual, troceado por crate con `--frozen --offline`:

| Paso | Comando | Resultado |
|---|---|---|
| common | `cargo test -p tylluan-common --tests` | 15/0/0 |
| fsrs | `cargo test -p tylluan-fsrs --tests` | 12/0/0 |
| link | `cargo test -p tylluan-link --tests` | 115/0/0 (9 suites) |
| evals | `cargo test -p tylluan-evals --tests` | 37/0/1 |
| cli | `cargo test -p tylluan-cli --tests` | 163/0/0 |
| kernel | `cargo test -p tylluan-kernel --tests --no-fail-fast` | 2966/0/37 (142 suites; lib 2362/0/5) |
| **cargo total** | suma de lo anterior | **3308/0/38** (puerta previa sin K sobre `dae36be2`: 3300/0/38; +6 lib de K, +2 suites del main nuevo) |
| clippy Linux | `cargo clippy --workspace --all-targets -- -D warnings` | verde |
| clippy Windows | `cargo-xwin clippy --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` | verde |
| clippy encryption | `cargo clippy -p tylluan-kernel -p tylluan-cli --all-targets --features encryption -- -D warnings` | verde |
| release nexus | `cargo build --release -p tylluan-kernel --bin tylluan-nexus --features encryption` | stripped, 50.865.024 bytes |
| release cli | `cargo build --release -p tylluan-cli --bin tylluan-cli --features encryption` | stripped, 12.428.288 bytes |
| claims | `python3 scripts/ci/claims/run_claims.py` | 5/5 |
| vitest | `cd dashboard && pnpm test` | 362/362 (61 ficheros; baseline 338) |
| panel build+lint | `pnpm run build`, `pnpm run lint` (+ ui-core build) | verde |
| docs | `scripts/verify.sh --docs`, `check_test_count.sh`, `check_head_sync.sh`, `check_readme_claims.sh` | verde salvo nota Impact abajo |
| deny | `cargo deny check bans licenses sources` / `advisories` | verde completo (bans/licenses/sources/advisories; los ignores fechados entraron con vuestro `eb948929`) |
| secretos | escaneo de líneas añadidas `d65da4d4..HEAD` | 2 falsos positivos declarados abajo |

Conteos de docs medidos en esta re-puerta:
kernel=2362, link=84, fsrs=12, total=2458 (README/AGENTS/CLAUDE/STATUS
y README.es/zh alineados). Nota honesta: la puerta previa declaró
2372/2468; el lib medido entonces era 2356 y con K es 2362, así que
aquella cifra de docs iba +16 sobre lo medido y queda corregida aquí.

Re-puerta delta (2026-12-19, sobre `4bc7c909` + docs): kernel completo
primera pasada 2963/3/37 — los 3 rojos eran de K en `config_safe`
(esquema 57 campos y `defense.proteger_agente_stdio` ausente del JSON
por defecto por `skip_serializing_if`, compatibilidad de snapshot
firmado) — corregidos en `4bc7c909` y lib re-corrido 2362/0/5; vitest
cazó además un apóstrofo sin escapar de K en `operator-modes.ts`
(`f740d063` + expectativa `7023d83b`), re-corrido 362/362. Cero rojos
nuevos al cierre.

Secretos: los 2 hallazgos `clave_privada` son falsos positivos — la
regex de redacción de claves privadas y dos fixtures de test con
canario (`SECRETOCANARIOBASE64`), sin ninguna clave real.

Nota Impact (ADR-013, report-only): varios commits de la oleada tocan
rutas críticas (`transport/…`, `tylluan.example.toml`) sin sección
`## Impact` en su mensaje. No se reescribe historia: esta es la nota
retroactiva. Impacto real de esos commits: endurecimiento de fronteras
de autenticación/egress/memoria y guía de defensa, sin cambio de
contrato para el operador salvo los interruptores nuevos declarados en
`tylluan.example.toml` y la guía; la puerta completa de arriba es la
evidencia.

## Higiene del diff `d65da4d4..HEAD`

- 113 ficheros, +18.013/−856 antes del commit de docs de cierre (la
  cifra exacta la da `git diff --shortstat d65da4d4..HEAD`).
- Líneas añadidas: UTF-8 válido, **NUL 0, BOM 0, sin binarios**.
- CR solo en ficheros CRLF preexistentes en la base del equipo:
  `tylluan-mcp.bat` (legítimo en un `.bat`), `tylluan.example.toml`
  (uniforme CRLF como en la base; la sección `[defense]` se unificó a
  CRLF para no mezclar) y `docs/reference/security-claims.toml`
  (CRLF preexistente). El resto, LF.
- Commits: una sola rama, un tema por commit, pero **no todos
  pequeños** (mediana ~499 líneas; varios >500 y 4 >1000: panel de
  modos, núcleo de defensa, backup/restore, CRLF mecánico). No se
  vende como «commits pequeños».

## Huecos del guardián «H5-H4»: 0 de 4 cerrados, pasados por escrito

Los 4 límites que oleada 3 escribió en `docs/concepts/SECURITY.md`
siguen abiertos en esta punta; ninguno se vende como cerrado. Las 12
reglas G-01…G-12 siguen evaluadas de verdad como en oleada 3.

1. **G-04 sin argumentos en el diario**: el guardián juzga desde
   `intent`, sin argumentos reales. Escrito en
   `docs/concepts/SECURITY.md` («G-04 has no journal arguments to
   judge»), `security/guardian.rs` y `STATUS.md`.
2. **TTL de caché de cadena de auditoría de 1 h**: una edición de una
   fila ya verificada no se ve en el doctor hasta caducar la caché o
   reiniciar; el endpoint de auditoría verifica sin caché (mitigación
   ya existente). `handler_do/audit.rs` (`CHAIN_CACHE_TTL_SECS = 3600`).
3. **Vigía firmado en sombra** (sub-bloque siguiente de 1.2): no hecho.
4. **Autocuración acotada** (sub-bloque siguiente de 1.2): el guardián
   solo observa y degrada con mensaje en llano; no borra ni se
   autocura.

Aclaración: el `defense_shell.rs` de oleada 4 (engaño defensivo, rol
Vigía, neutralización reversible) **no** es el vigía firmado en sombra
ni la autocuración acotada; son piezas distintas y los huecos 3 y 4
siguen abiertos.

Por si «H4/H5» eran las hipótesis del plan de pentest: H4
(CSRF/DNS-rebinding en loopback) quedó parcial en la revisión cruzada
(mutaciones sí, WS/GET no del todo) y H5 (tool poisoning/rug pull MCP)
aguanta la marca de procedencia, sin cadena probada de principio a fin
hasta el efecto. Del shell-red: H4 espejo sin fuga y H5 sin jaula para
el legítimo son criterios de diseño del shell, no huecos del guardián.

## Ensayo de migración a cifrado sobre copia (2026-12-19)

Todo sobre copia sintética en `/tmp` (1.000 filas), ninguna base real,
con la función real `ensure_db_encrypted`:

- Migración en claro → SQLCipher ✅, contenido íntegro (sha256 de
  contenido idéntico), `integrity_check=ok`, sin restos en claro
  (`.pre-encryption.bak`, `.encrypting.tmp`, `-wal`, `-shm`).
- SQLite en claro no abre la cifrada; 0 texto en claro buscable.
- Clave errónea fail-closed con el fichero intacto; segunda llamada
  idempotente. Matiz: `ensure_db_encrypted` sola no verifica que la
  clave abra una base ya cifrada sin copia previa; quien verifica es
  `open_db` justo después (`apply_hexkey_and_verify`), único llamador
  de producción, así que el conjunto es fail-closed.
- Rollback desde copia previa del operador restaura el hash original
  exacto; re-migración tras rollback ✅. `sqlcipher_audit` 9/9.

**En llano para el operador: antes del primer arranque con cifrado,
copia de seguridad de la carpeta de datos fuera de ella.** Tras migrar
no queda copia en claro por diseño; sin esa copia y sin la clave no
hay vuelta atrás.

Límites del ensayo: una sola base sintética en Linux, sin arrancar el
kernel ni `open_db` de punta a punta, sin gestión de clave
(llavero/Argon2id/`TYLLUAN_DB_KEY`), sin `kill -9` real a mitad
(estados interrumpidos simulados + tests existentes), sin segundo
proceso escribiendo, Windows no probado en el ensayo.

## Límites honestos y pendiente

- **Bloque K mergeado y re-puertado en esta punta** (ver arriba): los
  dos bloqueantes de la re-revisión ciclo 2 quedan atacados con tests
  lib de K en verde dentro del kernel completo. Límites que K declara:
  REST solo escanea cuerpo JSON ≤64 KiB con Content-Length; eximir al
  agente stdio es decisión del operador y lo deja fuera de canarios y
  contención.
- Sin job en CI, declarado: `tylluan-evals` (sin cambios en oleada 4) y
  `a2a_live` (test `#[ignore]`, necesita el SDK A2A oficial; solo
  semanal con continue-on-error). Hay ficheros de integración del
  kernel sin CI preexistentes del equipo; no es alcance de esta oleada.
- Windows: clippy cruzado MSVC verde; sin validación en hardware
  Windows en esta puerta. Pi/ESP32/Android: kits, no hardware probado.
- Tiempos de la puerta inflados por cola de flock con agentes en
  paralelo y dos reinicios del runtime; los segundos por paso están en
  los logs de la puerta, no son tiempos limpios de CI.
