# Tylluan en producción — guía de despliegue endurecido

Guía para dejar una instancia de Tylluan lista para producción en una sola
máquina (Linux x86_64 o Windows x86_64, las plataformas con binarios de
release). Principio rector: **el kernel escucha solo en loopback**; si hay
que exponerlo, se hace detrás de un proxy inverso con TLS, nunca abriendo
el puerto del kernel a la red.

## 1. Requisitos reales (medidos en la auditoría de 2026-12-15)

| Recurso | Binario de release | Compilar desde fuente |
|---|---|---|
| RAM | ~40 MB en reposo (perfil portable); 8 GB si se usa perfil `clinic` con embeddings | 8 GB dedicados; en máquina compartida compilar con `-j 2` (sin fijar jobs puede morir por OOM) |
| Disco | ~3 GB con venv de guilds | ~3 GB + `target/` (compilar tests llegó a 18 GB) |
| Tiempo | minutos (descarga + instalador) | ~21 min desde cero (toolchain 1m17s, fetch 1m12s, build release 16m56s en 4 cores) |
| Python | 3.12+ (el instalador crea `~/.tylluan/.venv` con dependencias hash-locked) | idem |
| Rust | no | 1.99.1 exacto (`rust-toolchain.toml`), compilador C/linker |

## 2. Instalación verificada

Usa siempre el instalador de una **release fijada**, nunca la rama `main`:

```bash
# Linux: descarga el instalador de la release y revísalo antes de ejecutarlo
curl -fsSLO https://raw.githubusercontent.com/Forja-orca/tylluan/v0.17.4/install.sh
less install.sh          # revísalo
bash install.sh
```

El instalador descarga el manifiesto externo `checksums.txt` de la release
y verifica el SHA-256 del tarball **antes** de extraer; valida los miembros
del tar (sin rutas absolutas, `..`, enlaces ni dispositivos) y copia solo la
lista blanca (binarios, `guilds/`, `dashboard/`, README, LICENSE). Si la
verificación no puede hacerse, falla cerrado: fija la huella a mano con
`TYLLUAN_EXPECTED_SHA256=<sha256>` o, solo si sabes lo que haces,
`TYLLUAN_ALLOW_UNVERIFIED_ARCHIVE=1` (con aviso). Verificación manual
adicional recomendada: `sha256sum -c checksums.txt` y, si tienes `gh`,
`gh attestation verify` sobre el tarball.

Ojo: copiar solo los binarios no basta para los guilds: el tarball de
release incluye `guilds/` y el instalador lo deja junto a los binarios;
`tylluan-cli doctor` avisa («Guilds core: not found») si falta. La memoria
funciona sin guilds; `tylluan_do` los necesita.

Desde fuente:

```bash
git clone https://github.com/Forja-orca/tylluan.git && cd tylluan
git checkout v0.17.4   # o el commit auditado que vayas a desplegar
cargo build --release --locked -j 2 -p tylluan-kernel --features encryption
cargo build --release --locked -j 2 -p tylluan-cli --features encryption
# Como la release oficial: SQLCipher, cifrado en reposo por defecto
# (interruptor [security] encrypt_at_rest; en Windows hace falta nasm).
# Panel web embebido: añadir --features bundled-dashboard al kernel (requiere Node)
```

## 3. Configuración endurecida

Genera la config con la CLI y revísala antes de arrancar:

```bash
tylluan-cli install --profile portable --no-start   # portable|clinic|server
```

- `portable`: sin descargas de modelos, BM25. El recomendado para empezar.
- `clinic`/`server`: embeddings locales; más RAM y descarga de modelo.

En `~/.tylluan/tylluan.toml` verifica, como mínimo:

