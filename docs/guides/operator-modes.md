# Modos del operador (capa humana del panel) / Operator modes

La primera pestaña de Ajustes es **Modos**: una capa humana encima del panel
actual, sin destruirlo. Las pestañas técnicas (General, Inferencia,
Seguridad, Permisos, Conectores, Mantenimiento) siguen accesibles detrás.

Cada modo es un paquete de interruptores **existentes** de `tylluan.toml`.
Antes de aplicar, el panel lee la config real (`GET /api/v1/config`) y el
esquema (`GET /api/v1/config/schema`) y muestra el diff línea a línea con
cuatro estados honestos:

- **Ya está así** — nada que hacer.
- **Se aplica desde aquí** — por la API real: `POST /api/v1/config/validate`
  + `POST /api/v1/config/edit` con etag (copia previa y auditoría del
  kernel), o el endpoint dirigido `POST /api/v1/config/sandbox-profile`
  para el perfil sandbox. Lo aplicado se puede **volver atrás** con el
  inverse exacto.
- **Pendiente: tu mano en `tylluan.toml`** — interruptor real de seguridad
  que la API no escribe a propósito. El panel da el fragmento TOML exacto;
  hasta aplicarlo (y reiniciar si lo pide) el estado es pendiente, nunca
  aplicado.
- **Error: clave desconocida** — errata. La config es estricta y el error se
  muestra en lenguaje llano; no se aplica nada de esa línea.

Modos: menor, dev, Code, uso de computadora, casa/familia, pequeña empresa,
hospital pequeño (humano al mando, no es un dispositivo médico), granja de
inferencia y oficina/equipo. Lo que afloja una protección va marcado, exige
confirmación y queda auditado.

**Modo menor (enforcement en el kernel, oleada 5-C):** interruptor del
operador en llano, `[security] modo_menor = true` en `tylluan.toml`
(sensible solo-TOML: la API no lo escribe ni para apagarlo; apagarlo es
decisión del operador en su fichero y la transición queda auditada en el
log; recarga de config o reinicio lo aplica). Con el modo encendido, lo
peligroso o irreversible de un agente (ejecutar, borrar, comprar, salir
a la red, usar la computadora, enviar correo, empujar código, olvidar
memoria, despachar a un agente externo, y lo no clasificado) **nunca se
ejecuta directo**: o corre en el sandbox estricto real de Tylluan
(guild interna en contenedor Docker estricto sin red; una guild externa
o ya arrancada en el host no cuenta como sandbox) o queda como plan
pendiente que **solo el operador real humano** aprueba (`approve_action`
con hash, sesión de panel o token maestro; la aprobación por par agente
queda apagada y el agente stdio/dev-bypass tampoco aprueba ni su propio
plan ni un grant `always_for_guild`). Lo seguro conocido
(dibujar, recordar, buscar, resumir, coloquio) fluye sin fricción. No
vigila ni moraliza al menor ni lee sus conversaciones. El operador
humano (token maestro/panel) no está cercado; el agente stdio del IDE y
el dev-bypass sí pasan por la puerta. Cableado en la frontera única
`decide()` y en las puertas reales: `tylluan_do` (MCP, REST `/do`,
stdio), MCP directo a guild, REST directa de guild y `@bg:` (al encolar
y al ejecutar el worker). El aviso a los agentes va automático al
conectar (`initialize` MCP, `server/discover`, bootstrap/resume); el
botón de Coloquio queda como aviso extra manual. Límites: la
clasificación es determinista por riesgo declarado y nombre de
guild/tool: ser guild interna no basta para fluir —solo fluye la
safe-list de lectura/dibujo/memoria segura/coloquio; una tool Medium
(git_commit, ingest, seed_import) o con efecto de red/escritura
(research_fetch, clipboard_read, browser_tabs) y lo no clasificado
van a sandbox/aprobación—; las rutas REST peligrosas
sin plan (correo, ingest) se rechazan en llano nombrando al operador;
el uso de computadora con alcance visible sigue no entregado.

