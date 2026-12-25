# Shell de defensa (oleada 4, bloques E/F/G)

La lechuza vigila tu territorio sin atar a tu agente. Es un **suelo
determinista cableado a las sesiones reales**
(`crates/tylluan-kernel/src/security/defense_shell.rs`), sin modelo y sin
salida a la red: los canarios están plantados en la puerta MCP (también
el agente de tu IDE por stdio, ver interruptor abajo)/REST/guild, los
órganos internos reportan con la fuente fijada por el canal
autenticado y la contención/espejismo **cortan la sesión-credencial**
sospechosa antes de ejecutar. Relato honesto de lo NO entregado: parser de
logs de router, aviso a un canal externo, pantalla de incidentes en el
panel y cortar procesos ya en ejecución o conexiones ya abiertas. Lo que
sí hace de verdad:

- **Engaño defensivo (E):** canarios de identidad, memoria, herramienta y
  recurso (más inventario/egress que declares), plantados en la puerta
  real: si una llamada MCP/REST/guild los nombra (identidad declarada,
  herramienta, consulta de memoria, recurso o intent; en REST también el
  cuerpo JSON de hasta 1 MiB por defecto —configurable por el operador con `[defense] escaneo_cuerpo_rest_max_bytes`, cota dura 16 MiB—, incluido chunked/sin longitud, leído en streaming con cap), el órgano canario
  abre incidente y la puerta corta esa sesión antes de ejecutar. El
  actor de la puerta sale de la credencial, nunca del nombre declarado:
  declarar el nombre libre de otro agente y tocar un canario contiene a
  la credencial atacante, no a la víctima. Solo si
  activas `engano = "espejo"` la sesión contenida recibe un espejismo
  efímero por plantillas en vez de la denegación: sin datos reales, sin
  egress, con TTL, presupuesto de llamadas y tarpit acotado. Al expirar
  se esfuma; nada real se borra nunca. Los canarios no aparecen en
  ningún listado de herramientas/memoria: nadie legítimo los nombra.
- **Shell-red (F):** perímetro legal que declaras tú por niveles
  (`solo-esta-maquina` por defecto → `mis-agentes` → `mi-red-hasta-router`
  → `mi-circulo`). Fuera del nivel activo no se observa ni se registra nada.
  Sin escaneo intrusivo y nunca fuera de tu red: el inventario nace de lo
  que declaras; lo no conocido genera un «¿es tuyo?», no un castigo.
- **Equipo-incidente (G):** los órganos internos reales reportan al
  suelo: decide (suplantación denegada), guardián (herramienta denegada
  por permisos), egress A2A (destino SSRF/rebinding rechazado) y canario.
  Un log peligroso de esos órganos abre un incidente firmado y
  deduplicado. La fuente la fija el canal autenticado, nunca el payload:
  un agente declarado que fabrica `source:"operator"` o dos fuentes no
  contiene a nadie; el quórum exige credenciales independientes con al
  menos un órgano interno, y la evidencia de un agente solo vale si su
  digest verifica contra el material del evento. Tus agentes declarados tiran de su inbox, confirman (ack) y
  reclaman roles (vigía, evidencia, aviso, contención) con arrendamiento.
  La contención automática exige confianza alta (canario tocado en la
  puerta, marca de espejo, orden tuya o quórum órgano+credencial
  independiente) y solo usa medidas reversibles con expiración. La
  puerta la consulta antes de ejecutar en MCP (`handle_kernel_tool`,
  que también sirve REST `/api/v1/do` y A2A; incluye el agente de tu IDE
  conectado por MCP stdio y el dev-bypass loopback, aunque para ACL sean
  clase local de confianza), en el middleware REST y en la guild REST
  directa: aislar corta la sesión-credencial y el actor-credencial
  (rotar sesión o declarar otro nombre no escapa), congelar bloquea lo
  peligroso y liberar exige reautenticarse con credencial nueva (salvo
  la sesión local fija stdio/dev-bypass, que no tiene credencial nueva
  que presentar: liberarla limpia la contención y un nuevo canario abre
  incidente nuevo). Exento de la puerta solo tú con token maestro o
  sesión de panel: tú liberas. Tú liberas cuando
  quieras desde la lista de incidentes; liberar no revive la credencial
  suspendida. El aviso queda en tu bandeja persistente de operador
  (incidentes/alertas por REST), no solo en la respuesta a quien
  reportó.

## Interruptores (tylluan.toml, sección `[defense]`)

Ver `tylluan.example.toml`: `engano`, `perimetro`, `equipo`,
`contencion_automatica`, `a_quien_despertar`,
`proteger_agente_stdio` (por defecto `true`: el agente de tu IDE por
MCP stdio pasa por la puerta de canarios/contención; ponlo a `false`
solo si quieres eximirlo, y quedará fuera de la defensa), agentes y
dispositivos declarados, y el aviso externo opcional
(`aviso_webhook_activo` apagado por defecto, `aviso_webhook_url` https,
`aviso_webhook_secreto` opcional para firmar HMAC-SHA256 y
`aviso_webhook_permitir_loopback` solo si tu receptor vive en esta
misma máquina). Defectos prudentes: solo avisar, solo esta máquina, solo
aislar la sesión en la puerta, aviso en tu bandeja solo para ti. Un interruptor
mal escrito o fuera de rango falla al arrancar con error en llano, nunca
cae a la defensa por defecto en silencio.

## Rutas REST reales

- `GET /api/v1/security/defense` — estado llano (operador).
- `POST /api/v1/security/defense/event` — evento pasivo; la identidad de
  quien reporta sale de la credencial, nunca del payload.