```toml
[nexus]
host = "127.0.0.1"        # loopback siempre; exposición vía proxy TLS (§6)
port = 47004
dev_mode = false          # nunca true en producción (bypass de auth local)
# oauth_remembered_consent = false  # A-12: true = consentimiento OAuth recordado emite sin credencial (riesgo de suplantacion local; defecto seguro false)
transport = ["http", "sse"]   # sin "stdio" en servicio: EOF apaga el kernel

[memory]
embedding_model = "none"  # perfil portable; o el modelo de tu perfil

[mesh.gossip]
enabled = false           # mesh/P2P/mDNS solo si los necesitas y los entiendes

[guilds.core]
always_on = []            # guilds perezosos: reposo minimo (medido: 33,5 MB PSS
                          # sin guilds residentes frente a ~173 MB con 3 always-on).
                          # Cada guild Python residente suma ~46 MB PSS.

[security.acl]
default_role = "guest"    # fail-closed: sin guilds
# trust_agent_id_header = false   # default; la identidad viene de la credencial
# U-PANEL-PERMISOS-OPE (operator editable):
# trust_agent_id_header = false   # confia en X-Agent-Id para flota OAuth interna; nunca concede admin ni * (hot-reload)

[security.bash]
# allow_interpreters = false     # default; inyecta TYLLUAN_BASH_ALLOW_INTERPRETERS=1 en guild bash;
                                 # requiere reinicio del guild bash (el entorno se fija al arrancarlo)

[security.acl.roles]
guest = []
reader = ["knowledge", "coloquio", "monitor", "websearch"]
writer = ["knowledge", "coloquio", "monitor", "websearch", "filesystem", "git", "code_analysis"]
admin = ["*"]
```

Reglas de oro:

- **Tokens por agente, vinculados.** Emite tokens con la API de ACL
  (`POST /api/v1/acl/tokens`, clase operador) o enroll: se guardan hasheados
  y vinculados a un `agent_id` (`token_agent_bindings`). La cabecera
  `X-Agent-Id` **no** otorga rol salvo opt-in explícito
  `trust_agent_id_header = true`, y ni aun así concede `admin`. No actives
  el opt-in en producción salvo flota interna controlada; para un cliente
  OAuth de solo lectura es la vía documentada (rol `reader`, nunca admin).
- **Guilds peligrosos con cuentagotas.** `bash` por defecto es solo
  inspección de solo lectura; con `TYLLUAN_BASH_ALLOW_INTERPRETERS=1` pasa a
  ser shell completa con privilegios del usuario: concédelo solo a roles de
  operador. `filesystem` no puede escribir ficheros sensibles ni código de
  guilds/kernel; `database` está confinado a la raíz de datos y no lee las
  BD del kernel. Aun así, concede `writer`/`admin` solo a quien lo necesite.
- **Secretos fuera del repo y con permisos.** El token maestro vive en
  `~/.tylluan/.tylluan-token`; deja el directorio `0700` y los ficheros de
  secretos `0600`:

  ```bash
  chmod 700 ~/.tylluan
  chmod 600 ~/.tylluan/.tylluan-token ~/.tylluan/tylluan.toml
  ```

- **Autorización REST deny-by-default.** Cada ruta tiene clase declarada
  (pública / lectura de agente / escritura de agente / operador); una ruta
  sin clasificar devuelve 403. Un token `guest` u OAuth `scope=mcp` no lee
  ni muta Coloquio, memoria, sesiones ni mailbox.

## 4. Arranque como servicio (systemd de usuario)

Plantilla en [`tylluan.service`](tylluan.service) junto a esta guía:

```bash
mkdir -p ~/.config/systemd/user
cp docs/produccion/tylluan.service ~/.config/systemd/user/
# Edita ExecStart/WorkingDirectory con tus rutas reales
systemctl --user daemon-reload
systemctl --user enable --now tylluan.service
loginctl enable-linger "$USER"   # que arranque sin sesión gráfica
```

Comprobación inmediata:

```bash
curl -fsS http://127.0.0.1:47004/health
tylluan-cli status
tylluan-cli doctor
journalctl --user -u tylluan.service -f   # logs
```

`/health` sin token devuelve solo el estado básico; el detalle
(`?verbose=true`) exige loopback o token maestro.

### Supervisión autorreparable (D4)

La unidad de usuario no sobrevive a un reemplazo de máquina: si el disco o el
`$HOME` cambian, systemd se queda «sin-unidad» y el kernel parado hasta que
alguien lo rearranca a mano. La reparación es un solo comando, idempotente
(ejecutarlo con todo sano no cambia nada):

```bash
bash scripts/supervision-reparar.sh           # diagnostica y repara
bash scripts/supervision-reparar.sh --check   # solo diagnostica (rc 3 si hay algo reparable)
```

El script, en lenguaje llano: comprueba que hay systemd y binario, reinstala
la unidad si falta o apunta a un binario que ya no existe (respetando una
unidad existente que apunte a un binario real; deja `.bak` si regenera),
habilita el arranque automático, intenta activar `linger`, arranca el
servicio si está parado o en `failed` y verifica `/health` (un `degraded`
cuenta como vivo pero se avisa con los `guilds_down`). Sin systemd o sin
binario no inventa nada: sale con código 4 y el paso manual. Ponlo también
en tu chequeo periódico (p. ej. semanal) con `--check`: si un día devuelve
3, la supervisión se ha roto y el mismo script sin `--check` la repara.
Simulación completa sin tocar systemd real:
`bash scripts/test_supervision_reparar.sh`.

