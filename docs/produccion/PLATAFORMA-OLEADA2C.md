# Plataforma oleada2-C: cifrado, actualización firmada, servicio y recuperación

Regla de Jose que gobierna todo esto: **nada de jaula**. Defaults seguros,
pero cada puerta tiene interruptor del operador en lenguaje llano. La
fricción vive solo en lo peligroso o irreversible (instalar una release,
volver atrás, sobrescribir un reparto). El uso normal nunca se bloquea.

## 4. SQLCipher vendored (cifrado en reposo)

- Qué es: `rusqlite` con `bundled-sqlcipher-vendored-openssl` tras la
  feature `encryption` del kernel. Licencias: rusqlite MIT, SQLCipher
  BSD-3-Clause, OpenSSL Apache-2.0.
- Interruptor: `[security] encrypt_at_rest` en `tylluan.toml`. Default:
  `true` solo si el binario se compiló con `--features encryption` (decir
  «cifrado» sin poder cifrar sería mentir). El operador puede ponerlo a
  `false` asumiendo bases en claro; si pide `true` en un binario sin
  SQLCipher, el arranque **falla cerrado** con instrucciones, nunca sigue
  en claro en silencio.
- Clave errónea: la primera consulta falla y `open_db` devuelve error
  (fail-closed), verificado por `tests/sqlcipher_audit.rs`.
- Windows: job CI `sqlcipher-vendored` (windows-latest + nasm). Declarado:
  CI, no VM Windows local. El comentario histórico «no soportado en
  Windows» queda corregido: vendored compila con nasm.

## 5. Actualización firmada anti-rollback

- Manifiesto de actualización firmado con minisign (fichero de release update-manifest.json, no vive en el repo)
  (`minisign-verify`, MIT, cero dependencias), secuencia monótona
  anti-rollback guardada junto a los binarios, health-check tras instalar
  y rollback automático a los binarios anteriores si el nuevo no arranca.
- Interruptores:
  - `--update-pubkey <fichero.pub>` o `TYLLUAN_UPDATE_PUBKEY`: fijas la
    clave del equipo y la firma pasa a ser obligatoria.
  - Sin clave fijada (default): checksum independiente + aviso claro; el
    uso normal no se bloquea mientras el equipo no publique su clave.
  - `--require-signature`: exiges firma; si falta clave o firma, error con
    instrucciones.
  - `--no-require-signature`: relajas tú, con aviso.
  - `--allow-downgrade`: volver atrás a propósito.
  - `--no-health-check`: sin comprobación ni rollback automático (tu riesgo).
- Publicar: `scripts/make_update_manifest.py` genera el manifiesto de una
  release; el equipo lo firma con su clave minisign
  (`minisign -Sm update-manifest.json`) y sube manifiesto + `.minisig`
  junto a los artefactos. La clave privada nunca vive en el repo.

## 6. Instalador idempotente de servicio

- `tylluan service install|uninstall|status`. Nada se instala solo.
- Linux: unidad systemd de usuario por defecto (`--scope user`, sin
  admin); `--scope system` si el operador lo decide. `--dry-run` muestra
  sin tocar. Reinstalar idéntico no cambia nada; si difiere, copia `.bak`.
  `--no-hardening` quita el endurecimiento systemd si necesitas escribir
  fuera de `~/.tylluan`. `--no-start` instala sin arrancar. Argumentos
  extra tras `--` (p. ej. `-- --port 47005`).
- Windows: servicio con `windows-service` (MIT-OR-Apache), arranque
  automático, hijo `tylluan-cli start --headless`, parada limpia.
  Requiere consola de administrador y se dice en llano si falta.
  Declarado: compilado y testeado en CI Windows; sin VM Windows local.
- Sin servicio, `tylluan start` manual sigue funcionando: nada se bloquea.

## 9b. Recuperación familiar verificable

- `tylluan recovery split --file <fichero> --out <carpeta>`: cifra el
  fichero con age (MIT-OR-Apache) y reparte su clave con vsss-rs
  (MIT-OR-Apache, Feldman verificable sobre P-256) en partes
  `share-<i>.json`, una por persona de confianza.
- Default 2-de-3; el operador elige `--threshold`/`--shares`
  (2<=K<=N<=20, límites explicados si se salen).
- `tylluan recovery combine --share a.json --share b.json --payload
  payload.age --out <destino>`: verifica cada parte (Feldman) antes de
  combinar; parte falsa o de otro reparto se rechaza con explicación.
  Con menos del umbral no abre nada. No sobrescribe el destino.