## Defensa [defense] en cada modo (oleada 4, E/F/G)

El shell de defensa existe en el kernel (canarios/espejismo, perímetro
declarado, equipo-incidente; ver `defense-shell.md`). Cada modo incluye los
cinco interruptores reales —`engano`, `perimetro`, `equipo`,
`contencion_automatica`, `a_quien_despertar`— con valores prudentes
explicados en llano ES/EN: menor y hospital sin espejo (hospital además
contención `nunca-sin-mi`: el humano decide), casa y pequeña empresa con
espejo y perímetro hasta el router solo con eventos pasivos que conectes,
Code e inferencia con espejo y agentes declarados, oficina con círculo.
Están expuestos en `GET /api/v1/config/schema` como **sensibles solo-TOML**:
el panel muestra diff `ya está así` o `pendiente` con el fragmento
`[defense]` exacto y reinicio; la API nunca los escribe, ni para encender
ni para apagar la defensa. Ampliar el perímetro a la red/círculo, despertar
al círculo o quitar la contención automática va marcado, exige confirmación
y queda auditado. Ningún preset inventa `persona_de_guardia`: exige nombre
escrito por el operador en el TOML.

## No entregado en esta versión (declarado, no fingido)

- **Alta de agentes/dispositivos/canarios declarados desde el panel**: se
  declaran en `tylluan.toml` (`[[defense.agentes]]` /
  `[[defense.dispositivos]]`). Sin alta del operador nadie reporta ni
  reclama roles. Resolución: pantalla de alta sobre la config real.
- **Adaptadores por IDE y logs reales de router/DNS**: el equipo-incidente
  vive en el kernel y sus rutas REST; ningún IDE cerrado se despierta solo.
  Resolución: kit de conformidad por IDE/versión y parsers por modelo con
  fixtures, probados en hardware real.
- **Aviso fuera de Tylluan** (móvil/círculo): el incidente marca a quién
  despertar; el canal lo elige y conecta el operador.
- **Uso de computadora con alcance visible**: no hay config de uso de
  computadora en esta base. El preset solo prepara interruptores existentes
  y declara el resto no entregado; aplicarlo **no** enciende el uso de la
  computadora.

Ninguno de estos se presenta como acabado, prototipo vendible ni kit: están
no entregados hasta que existan, se integren y se prueben.

---

The first Settings tab is **Modes**: a human layer over the existing panel,
without destroying it. Technical tabs remain reachable behind it. Each mode
is a bundle of **existing** `tylluan.toml` switches. Before applying, the
panel reads the real config and schema and shows a line-by-line diff with
four honest states: already set, applies from here (real API: validate +
edit with etag, or the targeted sandbox-profile endpoint; rollback included),
pending for your hand in `tylluan.toml` (exact snippet provided, never faked
as applied), and unknown-key typo error in plain language. Modes: minor,
dev, Code, computer use, home/family, small business, small hospital (human
in command, not a medical device), inference farm, office/team. Anything
that loosens a protection is marked, needs confirmation, and is audited.
Every mode also carries the five real [defense] switches (deception,
perimeter, incident team, automatic containment, who to wake) with prudent
plain-language values; they are exposed in the config schema as sensitive
TOML-only, so the panel shows already-set or pending with the exact
[defense] snippet and never writes them via API. Declared-roster
registration from the panel, per-IDE/router adapters, an external wake
channel and computer use with visible scope are **not delivered** in
this version; the panel declares them with
the resolution that is missing instead of simulating them. Minor mode
is enforced in the kernel (`[security] modo_menor = true`, TOML-only,
turning it off is an audited operator decision): dangerous or
irreversible agent actions never run directly, they go to the real
strict sandbox or stay as a plan only the operator approves; safe
things flow; agents get the notice on connect (initialize/bootstrap).