- `GET /api/v1/security/defense/inbox` — tareas de tu agente declarado.
- `POST /api/v1/security/defense/ack` y `/claim` — confirmación y reclamo.
- `POST /api/v1/security/defense/release` — override del operador
  (`falso_positivo: true` pone el canario en cuarentena).
- `POST /api/v1/security/defense/quarantine/lift` — levantar la
  cuarentena de un canario (operador; `incident_id` o `canario_hash`,
  el hash sale en el estado de defensa).
- `GET /api/v1/security/defense/incidents` — lista de incidentes y
  avisos pendientes del operador (descubrir el id y liberar).
- `POST /api/v1/security/defense/alerts/ack` — confirmar un aviso.
- `POST /api/v1/security/defense/webhook/test` — probar el aviso
  externo (operador; payload sintético marcado como prueba).

## Pantalla de incidentes y aviso externo (oleada 5 D)

En el panel, Seguridad → «Incidentes de defensa»: lista real de
incidentes y avisos pendientes desde estas rutas, detalle en llano
(severidad, estado, medidas con su expiración, equipo y evidencias),
confirmar avisos y liberar/marcar falso positivo con confirmación y
resultado real del kernel. Lo que la API no da se declara en la propia
pantalla.

El aviso externo es un webhook saliente que tú enciendes en
`tylluan.toml`: al nacer un incidente que te despierta, envía solo id,
severidad, confianza, estado y hora (sin actor, sesión, contenido ni
secretos), firmado si pusiste secreto, con reintento acotado a 3
intentos y último resultado visible en el panel. Guardia SSRF: solo
https público (o loopback si lo permites expresamente), resolución
validada y conexión fijada a la dirección validada, redirecciones no
seguidas y destinos internos o de metadata de nube siempre denegados.
La URL y el secreto nunca salen por la API ni se muestran en el panel;
se configuran solo en el TOML.

El estado (eventos con cadena firmada, incidentes, idempotencia, avisos
del operador) persiste firmado en `defense-shell.json` del directorio de
datos, con permisos `0600` en Unix y temporal único creado con
`create_new` (un symlink pre-plantado no se sigue); si no verifica, se
aparta a `.invalid` y se arranca limpio diciéndolo en el log. Sin token
maestro, la clave de firma es aleatoria persistente en
`.tylluan-defense-key` (`0600`), nunca una constante conocida. Las
colecciones tienen techos duros con expulsión del más viejo (eventos,
incidentes, idempotencia, no-conocidos, marcas, reautenticaciones,
señales/evidencia por incidente) y la entrada gigante se rechaza sin
registrar. Si el guardado falla (disco lleno/permisos), avisa en log y
en `persistencia_error` del estado de defensa, nunca en silencio. Los
espejismos no persisten: son efímeros por diseño.

## Límites honestos y resolución siguiente

No entregado todavía, con su resolución:

1. **Panel de modos**: los interruptores `[defense]` ya viajan en los
   presets del operador (diff real, sensibles solo-TOML con fragmento
   exacto; ver `operator-modes.md`) y la pantalla de incidentes ya existe
   (oleada 5 D, sobre estas mismas rutas). Falta el alta de
   agentes/dispositivos declarados desde el panel: hoy es TOML + REST.
2. **Adaptadores IDE** (MCP tirar-del-inbox por IDE/versión) y vigilante
   local: hoy el bus es REST; MCP no garantiza despertar un IDE cerrado.
   Resolución: kit de conformidad etiquetado por IDE y versión.
3. **Nivel 2 con logs reales de router/DNS** por modelo y control de
   router/firewall: no probado en hardware real, no se cuenta como hecho.
   Resolución: parsers con fixtures primero, modelo a modelo después.
4. **Aviso fuera de Tylluan**: el webhook saliente del operador ya existe
   (oleada 5 D, apagado por defecto). No hay canal propio a móvil ni
   aviso entre casas del círculo: tu destino (p. ej. tu puente de
   mensajería) lo eliges y conectas tú. El aviso externo solo nace con
   incidentes que despiertan; el «no conocido» de baja confianza queda
   en tu bandeja del panel, sin webhook.
5. La contención corta MCP (stdio incluido salvo que pongas
   `proteger_agente_stdio = false`), REST `/api/v1/do`, A2A, middleware
   REST y guild REST directa. En REST el canario se escanea en método,
   URI y cuerpo JSON hasta el límite del operador
   (`[defense] escaneo_cuerpo_rest_max_bytes`, defecto 1 MiB, cota
   dura 16 MiB), incluido chunked/sin `Content-Length`: se lee en
   streaming con cap (memoria acotada a límite + un chunk) y por
   encima se rechaza con 413 en llano sin acumular. No-JSON
   (subidas multipart/streaming) no se escanea en el middleware y el
   operador maestro/panel está exento. Es escaneo de
   canarios/contención, no clasificador de contenido: citar un
   ejemplo de inyección en una nota legítima no se deniega por ello
   (en MCP/guild los argumentos se escanean truncados a 64 KiB).
   No corta: procesos ya en ejecución dentro de una guild, conexiones
   SSE/WS ya abiertas ni credenciales en sistemas externos. Con
   `dev_mode` el bypass loopback es clase operador y puede liberar por
   REST como tú: apágalo si no quieres eso. Esas superficies no se
   cuentan como contenidas.
6. Perímetro `mi-red-hasta-router` y `mi-circulo`: hoy solo aceptan
   eventos pasivos que tú conectes por el bus REST; no hay parser de
   logs de router ni aviso entre casas implementados. No se venden
   como perímetro activo.
