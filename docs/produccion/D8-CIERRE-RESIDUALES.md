# D8 — Cierre de residuales (rama fix/logs-d8, base 023ad51)

Regla aplicada: acabado = implementado, integrado y testeado en
producción local. Diseño/prototipo/kit se etiqueta y no cuenta como
entregado.

| Residual | Estado | Resolución |
|---|---|---|
| A-17 contratos/cards | Implementado+testeado | Identidad actuante de la credencial (binding o canónica), sin identidad deniega; tick/contexto solo roster; creador en equipo; cards ya derivaban operador de la clase. |
| C-07 deps no miradas | Implementado | ws 8.23.0, semver 6.3.2/7.8.6 actualizados; glib RUSTSEC-2024-0429 ignore fechado con dueño (no usado, exige subir GTK/Tauri); OSV-Scanner en CI sobre los 6 lockfiles con espejo `osv-scanner.toml`; audit docs-site. |
| C-08 rangos Python | Implementado+testeado | Techos en pyproject/optional, mensajes con `--require-hashes` o rango, fuera pip automático de llama; test de techos. |
| C-09 cadena build | Implementado | Atestación gh en instalador (falla cerrado), token solo a GitHub, Docker por digest sin nodesource, sin curl\|sh de uv, README descargar-inspeccionar. |
| C-10 transporte heredado | Implementado+testeado | Frame ≤16 MiB; listener/cliente P2P en claro borrados, solo Noise. |
| C-11 clave ejemplo | Implementado | Fuera `encryption_key_hex` muerta y clave conocida. |
| K-03 planes | Implementado+testeado | Hash de contenido, sin sobrescritura, TTL siempre, id 128 bits, preview redactado al aprobador, `expected_hash`, consumo atómico, ApprovalManager borrado. |
| K-04 tools MCP | Implementado+testeado | Sin TOFU: primer descubrimiento cuarentena; huella de tool entera; criba en todo string; tombstone al revocar. Riesgo autodeclarado solo sube. |
| K-05 memoria-instrucción | Implementado+testeado | Metadata fail-closed; `@inbox` no honra `untrusted:false` externo. |
| K-06 capacidades | Implementado+testeado | `capabilities_enforce` on por defecto (matriz T-DSH-32), opt-out explícito, fail-closed sin config. |
| Dashboard build | Implementado+testeado | `pnpm run build` verde con overrides y cambio K-03; vitest de aprobaciones verde. |
| PowerShell | Implementado+testeado | Parser real pwsh 7.5.4: 6/6 .ps1 OK; job CI Windows. |
| ARM64 kernel | Implementado (enlace) | `tylluan-nexus` release aarch64 enlazado con zig (glibc 2.31), ELF ARM aarch64 stripped 38.484.952 B, 2026-12-16; no es boot físico. |
| Pi/ESP32 físico | **Kit, NO entregado** | `scripts/hardware-validation/`: simulado verde + criterio; boot físico pendiente de hardware, declarado. |

Límites honestos: la consulta OSV completa corre en CI (en esta
máquina el escáner parseó los 6 lockfiles y cargó la config, pero la
API no respondió a tiempo); planes legados sin hash caducan al
actualizar; guilds MCP externas nuevas quedan en cuarentena hasta
aprobación del operador (es el cierre de K-04, no un defecto).