## 5. Conectar un cliente MCP

Endpoint único: Streamable HTTP en `http://127.0.0.1:47004/mcp` con
`Authorization: Bearer <token>`. El token maestro está en
`~/.tylluan/.tylluan-token`; para agentes, emite un token vinculado con el
rol mínimo. Ejemplos por cliente en `integrations/` (todos a `/mcp` con
token). El transporte SSE heredado sin cabecera y el puerto antiguo de los
ejemplos viejos no conectan contra la configuración actual.

## 6. Exposición fuera de loopback (solo si es imprescindible)

No cambies `host` a `0.0.0.0`. Pon un proxy inverso con TLS delante
(Caddy/nginx/Traefik) que termine HTTPS, limite por IP si puedes, y reenvíe
a `127.0.0.1:47004`. El kernel sigue viendo loopback; la autenticación por
token sigue siendo obligatoria. Revisa que el proxy no reenvíe cabeceras de
identidad de clientes externos (`X-Agent-Id` no debe venir de fuera).

## 7. Backup y restauración

La CLI hace backup caliente y consistente de las BD (el kernel puede seguir
corriendo) y restauración con snapshot previo (se niega si el kernel del
destino está arriba):

```bash
tylluan-cli backup ~/backups/tylluan-$(date +%F)
# --with-secrets incluye identity.key, oauth_jwt_secret, silva.authority.key y .tylluan-defense-key:
# solo a destino de confianza cifrado, nunca a un repo.
tylluan-cli backup ~/backups/tylluan-$(date +%F)-completo --with-secrets

systemctl --user stop tylluan.service
tylluan-cli restore ~/backups/tylluan-2026-12-15
systemctl --user start tylluan.service
curl -fsS http://127.0.0.1:47004/health
```

Programa el backup (cron o systemd timer) y **prueba la restauración** en un
directorio aparte (`restore --target-dir`) antes de necesitarla. Guarda
también copia de `tylluan.toml` y `.tylluan/agents.toml` (sin secretos en
claro fuera de tu gestor).

## 8. Actualización y rollback

```bash
tylluan-cli backup ~/backups/antes-de-actualizar
tylluan-cli update --check        # solo comprueba
# Actualiza con el instalador de la nueva release fijada (§2) o recompilando
# el commit nuevo; nunca desde la rama main sin fijar.
systemctl --user restart tylluan.service
curl -fsS http://127.0.0.1:47004/health && tylluan-cli doctor
```

Rollback: reinstala la release anterior (mismo procedimiento fijado) y, si
la migración de datos no es compatible hacia atrás, restaura el backup
previo con el servicio parado (§7). Conserva el binario anterior hasta
verificar la nueva versión en real.

## 9. Verificación de aceptación (antes de darlo por producción)

1. `curl /health` 200 y `tylluan-cli doctor` sin errores bloqueantes.
2. Sin token: MCP y REST devuelven 401; `/health?verbose=true` desde fuera
   de loopback no da detalle.
3. Token `guest`/OAuth: no accede a guilds, no lee ni borra Coloquio ni
   memoria por REST (403), y declarar `X-Agent-Id` de un agente admin no
   cambia su rol.
4. Token vinculado `reader`/`writer`: accede solo a sus guilds y a las
   rutas de su clase; rutas de operador devuelven 403.
5. Backup creado y restauración probada en directorio aparte.
6. Reinicio del servicio (o de la máquina) y el kernel vuelve solo, en
   loopback, con los datos intactos.
7. Logs sin secretos y rotación del journal acotada
   (`journalctl --user --vacuum-time=30d` o `SystemMaxUse` en journald).

## 10. Riesgos residuales conocidos

- Sin sandbox por defecto para guilds: un rol con `bash`+opt-in o `admin`
  equivale a ejecución con privilegios del usuario. La ACL es la frontera.
- Federación/gossip: desactívalo si no lo usas; el modo en claro y los
  secretos de pares siguen en revisión (ver informe de auditoría).
- Un solo mantenedor y cambios rápidos: fija versión, lee el CHANGELOG de
  cada salto y no actualices a ciegas en producción.