- No sobrescribe un reparto existente sin `--force` (las partes viejas
  dejarían de servir). Ensaya la recuperación el mismo día que la creas.

## Licencias adoptadas en esta oleada

| Pieza | Crate | Licencia |
|---|---|---|
| SQLCipher vendored | rusqlite + SQLCipher + OpenSSL | MIT + BSD-3-Clause + Apache-2.0 |
| Firma manifiesto | minisign-verify | MIT |
| Servicio Windows | windows-service | MIT-OR-Apache |
| Servicio Linux | systemd (uso del SO, no enlazado) | LGPL (SO) |
| Reparto verificable | vsss-rs (+ p256) | MIT-OR-Apache (p256 MIT-OR-Apache) |
| Cifrado fichero | age | MIT-OR-Apache |

## Uso de la computadora: lo decide el operador

Nada de esta oleada toca la computadora por su cuenta. Cada acción sobre el
sistema es una orden explícita del operador, con alcance y límites claros:

| Acción | Qué puede tocar | Cuándo | Límite / interruptor |
|---|---|---|---|
| `service install` | Una unidad systemd de usuario (o servicio Windows) | Solo con tu orden | `--dry-run` antes; `--scope user` sin admin por defecto; `--no-start`; `service uninstall` lo retira sin tocar datos |
| `update --install` | Los dos binarios junto al CLI y el estado anti-rollback | Solo con tu orden; `--check` nunca instala | Firma/checksum, anti-rollback, health-check con rollback; `--allow-downgrade` y `--no-health-check` son tuyos |
| `recovery split/combine` | Solo los ficheros que nombras (`--file`, `--out`, `--share`) | Solo con tu orden | No sobrescribe reparto ni destino sin `--force`/nuevo `--out`; umbral elegido por ti |
| SQLCipher | Las bases de datos de Tylluan | Al arrancar el kernel | `[security] encrypt_at_rest` en tu config; `false` = en claro por tu decisión |

Puerta dura solo donde el efecto es peligroso o irreversible: instalar una
release sin verificar, volver atrás sin decirlo, sobrescribir partes de
recuperación o arrancar en claro creyendo que cifras. Todo lo demás es
configuración tuya en lenguaje llano.

## Filtro anti-sobreingeniería (coste vs ganancia medida)

| Bloque | Coste de complejidad | Ganancia medida | Veredicto |
|---|---|---|---|
| 4 SQLCipher vendored | OpenSSL vendored compila ~15-20 min en frío (medido: test completo 21m23s con cola de lock) y engorda el binario; feature opt-in, no en default | Cifrado en reposo real con clave errónea fail-closed (3/3 tests, hmac check failed) sin deps del sistema | Se queda como feature del operador, no default: quien no lo pide no paga el coste |
| 5 minisign-verify | 1 crate cero-dependencias + ~200 líneas propias | Firma verificable sin construir criptografía; anti-rollback y rollback ensayados | Se queda: es la opción más simple que da autenticidad (tough/TUF sería sobreingeniería hoy) |
| 6 systemd + windows-service | Generador de unidad puro (~150 líneas) + módulo Windows cfg | Instalación idempotente ensayada en HOME nuevo; sin NSSM ni scripts frágiles | Se queda; no se añadió gestor de servicios propio ni abstracción multiplataforma |
| 9b vsss-rs + age | 2 crates + p256; reparto en ficheros JSON legibles | 2-de-3 verificable ensayado (cualquier par, parte falsa detectada, mezcla rechazada) | Se queda; Pedersen/TSS umbral completo sería sobreingeniería para familia |

Descartado por sobreingeniería en esta oleada: TUF/tough (fase 2 solo si hay
clave y releases firmadas reales), Pedersen (Feldman basta: el verificador
público no revela la clave), abstracción de servicios multiplataforma,
daemon propio de actualización.

## Presupuesto 150 MB y regresiones (medido, no dogma)

- Binario CLI debug con las piezas nuevas: 120 MB (con símbolos de debug;
  release con strip es mucho menor, no medido en esta oleada). Incluso en
  debug queda bajo la guía de 150 MB. RSS de `tylluan-cli --version`:
  ~11 MB. Sin regresión de suite: CLI 132+13+5 tests verdes, SQLCipher 3/3.
- Ninguna simplificación degradó capacidades verificadas: no se recortó
  nada existente; las piezas son aditivas e incrementales sobre la
  arquitectura actual (sin reescribir núcleo).
