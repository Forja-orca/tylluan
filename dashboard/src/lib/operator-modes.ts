// Capa humana de modos del operador (ciclo 2, bloque UI).
//
// Regla de Jose: ningun control humo. Cada preset es un paquete de
// interruptores EXISTENTES de tylluan.toml. El diff contra la config real
// clasifica cada cambio en:
//   - already:            ya esta asi, nada que hacer.
//   - applicable:         se puede aplicar desde el panel por la API real
//                         (config/validate + config/edit con etag, o el
//                         endpoint dirigido de perfil sandbox).
//   - pending-operator:   el interruptor existe pero la API no lo escribe
//                         (sensible / solo operador en tylluan.toml). Se
//                         muestra el fragmento TOML exacto y el estado
//                         queda "pendiente", nunca "aplicado".
//   - unknown-key:        la clave no existe en la config ni en el esquema:
//                         errata. Error en llano, no se aplica nada de esa
//                         linea.
// La defensa (oleada 4, E/F/G) existe en el kernel y esta CABLEADA a las
// sesiones reales (H): canarios plantados en la puerta MCP/REST/guild,
// organos internos que reportan con procedencia fijada por el canal,
// contencion/espejo que cortan esa sesion-credencial y aviso persistente
// en la bandeja del operador por REST. Interruptores [defense] en
// tylluan.toml expuestos en el esquema como sensibles solo-TOML. Cada
// preset los incluye con valores prudentes: el diff sale ya-asi o
// pendiente con el fragmento [defense] exacto, nunca aplicado desde el
// panel (la API no los escribe a proposito, ni para encender ni para
// apagar la defensa). Oleada 5-D entrego el aviso externo por webhook
// firmado (apagado por defecto; aviso_webhook_* solo-TOML en [defense],
// probarlo desde la pantalla exige operador humano) y la pantalla de
// incidentes del panel sobre la API real (confirmar aviso, liberar
// contencion, probar el webhook). OJO honesto: NO entregado todavia el
// parser de logs de router ni cortar procesos ya en ejecucion o
// conexiones ya abiertas. Los textos de abajo lo dicen tal cual.
// Lo que aun NO existe (alta de agentes/dispositivos declarados desde el
// panel, adaptadores IDE/router real, llamada/movil directo o aviso
// automatico al circulo, uso de computadora con alcance) se declara
// no disponible / no entregado,
// con la resolucion que falta. Oleada 5-C: el modo menor ya tiene
// enforcement en el kernel (security.modo_menor, solo-TOML) y aviso
// automatico al conectar (initialize/bootstrap); el boton de Coloquio
// queda como aviso extra manual.

export type Lang = 'es' | 'en';
export type ConfigValue = boolean | number | string;

export interface Bilingual {
  es: string;
  en: string;
}

export interface PresetEdit {
  key: string;
  value: ConfigValue;
  /** Que hace, en lenguaje llano. */
  plain: Bilingual;
  /** true si afloja una proteccion o abre superficie: exige confirmacion. */
  dangerous?: boolean;
}

export interface UnavailableControl {
  id: string;
  plain: Bilingual;
  /** Que falta para entregarlo de verdad (resolucion, no promesa). */
  resolution: Bilingual;
}

export interface OperatorPreset {
  id: string;
  name: Bilingual;
  /** Para quien es y que gana, en llano y expansivo. */
  summary: Bilingual;
  /** Lo que este modo NO hace (limites honestos). */
  limits: Bilingual;
  edits: PresetEdit[];
  unavailable: UnavailableControl[];
}

export interface SchemaFieldMeta {
  key: string;
  editable_via_api?: boolean;
  requires_restart?: boolean;
  sensitive?: boolean;
  reason?: string;
  type?: string;
  /** Valores validos de un enum segun el esquema real (p. ej. defense.*). */
  options?: string[];
}

export type DiffStatus = 'already' | 'applicable' | 'pending-operator' | 'unknown-key';

export interface PresetDiffLine {
  key: string;
  plain: Bilingual;
  current: ConfigValue | undefined;
  desired: ConfigValue;
  status: DiffStatus;
  requiresRestart: boolean;
  dangerous: boolean;
  /** Via real de aplicacion cuando status=applicable. */
  via?: 'config-edit' | 'sandbox-profile';
  /** Motivo en llano cuando no se puede aplicar desde el panel. */
  reason?: Bilingual;
}

const b = (es: string, en: string): Bilingual => ({ es, en });

// Controles que esta base todavia no tiene. Se nombran en cada preset donde
// el operador los esperaria, como NO entregados.
export const UNAVAILABLE = {
  defenseDeclared: {
    id: 'defense-declared-roster',
    plain: b(
      'Alta de agentes, dispositivos y canarios declarados desde el panel: no disponible; se declaran en tylluan.toml ([[defense.agentes]] / [[defense.dispositivos]]). Sin alta del operador, ningun agente reporta ni reclama roles.',
      'Registering declared agents, devices and canaries from the panel: not available; they are declared in tylluan.toml ([[defense.agentes]] / [[defense.dispositivos]]). Without operator registration, no agent reports or claims roles.',
    ),
    resolution: b(
      'Falta la pantalla de alta sobre la config real. Los interruptores [defense] de este preset si son reales y quedan pendientes de tu mano en el TOML, con el fragmento exacto.',
      'The registration screen over the real config is missing. The [defense] switches in this preset are real and stay pending for your hand in the TOML, with the exact snippet.',
    ),
  },
  defenseRemaining: {
    id: 'defense-remaining',
    plain: b(
      'Huecos de la defensa: no disponible todavia el parser de logs de router ni inventario pasivo de red, y la contencion no corta procesos ya en ejecucion ni conexiones SSE/WS ya abiertas. Lo que si hace ya: canarios en la puerta MCP (tambien tu agente de IDE por stdio, salvo que pongas proteger_agente_stdio = false en [defense])/REST/guild, organos internos que abren incidente firmado, contencion/espejo que cortan la sesion-credencial sospechosa (declarar el nombre de otro no lo encuadra), pantalla de incidentes en el panel (confirmar aviso, liberar contencion y probar el aviso externo, solo operador humano) y aviso externo por webhook firmado si lo enciendes en el TOML (aviso_webhook_* en [defense], apagado por defecto; sin encenderlo, el aviso queda en tu bandeja).',
      'Defense gaps: not available yet, the router-log parser or passive network inventory, and containment does not cut already-running processes or already-open SSE/WS connections. What it already does: canaries at the MCP gate (including your IDE agent over stdio, unless you set proteger_agente_stdio = false in [defense])/REST/guild, internal organs opening a signed incident, containment/mirage cutting the suspicious credential session (declaring another agent name does not frame them), an incident screen in the panel (acknowledge alerts, release containment and test the external alert, human operator only), and a signed external webhook alert if you turn it on in the TOML (aviso_webhook_* in [defense], off by default; until then the alert stays in your inbox).',
    ),
    resolution: b(
      'Falta el parser de router por modelo con fixtures y una via para procesos en ejecucion y conexiones ya abiertas. Hasta entonces ningun preset promete eso; el webhook y la pantalla de incidentes ya estan entregados y no se venden como hueco.',
      'The per-model router parser with fixtures and a path for running processes and already-open connections are missing. Until then no preset promises that; the webhook and the incident screen are already delivered and are not sold as a gap.',
    ),
  },
  defenseAdapters: {
    id: 'defense-ide-router-adapters',
    plain: b(
      'Adaptadores por IDE y logs reales de router/DNS: no disponible en esta version. El equipo-incidente vive en el kernel y sus rutas REST; ningun IDE cerrado se despierta por arte de magia y el perimetro hasta el router solo mira eventos pasivos que tu conectes, sin escanear nada.',
      'Per-IDE adapters and real router/DNS logs: not available in this version. The incident team lives in the kernel and its REST routes; no closed IDE wakes by magic and the router perimeter only sees passive events you connect, scanning nothing.',
    ),
    resolution: b(
      'Falta el kit de conformidad por IDE/version y los parsers de router por modelo con fixtures. Hasta probarlo en hardware real, no se cuenta como hecho.',
      'The per-IDE/version conformance kit and per-model router parsers with fixtures are missing. Until tested on real hardware, it is not counted as done.',
    ),
  },
  wakeChannel: {
    id: 'defense-wake-channel',
    plain: b(
      'Aviso fuera de Tylluan: el canal webhook ya esta entregado (aviso minimo firmado a tu destino https, o http a loopback si lo permites; aviso_webhook_* en [defense], apagado por defecto, probarlo desde la pantalla de incidentes). Lo que no hay (no disponible): llamada o movil directo ni mensaje automatico a cada miembro del circulo; a tu movil solo llega si tu receptor webhook lo reenvia.',
      'Alerting outside Tylluan: the webhook channel is delivered (minimal signed alert to your https destination, or http to loopback if you allow it; aviso_webhook_* in [defense], off by default, testable from the incident screen). What does not exist: a direct phone call/mobile alert or an automatic message to each circle member; it reaches your phone only if your webhook receiver forwards it.',
    ),
    resolution: b(
      'Para movil/llamada/circulo falta un receptor tuyo que reciba el webhook y lo reenvie, o un adaptador por canal probado. No se simula con un aviso decorativo.',
      'For phone/call/circle, your own receiver forwarding the webhook, or a tested per-channel adapter, is missing. It is not simulated with a decorative alert.',
    ),
  },
  computerUse: {
    id: 'computer-use-scope',
    plain: b(
      'Uso de la computadora por el agente con alcance visible (que apps/carpetas): no disponible en esta version.',
      'Agent computer use with visible scope (which apps/folders): not available in this version.',
    ),
    resolution: b(
      'No hay config de uso de computadora en esta base. Este preset solo ajusta los interruptores que si existen y declara el resto no entregado.',
      'There is no computer-use config in this base. This preset only adjusts switches that do exist and declares the rest not delivered.',
    ),
  },
} satisfies Record<string, UnavailableControl>;

// Interruptores reutilizados entre presets (una sola definicion en llano).
const E = {
  modoMenorOn: {
    key: 'security.modo_menor',
    value: true,
    plain: b(
      'Modo menor en el kernel: lo peligroso o irreversible de un agente nunca se ejecuta directo; va al sandbox estricto real o queda como plan pendiente de tu aprobacion. Lo seguro (dibujar, recordar, buscar) fluye. El aviso a los agentes va al conectar (initialize/bootstrap). Solo tu mano en tylluan.toml lo enciende o lo apaga; apagarlo queda auditado.',
      'Minor mode in the kernel: dangerous or irreversible agent actions never run directly; they go to the real strict sandbox or stay as a plan pending your approval. Safe things (drawing, remembering, searching) flow. Agents get the notice on connect (initialize/bootstrap). Only your hand in tylluan.toml turns it on or off; turning it off is audited.',
    ),
  },
  modoMenorOff: {
    key: 'security.modo_menor',
    value: false,
    dangerous: true,
    plain: b(
      'Modo menor apagado: este modo no es para menores usando agentes. Riesgo: lo peligroso vuelve a las puertas normales de este preset, sin plan de aprobacion por modo menor. Solo tu mano en tylluan.toml lo apaga y queda auditado.',
      'Minor mode off: this mode is not for minors using agents. Risk: dangerous actions return to this preset normal gates, with no minor-mode approval plan. Only your hand in tylluan.toml turns it off and it is audited.',
    ),
  },
  intentFilterOn: {
    key: 'security.intent_filter',
    value: true,
    plain: b(
      'Filtro de intenciones destructivas encendido: bloquea ordenes tipo borrar todo o tirar tablas antes de ejecutarlas.',
      'Destructive-intent filter on: blocks orders like wipe everything or drop tables before they run.',
    ),
  },
  capabilitiesEnforceOn: {
    key: 'security.capabilities_enforce',
    value: true,
    plain: b(
      'Capacidades de guild impuestas: cada herramienta solo puede hacer lo que declaro (ejecutar, ficheros).',
      'Guild capabilities enforced: each tool can only do what it declared (execution, files).',
    ),
  },
  sandboxStrict: {
    key: 'security.sandbox.profile',
    value: 'strict',
    plain: b(
      'Sandbox estricto: las herramientas corren aisladas (sin red, ficheros en solo lectura salvo el espacio de trabajo).',
      'Strict sandbox: tools run isolated (no network, read-only files except the workspace).',
    ),
  },
  sandboxBalanced: {
    key: 'security.sandbox.profile',
    value: 'balanced',
    plain: b(
      'Sandbox equilibrado: aislamiento para codigo y terminal, el resto segun lo que cada herramienta declara.',
      'Balanced sandbox: isolation for code and terminal, the rest per each tool declaration.',
    ),
  },
  sandboxEnabled: {
    key: 'security.sandbox.enabled',
    value: true,
    plain: b(
      'Sandbox encendido: el aislamiento anterior se aplica de verdad (requiere el motor de contenedores del operador).',
      'Sandbox on: the isolation above actually applies (needs the operator container engine).',
    ),
  },
  sandboxNetworkOff: {
    key: 'security.sandbox.network',
    value: false,
    plain: b(
      'Sin red dentro del sandbox: lo aislado no puede salir a internet.',
      'No network inside the sandbox: isolated work cannot reach the internet.',
    ),
  },
  externalAclOn: {
    key: 'security.external_acl.enabled',
    value: true,
    plain: b(
      'Lista de servidores externos por agente encendida: un agente solo usa los servidores MCP externos que el operador le declaro. Ojo: si la lista esta vacia, corta el acceso externo.',
      'Per-agent external server allow-list on: an agent only uses external MCP servers the operator declared for it. Careful: an empty list cuts external access.',
    ),
  },
  guardianEnforce: {
    key: 'security.guardian_cedar.mode',
    value: 'enforce',
    plain: b(
      'Guardian en modo imponer: si una regla de seguridad no se puede evaluar, se nombra y degrada, nunca pasa en silencio.',
      'Guardian in enforce mode: if a security rule cannot be evaluated it is named and degrades, never passes silently.',
    ),
  },
  injectionGateDangerous: {
    key: 'security.injection_classifier_mode',
    value: 'gate_dangerous',
    plain: b(
      'Clasificador de inyecciones solo en lo peligroso: anade friccion a efectos peligrosos o irreversibles; dibujar, recordar o resumir no se bloquea por esta senal.',
      'Injection classifier only on dangerous effects: adds friction to dangerous or irreversible effects; drawing, remembering or summarising is never blocked by this signal.',
    ),
  },
  deterministicJudgeOn: {
    key: 'security.deterministic_judge_fallback',
    value: true,
    plain: b(
      'Juez local determinista encendido: la capa de escritura responde siempre aunque no haya modelo juez disponible.',
      'Deterministic local judge on: the write layer always answers even with no judge model available.',
    ),
  },
  cloudChatOff: {
    key: 'inference.points.chat.cloud_enabled',
    value: false,
    plain: b(
      'Nube de chat apagada: la conversacion no sale a un proveedor externo.',
      'Chat cloud off: conversation does not leave to an external provider.',
    ),
  },
  hfDownloadOff: {
    key: 'nexus.allow_hf_download',
    value: false,
    plain: b(
      'Descarga de modelos apagada: Tylluan no baja nada de internet por su cuenta.',
      'Model downloads off: Tylluan downloads nothing from the internet on its own.',
    ),
  },
  exposeGuildToolsOff: {
    key: 'nexus.expose_guild_tools',
    value: false,
    plain: b(
      'Herramientas internas no expuestas: el agente ve las 6 herramientas soberanas, no todo el catalogo.',
      'Internal tools not exposed: the agent sees the 6 sovereign tools, not the whole catalogue.',
    ),
  },
  p2pOff: {
    key: 'p2p.enabled',
    value: false,
    plain: b('Red P2P apagada: nada escucha hacia fuera por esa via.', 'P2P network off: nothing listens outward that way.'),
  },
  tunnelOff: {
    key: 'tunnel.enabled',
    value: false,
    plain: b('Tunel apagado: el panel no se expone fuera de esta maquina por tunel.', 'Tunnel off: the panel is not exposed beyond this machine by tunnel.'),
  },
  mdnsAdvertiseOff: {
    key: 'mdns.advertise',
    value: false,
    plain: b('No anunciar el nodo en la red local.', 'Do not advertise the node on the local network.'),
  },
  mdnsDiscoverOff: {
    key: 'mdns.discover',
    value: false,
    plain: b('No descubrir otros nodos en la red local.', 'Do not discover other nodes on the local network.'),
  },
  publicDiagnosticsOff: {
    key: 'security.public_diagnostics',
    value: false,
    plain: b(
      'Diagnostico publico apagado: sin credencial solo se dice estado, sin version ni catalogo.',
      'Public diagnostics off: without credentials only status is shown, no version or catalogue.',
    ),
  },
  fleetHidden: {
    key: 'security.fleet_visible_to_agents',
    value: false,
    plain: b(
      'Flota no visible entre agentes: cada agente ve lo suyo; el operador ve todo.',
      'Fleet not visible across agents: each agent sees its own work; the operator sees everything.',
    ),
  },
  a2aLocalOff: {
    key: 'security.allow_a2a_agents_on_local_network',
    value: false,
    plain: b(
      'Agentes externos A2A no pueden apuntar a tu red local (anti-SSRF).',
      'External A2A agents cannot target your local network (anti-SSRF).',
    ),
  },
  encryptAtRestOn: {
    key: 'security.encrypt_at_rest',
    value: true,
    plain: b(
      'Cifrado en reposo encendido: las bases se guardan cifradas (SQLCipher). En un binario sin esa capacidad, pedirlo es error duro, nunca cifrado de mentira.',
      'Encryption at rest on: databases are stored encrypted (SQLCipher). On a binary without that capability, asking for it is a hard error, never fake encryption.',
    ),
  },
} satisfies Record<string, PresetEdit>;

// --- Defensa [defense] (oleada 4, E/F/G): valores reales del kernel ---
// Sensibles solo-TOML: el panel muestra diff/pendiente, nunca los aplica.
// `dangerous` = afloja la defensa o amplia lo observado/despertado mas alla
// de esta maquina y tus agentes declarados: exige confirmacion.

export const DEFENSE_KEYS = [
  'defense.engano',
  'defense.perimetro',
  'defense.equipo',
  'defense.contencion_automatica',
  'defense.a_quien_despertar',
] as const;

const DEFENSE_PLAIN: Record<string, Bilingual> = {
  'engano:solo-avisar': b(
    'Engano defensivo en solo-avisar: los canarios (identidad, memoria, herramienta, recurso) estan plantados en la puerta MCP/REST/guild; si una llamada real los nombra, el organo canario abre incidente y deja aviso en tu bandeja de operador. Sin espejismo y sin cortar por el canario solo: contener depende de tu interruptor de contencion.',
    'Defensive deception on warn-only: canaries (identity, memory, tool, resource) are planted at the MCP/REST/guild gate; if a real call names one, the canary organ opens an incident and leaves an alert in your operator inbox. No mirage and no cut from the canary alone: containment depends on your containment switch.',
  ),
  'engano:espejo': b(
    'Engano defensivo en espejo: si una llamada real toca un canario, la puerta MCP/REST/guild corta esa sesion y le sirve un espejismo efimero sin datos reales ni salida a la red, con TTL y presupuesto acotados. Nada real se borra.',
    'Defensive deception on mirror: if a real call touches a canary, the MCP/REST/guild gate cuts that session and serves it an ephemeral mirage with no real data and no network egress, bounded TTL and budget. Nothing real is deleted.',
  ),
  'perimetro:solo-esta-maquina': b(
    'Perimetro solo-esta-maquina: Tylluan protege esta maquina y no mira tu red.',
    'Perimeter this-machine-only: Tylluan protects this machine and does not look at your network.',
  ),
  'perimetro:mis-agentes': b(
    'Perimetro mis-agentes: protege esta maquina y tus agentes declarados en el TOML; no mira tu red. Sin agentes declarados, nadie reporta ni reclama.',
    'Perimeter my-agents: protects this machine and your agents declared in the TOML; it does not look at your network. With no declared agents, nobody reports or claims.',
  ),
  'perimetro:mi-red-hasta-router': b(
    'Perimetro mi-red-hasta-router: acepta eventos pasivos de red que tu conectes y reportes por REST; hoy no hay parser de router ni inventario pasivo, no escanea nada y no observa tu red por si solo. Riesgo: mas superficie declarada en casa/empresa, por eso pide confirmacion.',
    'Perimeter my-network-to-the-router: accepts passive network events you connect and report over REST; today there is no router parser or passive inventory, it scans nothing and does not observe your network on its own. Risk: more declared surface at home/business, hence confirmation.',
  ),
  'perimetro:mi-circulo': b(
    'Perimetro mi-circulo: acepta eventos de federacion reportados por REST; hoy no hay aviso automatico entre casas. Riesgo: si conectas ese reporte, el circulo ve que hubo un incidente, por eso pide confirmacion.',
    'Perimeter my-circle: accepts federation events reported over REST; today there is no automatic home-to-home alert. Risk: if you connect that reporting, the circle sees an incident happened, hence confirmation.',
  ),
  'equipo:solo-avisar': b(
    'Equipo-incidente en solo-avisar: un log peligroso de un organo interno (decide, guardian, egress, canario) abre incidente firmado y deja aviso en tu bandeja y en la pantalla de incidentes; si encendiste el webhook (aviso_webhook_* en [defense]), tambien sale el aviso minimo firmado a tu destino. Los agentes no se reparten roles hasta que actives coordinarse.',
    'Incident team on warn-only: a dangerous log from an internal organ (decide, guardian, egress, canary) opens a signed incident and leaves an alert in your inbox and the incident screen; if you turned the webhook on (aviso_webhook_* in [defense]), the minimal signed alert also goes to your destination. Agents do not split roles until you enable coordinate.',
  ),
  'equipo:coordinarse': b(
    'Equipo-incidente en coordinarse: ante un incidente de un organo interno, tus agentes declarados reclaman roles (vigia, evidencia, aviso, contencion) en la bandeja REST, con caducidad. No se despiertan solos: consultan la bandeja; a ti te avisa la pantalla de incidentes y, si lo encendiste, el webhook. Solo agentes declarados por ti.',
    'Incident team on coordinate: on an incident from an internal organ, your declared agents claim roles (watch, evidence, alert, containment) in the REST inbox, with expiry. They do not wake on their own: they poll the inbox; you are alerted by the incident screen and, if you turned it on, the webhook. Only agents declared by you.',
  ),
  'contencion_automatica:nunca-sin-mi': b(
    'Contencion automatica nunca-sin-mi: Tylluan detecta y avisa, pero no aisla ni congela nada sin ti. Riesgo: hasta que respondas, la sesion sospechosa sigue como estaba.',
    'Automatic containment never-without-me: Tylluan detects and warns, but isolates and freezes nothing without you. Risk: until you respond, the suspicious session stays as it was.',
  ),
  'contencion_automatica:solo-aislar-sesion': b(
    'Contencion automatica solo-aislar-sesion: con confianza alta, la puerta MCP/REST/guild deja de ejecutar para esa sesion-credencial y actor, reversible y con caducidad; el resto del equipo sigue. Liberas desde la pantalla de incidentes del panel (solo operador humano: ni dev-bypass ni tu agente stdio pueden liberar).',
    'Automatic containment isolate-session-only: on high confidence, the MCP/REST/guild gate stops executing for that credential-session and actor, reversible with expiry; the rest of the team keeps working. You release from the panel incident screen (human operator only: neither dev bypass nor your stdio agent can release).',
  ),
  'contencion_automatica:aislar-y-congelar': b(
    'Contencion automatica aislar-y-congelar: con confianza alta, la puerta MCP/REST/guild corta la sesion-credencial y ademas bloquea lo peligroso e irreversible, reversible y con caducidad. No corta procesos ya en ejecucion. Nada real se borra.',
    'Automatic containment isolate-and-freeze: on high confidence, the MCP/REST/guild gate cuts the credential-session and also blocks dangerous and irreversible actions, reversible with expiry. It does not cut already-running processes. Nothing real is deleted.',
  ),
  'a_quien_despertar:solo-a-mi': b(
    'A quien despertar: solo a ti, el operador. El aviso queda en tu bandeja persistente y en la pantalla de incidentes del panel; a tu movil solo llega si enciendes el webhook (aviso_webhook_* en [defense]) hacia un receptor tuyo que lo reenvie.',
    'Who to wake: only you, the operator. The alert stays in your persistent inbox and the panel incident screen; it reaches your phone only if you turn the webhook on (aviso_webhook_* in [defense]) towards a receiver of yours that forwards it.',
  ),
  'a_quien_despertar:mi-circulo': b(
    'A quien despertar: a ti y a tu circulo declarado (la marca de despertar nombra al circulo). Riesgo: si enciendes el webhook hacia un receptor del circulo, ese receptor recibe el aviso minimo del incidente (metadatos, sin contenido); no hay mensaje automatico a cada casa. Por eso pide confirmacion.',
    'Who to wake: you and your declared circle (the wake mark names the circle). Risk: if you turn the webhook on towards a circle receiver, that receiver gets the minimal incident alert (metadata, no content); there is no automatic message to each home. Hence confirmation.',
  ),
};

interface DefenseChoice {
  engano: 'solo-avisar' | 'espejo';
  perimetro: 'solo-esta-maquina' | 'mis-agentes' | 'mi-red-hasta-router' | 'mi-circulo';
  equipo: 'solo-avisar' | 'coordinarse';
  contencion: 'nunca-sin-mi' | 'solo-aislar-sesion' | 'aislar-y-congelar';
  despertar: 'solo-a-mi' | 'mi-circulo';
}

function defenseEdits(c: DefenseChoice): PresetEdit[] {
  const line = (field: string, value: string, dangerous = false): PresetEdit => ({
    key: `defense.${field}`,
    value,
    plain: DEFENSE_PLAIN[`${field}:${value}`],
    ...(dangerous ? { dangerous: true } : {}),
  });
  return [
    line('engano', c.engano),
    line(
      'perimetro',
      c.perimetro,
      c.perimetro === 'mi-red-hasta-router' || c.perimetro === 'mi-circulo',
    ),
    line('equipo', c.equipo),
    line('contencion_automatica', c.contencion, c.contencion === 'nunca-sin-mi'),
    line('a_quien_despertar', c.despertar, c.despertar === 'mi-circulo'),
  ];
}

export const OPERATOR_PRESETS: OperatorPreset[] = [
  {
    id: 'minor',
    name: b('Modo menor', 'Minor mode'),
    summary: b(
      'Para cuando un menor usa los agentes en casa. Lo peligroso o irreversible (ejecutar, borrar, comprar, salir a la red, usar la computadora) pasa por sandbox estricto o aprobacion del operador; lo seguro (dibujar, contar, recordar) fluye sin friccion. El guardian para el peligro; no vigila ni moraliza al menor.',
      'For when a minor uses the agents at home. Dangerous or irreversible actions (execute, delete, buy, network egress, computer use) go through the strict sandbox or operator approval; safe things (drawing, stories, remembering) flow without friction. The guardian stops danger; it does not watch or moralise the minor.',
    ),
    limits: b(
      'Este modo no lee las conversaciones del menor ni juzga contenidos. Defensa prudente: canarios que avisan sin espejismo, solo esta maquina, la puerta corta la sesion sospechosa y el aviso queda en tu bandeja. La puerta dura vive en el kernel con security.modo_menor = true en tylluan.toml (pendiente hasta tu mano y recarga/reinicio; el panel no lo finge aplicado): sin sandbox estricto real, lo peligroso queda como plan que solo tu apruebas. Limite: una guild externa o ya arrancada en el host no es sandbox, pide aprobacion; el uso de computadora sigue sin alcance visible entregado.',
      'This mode does not read the minor conversations or judge content. Prudent defense: canaries that warn without a mirage, this machine only, the gate cuts the suspicious session and the alert stays in your inbox. The hard gate lives in the kernel with security.modo_menor = true in tylluan.toml (pending until your hand and reload/restart; the panel never fakes it applied): without a real strict sandbox, dangerous actions stay as a plan only you approve. Limit: an external guild or one already running on the host is not a sandbox, it asks approval; computer use still has no delivered visible scope.',
    ),
    edits: [
      E.modoMenorOn,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxEnabled,
      E.sandboxStrict,
      E.sandboxNetworkOff,
      E.externalAclOn,
      E.guardianEnforce,
      E.injectionGateDangerous,
      E.deterministicJudgeOn,
      E.cloudChatOff,
      E.hfDownloadOff,
      E.exposeGuildToolsOff,
      E.p2pOff,
      E.tunnelOff,
      E.mdnsAdvertiseOff,
      E.mdnsDiscoverOff,
      E.publicDiagnosticsOff,
      E.fleetHidden,
      E.a2aLocalOff,
      ...defenseEdits({ engano: 'solo-avisar', perimetro: 'solo-esta-maquina', equipo: 'solo-avisar', contencion: 'solo-aislar-sesion', despertar: 'solo-a-mi' }),
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 2,
        plain: b(
          'Maximo 2 herramientas a la vez: ritmo tranquilo y predecible en casa.',
          'At most 2 tools at once: calm, predictable pace at home.',
        ),
      },
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.computerUse, UNAVAILABLE.defenseDeclared, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'dev',
    name: b('Modo dev', 'Dev mode'),
    summary: b(
      'Para desarrollar con todo configurable por el operador. Afloja solo lo que da friccion al desarrollar (guardian observando, clasificador solo como senal, flota visible) y lo explica antes. Lo que afloja exige confirmacion y queda auditado; nada se afloja en silencio.',
      'For developing with everything operator-configurable. It loosens only what adds development friction (guardian observing, classifier as signal only, fleet visible) and explains it first. Anything loosened needs confirmation and is audited; nothing loosens silently.',
    ),
    limits: b(
      'Dev no apaga el filtro de intenciones destructivas ni expone herramientas internas: eso sigue siendo decision manual en tylluan.toml, con su riesgo escrito. Defensa en solo-avisar y contencion nunca-sin-mi para no aislarte tu propia sesion desarrollando; eso afloja y pide confirmacion.',
      'Dev does not turn off the destructive-intent filter or expose internal tools: that stays a manual tylluan.toml decision, with its risk written down. Defense warn-only and containment never-without-me so your own dev session is not isolated; that loosens and needs confirmation.',
    ),
    edits: [
      E.modoMenorOff,
      {
        key: 'security.guardian_cedar.mode',
        value: 'observe',
        dangerous: true,
        plain: b(
          'Guardian observando: evalua y audita, pero una regla no evaluada no degrada el doctor. Riesgo: un fallo de evaluacion puede pasar sin degradar.',
          'Guardian observing: it evaluates and audits, but an unevaluated rule does not degrade the doctor. Risk: an evaluation failure can pass without degrading.',
        ),
      },
      {
        key: 'security.injection_classifier_mode',
        value: 'signal',
        dangerous: true,
        plain: b(
          'Clasificador de inyecciones solo como senal: puntua y registra, nunca bloquea. Riesgo: una inyeccion marcada puede seguir si otra puerta no la para.',
          'Injection classifier as signal only: scores and logs, never blocks. Risk: a flagged injection can proceed if no other gate stops it.',
        ),
      },
      {
        key: 'security.fleet_visible_to_agents',
        value: true,
        dangerous: true,
        plain: b(
          'Flota visible entre agentes: cada agente ve la actividad de los demas. Riesgo: mas superficie de enumeracion entre agentes.',
          'Fleet visible across agents: each agent sees the others activity. Risk: more cross-agent enumeration surface.',
        ),
      },
      E.sandboxBalanced,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 8,
        plain: b('Hasta 8 herramientas a la vez para iterar rapido.', 'Up to 8 tools at once for fast iteration.'),
      },
      ...defenseEdits({ engano: 'solo-avisar', perimetro: 'solo-esta-maquina', equipo: 'solo-avisar', contencion: 'nunca-sin-mi', despertar: 'solo-a-mi' }),
      {
        key: 'inference.llama.temperature',
        value: 0.7,
        plain: b('Temperatura del modelo local en 0.7 (equilibrio habitual).', 'Local model temperature at 0.7 (usual balance).'),
      },
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'code',
    name: b('Modo Code', 'Code mode'),
    summary: b(
      'El mejor defecto para un equipo de codigo: utilidad alta con friccion solo en lo peligroso. Sandbox equilibrado, guardian imponiendo, clasificador solo en efectos peligrosos y concurrencia suficiente para trabajar en paralelo.',
      'The best default for a coding team: high utility with friction only on dangerous effects. Balanced sandbox, guardian enforcing, classifier only on dangerous effects, and enough concurrency to work in parallel.',
    ),
    limits: b(
      'No concede permisos de peer ni abre la red: eso se decide en Permisos y en tylluan.toml. Defensa cableada: espejo y aislamiento cortan la sesion sospechosa en la puerta MCP/REST/guild, perimetro de tus agentes declarados y roles reclamables por REST ante un log de organo interno. Sin declarar agentes en el TOML, el equipo no tiene a quien repartir roles.',
      'It grants no peer permissions and opens no network: that is decided in Permissions and in tylluan.toml. Wired defense: mirror and isolation cut the suspicious session at the MCP/REST/guild gate, perimeter of your declared agents, roles claimable over REST on an internal-organ log. With no agents declared in the TOML, the team has nobody to split roles with.',
    ),
    edits: [
      E.modoMenorOff,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxBalanced,
      E.guardianEnforce,
      E.injectionGateDangerous,
      E.deterministicJudgeOn,
      E.exposeGuildToolsOff,
      E.publicDiagnosticsOff,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 6,
        plain: b('Hasta 6 herramientas a la vez.', 'Up to 6 tools at once.'),
      },
      ...defenseEdits({ engano: 'espejo', perimetro: 'mis-agentes', equipo: 'coordinarse', contencion: 'solo-aislar-sesion', despertar: 'solo-a-mi' }),
      {
        key: 'silva.reranker_enabled',
        value: true,
        plain: b(
          'Reordenador de memoria encendido: recall mas preciso (pide reinicio).',
          'Memory reranker on: more precise recall (needs restart).',
        ),
      },
      {
        key: 'inference.llama.temperature',
        value: 0.2,
        plain: b('Temperatura 0.2: respuestas de codigo mas estables.', 'Temperature 0.2: steadier code answers.'),
      },
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.defenseAdapters, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'computer',
    name: b('Uso de computadora', 'Computer use'),
    summary: b(
      'Prepara el terreno seguro para que un agente use la computadora: sandbox equilibrado sin red dentro, capacidades impuestas y guardian imponiendo. El interruptor de uso de computadora con alcance visible todavia no existe en esta base y se declara no entregado abajo.',
      'Prepares safe ground for an agent to use the computer: balanced sandbox with no network inside, capabilities enforced, guardian enforcing. The computer-use switch with visible scope does not exist in this base yet and is declared not delivered below.',
    ),
    limits: b(
      'Aplicar este preset NO enciende el uso de la computadora. Sin el bloque de kernel, no hay alcance que mostrar ni puerta que cerrar.',
      'Applying this preset does NOT turn on computer use. Without the kernel block, there is no scope to show and no gate to close.',
    ),
    edits: [
      E.modoMenorOff,
      E.capabilitiesEnforceOn,
      E.sandboxEnabled,
      E.sandboxBalanced,
      E.sandboxNetworkOff,
      E.guardianEnforce,
      E.intentFilterOn,
      ...defenseEdits({ engano: 'solo-avisar', perimetro: 'solo-esta-maquina', equipo: 'solo-avisar', contencion: 'solo-aislar-sesion', despertar: 'solo-a-mi' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.computerUse, UNAVAILABLE.defenseDeclared],
  },
  {
    id: 'home',
    name: b('Casa / familia', 'Home / family'),
    summary: b(
      'Para una casa: nada sale a la nube ni se anuncia en la red local sin decision del operador, y el uso normal fluye. Proteccion pasiva sin que la familia tenga que acordarse de proteger: la puerta corta la sesion sospechosa, la pantalla de incidentes esta en el panel y el aviso externo por webhook sale solo si lo enciendes en el TOML; el parser de router aun no esta (ver no-disponible).',
      'For a home: nothing leaves to the cloud or advertises on the local network without an operator decision, and normal use flows. Passive protection without the family having to remember to protect: the gate cuts the suspicious session; the router parser and external alert are not there yet (see not-available).',
    ),
    limits: b(
      'No sustituye al modo menor si hay menores usando agentes: ese anade la puerta dura. Defensa de casa: espejo y aislar-y-congelar cortan la sesion sospechosa, perimetro hasta el router solo si conectas y reportas eventos pasivos (hoy no observa tu red ni escanea, sin parser de router), roles por REST; ampliar el perimetro pide confirmacion.',
      'It does not replace minor mode if minors use agents: that adds the hard gate. Home defense: mirror and isolate-and-freeze cut the suspicious session, perimeter to the router only if you connect and report passive events (today it neither observes your network nor scans, no router parser), roles over REST; widening the perimeter needs confirmation.',
    ),
    edits: [
      E.modoMenorOff,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxBalanced,
      E.guardianEnforce,
      E.cloudChatOff,
      E.hfDownloadOff,
      E.tunnelOff,
      E.p2pOff,
      E.mdnsAdvertiseOff,
      E.publicDiagnosticsOff,
      E.fleetHidden,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 3,
        plain: b('Hasta 3 herramientas a la vez, suficiente en casa.', 'Up to 3 tools at once, enough at home.'),
      },
      ...defenseEdits({ engano: 'espejo', perimetro: 'mi-red-hasta-router', equipo: 'coordinarse', contencion: 'aislar-y-congelar', despertar: 'solo-a-mi' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.defenseAdapters, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'small-business',
    name: b('Pequena empresa', 'Small business'),
    summary: b(
      'Para una empresa pequena sin equipo de seguridad: bases cifradas, servidores externos por lista del operador, nada publico sin credencial y concurrencia de equipo.',
      'For a small business without a security team: encrypted databases, external servers by operator list, nothing public without credentials, team concurrency.',
    ),
    limits: b(
      'La lista de servidores externos hay que declararla por agente en tylluan.toml; encenderla vacia corta el acceso externo. Defensa como en casa (espejo y aislar-y-congelar en la puerta, hasta el router solo con eventos que reportes, roles por REST) y aviso en tu bandeja solo para ti: para persona de guardia hay que escribir persona_de_guardia en el TOML, el preset no inventa un nombre.',
      'The external server list must be declared per agent in tylluan.toml; turning it on empty cuts external access. Defense as at home (mirror and isolate-and-freeze at the gate, to the router only with events you report, roles over REST) and alert in your inbox for you only: an on-call person needs persona_de_guardia written in the TOML; the preset invents no name.',
    ),
    edits: [
      E.modoMenorOff,
      E.encryptAtRestOn,
      E.externalAclOn,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxBalanced,
      E.guardianEnforce,
      E.publicDiagnosticsOff,
      E.fleetHidden,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 6,
        plain: b('Hasta 6 herramientas a la vez para el equipo.', 'Up to 6 tools at once for the team.'),
      },
      ...defenseEdits({ engano: 'espejo', perimetro: 'mi-red-hasta-router', equipo: 'coordinarse', contencion: 'aislar-y-congelar', despertar: 'solo-a-mi' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.defenseAdapters, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'small-hospital',
    name: b('Hospital pequeno (humano al mando)', 'Small hospital (human in command)'),
    summary: b(
      'Para un centro pequeno donde el humano manda siempre: sandbox estricto, nube apagada, servidores externos por lista y nada visible entre agentes. Tylluan ayuda a los agentes del personal; no decide nada clinico.',
      'For a small centre where the human is always in command: strict sandbox, cloud off, external servers by list, nothing visible across agents. Tylluan helps staff agents; it decides nothing clinical.',
    ),
    limits: b(
      'Esto no es un dispositivo medico ni una certificacion. La responsabilidad clinica y legal sigue en las personas y en sus protocolos. Defensa sin espejo (no enganar sesiones en un entorno clinico), equipo solo-avisar y contencion nunca-sin-mi: el humano decide; Tylluan abre incidente y deja aviso en tu bandeja y en la pantalla de incidentes, no contiene sin ti, y el aviso externo por webhook solo sale si el operador lo enciende en el TOML.',
      'This is not a medical device or a certification. Clinical and legal responsibility stays with people and their protocols. Defense without mirror (no deceiving sessions in a clinical setting), warn-only team, containment never-without-me: the human decides; Tylluan opens an incident and leaves an alert in your inbox and the incident screen, it does not contain without you, and the external webhook alert only goes out if the operator turns it on in the TOML.',
    ),
    edits: [
      E.modoMenorOff,
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxEnabled,
      E.sandboxStrict,
      E.sandboxNetworkOff,
      E.externalAclOn,
      E.guardianEnforce,
      E.injectionGateDangerous,
      E.cloudChatOff,
      E.hfDownloadOff,
      E.tunnelOff,
      E.p2pOff,
      E.publicDiagnosticsOff,
      E.fleetHidden,
      E.encryptAtRestOn,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 3,
        plain: b('Hasta 3 herramientas a la vez: ritmo controlado.', 'Up to 3 tools at once: controlled pace.'),
      },
      ...defenseEdits({ engano: 'solo-avisar', perimetro: 'mis-agentes', equipo: 'solo-avisar', contencion: 'nunca-sin-mi', despertar: 'solo-a-mi' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.defenseAdapters, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'inference-farm',
    name: b('Granja de inferencia', 'Inference farm'),
    summary: b(
      'Para una maquina que sirve modelos a la casa o al equipo: mas concurrencia y trabajo de fondo, sin aflojar las puertas de seguridad.',
      'For a machine serving models to the home or team: more concurrency and background work, without loosening security gates.',
    ),
    limits: b(
      'Subir concurrencia gasta CPU/RAM: en hardware pequeno puede ir peor, no mejor. Los valores se pueden volver atras con el boton de vuelta. Defensa en la puerta: espejo y aislar-y-congelar cortan la sesion sospechosa; no cortan procesos ya en ejecucion ni sustituyen tu supervision de la granja.',
      'Raising concurrency spends CPU/RAM: on small hardware it can run worse, not better. Values can be rolled back with the rollback button. Defense at the gate: mirror and isolate-and-freeze cut the suspicious session; they do not cut already-running processes or replace your supervision of the farm.',
    ),
    edits: [
      E.modoMenorOff,
      E.capabilitiesEnforceOn,
      E.guardianEnforce,
      E.publicDiagnosticsOff,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 12,
        plain: b('Hasta 12 herramientas a la vez.', 'Up to 12 tools at once.'),
      },
      {
        key: 'memory.background_concurrency',
        value: 8,
        plain: b(
          'Trabajo de fondo de memoria x8 (pide reinicio).',
          'Memory background work x8 (needs restart).',
        ),
      },
      {
        key: 'memory.reindex_node_delay_ms',
        value: 50,
        plain: b('Reindexado mas rapido: pausa de 50 ms entre nodos.', 'Faster reindexing: 50 ms pause between nodes.'),
      },
      {
        key: 'low_memory_mode',
        value: false,
        plain: b('Modo de bajo consumo apagado: tiempos completos para las guilds.', 'Low-memory mode off: full guild timeouts.'),
      },
      ...defenseEdits({ engano: 'espejo', perimetro: 'mis-agentes', equipo: 'coordinarse', contencion: 'aislar-y-congelar', despertar: 'solo-a-mi' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.wakeChannel],
  },
  {
    id: 'office-team',
    name: b('Oficina / equipo', 'Office / team'),
    summary: b(
      'Para un equipo en oficinas distintas: flota visible para coordinarse, guardian imponiendo y concurrencia de equipo. Compartir entre instancias sigue siendo decision explicita del operador.',
      'For a team across offices: fleet visible to coordinate, guardian enforcing, team concurrency. Sharing across instances stays an explicit operator decision.',
    ),
    limits: b(
      'La flota visible muestra actividad entre agentes del mismo nodo; no comparte memoria entre oficinas por si sola. Defensa de circulo: espejo y aislamiento cortan la sesion sospechosa, roles por REST y marca de aviso al circulo; hoy no hay aviso automatico entre oficinas. Ampliar perimetro y despertar al circulo pide confirmacion.',
      'Fleet visibility shows activity across agents on the same node; it does not share memory across offices by itself. Circle defense: mirror and isolation cut the suspicious session, roles over REST, circle alert mark; today there is no automatic cross-office alert. Widening the perimeter and waking the circle needs confirmation.',
    ),
    edits: [
      E.modoMenorOff,
      {
        key: 'security.fleet_visible_to_agents',
        value: true,
        dangerous: true,
        plain: b(
          'Flota visible entre agentes para coordinarse. Riesgo: cada agente puede enumerar la actividad de los demas.',
          'Fleet visible across agents to coordinate. Risk: each agent can enumerate the others activity.',
        ),
      },
      E.intentFilterOn,
      E.capabilitiesEnforceOn,
      E.sandboxBalanced,
      E.guardianEnforce,
      E.publicDiagnosticsOff,
      {
        key: 'guilds.guild_max_concurrent_calls',
        value: 8,
        plain: b('Hasta 8 herramientas a la vez para el equipo.', 'Up to 8 tools at once for the team.'),
      },
      ...defenseEdits({ engano: 'espejo', perimetro: 'mi-circulo', equipo: 'coordinarse', contencion: 'solo-aislar-sesion', despertar: 'mi-circulo' }),
    ],
    unavailable: [UNAVAILABLE.defenseRemaining, UNAVAILABLE.defenseDeclared, UNAVAILABLE.defenseAdapters, UNAVAILABLE.wakeChannel],
  },
];

export function getConfigValue(config: Record<string, unknown> | null, key: string): ConfigValue | undefined {
  if (!config) return undefined;
  let cur: unknown = config;
  for (const part of key.split('.')) {
    if (cur === null || typeof cur !== 'object') return undefined;
    cur = (cur as Record<string, unknown>)[part];
  }
  if (typeof cur === 'boolean' || typeof cur === 'number' || typeof cur === 'string') return cur;
  return undefined;
}

function valuesEqual(a: ConfigValue | undefined, bValue: ConfigValue): boolean {
  if (a === undefined) return false;
  if (typeof a === 'number' && typeof bValue === 'number') return Math.abs(a - bValue) < 1e-9;
  return a === bValue;
}

/** Claves que el panel puede aplicar por su endpoint dirigido real. */
export const SANDBOX_PROFILE_KEY = 'security.sandbox.profile';

export function diffPreset(
  preset: OperatorPreset,
  config: Record<string, unknown> | null,
  schemaFields: SchemaFieldMeta[],
): PresetDiffLine[] {
  const schema = new Map(schemaFields.map((f) => [f.key, f]));
  const lines: PresetDiffLine[] = preset.edits.map((edit): PresetDiffLine => {
    const current = getConfigValue(config, edit.key);
    const field = schema.get(edit.key);
    const base: PresetDiffLine = {
      key: edit.key,
      plain: edit.plain,
      current,
      desired: edit.value,
      status: 'pending-operator',
      requiresRestart: Boolean(field?.requires_restart),
      dangerous: Boolean(edit.dangerous),
    };
    if (
      field?.options &&
      field.options.length > 0 &&
      typeof edit.value === 'string' &&
      !field.options.includes(edit.value)
    ) {
      // Valor fuera del enum real del esquema (p. ej. defense.engano =
      // "espejoo"): errata, error en llano con los valores validos. El
      // kernel tambien lo rechazaria al parsear; aqui no se finge pendiente.
      return {
        ...base,
        status: 'unknown-key',
        reason: b(
          `Valor no valido para ${edit.key}: "${edit.value}". Valores reales de esta version: ${field.options.join(' | ')}. Revisa la errata; no se aplica nada de esta linea.`,
          `Invalid value for ${edit.key}: "${edit.value}". Real values in this version: ${field.options.join(' | ')}. Check the typo; nothing from this line is applied.`,
        ),
      };
    }
    if (valuesEqual(current, edit.value)) {
      return { ...base, status: 'already' };
    }
    if (edit.key === SANDBOX_PROFILE_KEY) {
      return { ...base, status: 'applicable', via: 'sandbox-profile' };
    }
    if (field?.editable_via_api && !field.sensitive) {
      return { ...base, status: 'applicable', via: 'config-edit' };
    }
    if (current === undefined && !field) {
      // Ni en la config real ni en el esquema: errata o interruptor que esta
      // version no tiene. Error en llano, nunca aplicar a ciegas.
      return {
        ...base,
        status: 'unknown-key',
        reason: b(
          'Esta clave no existe en tu config ni en el esquema de esta version. Revisa la errata; no se aplica nada de esta linea.',
          'This key exists neither in your config nor in this version schema. Check the typo; nothing from this line is applied.',
        ),
      };
    }
    return {
      ...base,
      status: 'pending-operator',
      reason: b(
        'Interruptor real, pero la API no lo escribe (seguridad: solo el operador en tylluan.toml). Queda pendiente hasta aplicarlo ahi y reiniciar si lo pide.',
        'Real switch, but the API does not write it (security: operator only in tylluan.toml). It stays pending until applied there and restarted if required.',
      ),
    };
  });
  // Correccion J: perfil sandbox aplicado sin sandbox encendido no aisla
  // nada. La linea puede aplicarse (prepara el perfil), pero se declara
  // ineficaz hasta que security.sandbox.enabled este en true de verdad.
  const enabledLine = lines.find((l) => l.key === 'security.sandbox.enabled');
  const sandboxOn = getConfigValue(config, 'security.sandbox.enabled') === true;
  if (!sandboxOn && enabledLine && enabledLine.status !== 'already') {
    for (const line of lines) {
      if (line.key === SANDBOX_PROFILE_KEY && line.status === 'applicable') {
        line.reason = b(
          'Ojo: aplicar el perfil sin sandbox encendido no aisla nada todavia. El aislamiento llega cuando security.sandbox.enabled este aplicado en tylluan.toml y reinicies.',
          'Careful: applying the profile with the sandbox off isolates nothing yet. Isolation arrives when security.sandbox.enabled is applied in tylluan.toml and you restart.',
        );
      }
    }
  }
  return lines;
}

/** Ediciones aplicables ahora desde el panel (config-edit). */
export function applicableEdits(diff: PresetDiffLine[]): Array<{ key: string; value: ConfigValue }> {
  return diff
    .filter((l) => l.status === 'applicable' && l.via === 'config-edit')
    .map((l) => ({ key: l.key, value: l.desired }));
}

/**
 * Vuelta atras: inverse exacto de lo que se aplico. Solo lineas con valor
 * anterior conocido; una linea sin anterior no se inventa.
 */
export function rollbackEdits(applied: PresetDiffLine[]): Array<{ key: string; value: ConfigValue }> {
  return applied
    .filter((l) => l.via === 'config-edit' && l.current !== undefined)
    .map((l) => ({ key: l.key, value: l.current as ConfigValue }));
}

export function rollbackSandboxProfile(applied: PresetDiffLine[]): string | null {
  const line = applied.find((l) => l.via === 'sandbox-profile');
  return line && typeof line.current === 'string' ? line.current : null;
}

export interface ApplyOutcome {
  applied: number;
  pending: number;
  unknown: number;
  already: number;
  /** true si queda algo pendiente/desconocido: el modo NO queda completo. */
  partial: boolean;
  message: Bilingual;
}

/**
 * Correccion J: exito parcial declarado con conteos. Aplicar lo aplicable
 * nunca se vende como modo completo si quedan lineas pendientes de tu mano
 * o claves desconocidas sin aplicar (que ya no bloquean lo seguro).
 */
export function applyOutcome(diff: PresetDiffLine[], applied: PresetDiffLine[]): ApplyOutcome {
  const pending = diff.filter((l) => l.status === 'pending-operator').length;
  const unknown = diff.filter((l) => l.status === 'unknown-key').length;
  const already = diff.filter((l) => l.status === 'already').length;
  const partial = pending > 0 || unknown > 0;
  const profileIneffective = applied.some(
    (l) => l.key === SANDBOX_PROFILE_KEY && l.reason !== undefined,
  );
  const es = partial
    ? `Aplicacion parcial: ${applied.length} aplicado(s) desde el panel, ${pending} pendiente(s) de tu mano en tylluan.toml, ${unknown} clave(s) desconocida(s) sin aplicar, ${already} ya estaba(n) asi. El modo NO queda completo hasta resolver lo pendiente.${profileIneffective ? ' El perfil sandbox aplicado no aisla hasta encender el sandbox en el TOML y reiniciar.' : ''}`
    : `Aplicado desde el panel: ${applied.length} cambio(s), ${already} ya estaba(n) asi, nada pendiente ni desconocido.${profileIneffective ? ' El perfil sandbox aplicado no aisla hasta encender el sandbox en el TOML y reiniciar.' : ''}`;
  const en = partial
    ? `Partial application: ${applied.length} applied from the panel, ${pending} pending for your hand in tylluan.toml, ${unknown} unknown key(s) not applied, ${already} already so. The mode is NOT complete until the pending part is resolved.${profileIneffective ? ' The applied sandbox profile isolates nothing until the sandbox is turned on in the TOML and you restart.' : ''}`
    : `Applied from the panel: ${applied.length} change(s), ${already} already so, nothing pending or unknown.${profileIneffective ? ' The applied sandbox profile isolates nothing until the sandbox is turned on in the TOML and you restart.' : ''}`;
  return { applied: applied.length, pending, unknown, already, partial, message: b(es, en) };
}

/** Lineas aplicadas sin valor anterior conocido: no se pueden revertir. */
export function nonReversibleLines(applied: PresetDiffLine[]): PresetDiffLine[] {
  return applied.filter((l) => l.current === undefined);
}

// --- Vuelta atras persistente en este navegador (correccion J) ---
// Sobrevive a recargar y a cambiar de preset. Es local al navegador del
// operador (no viaja al kernel): si cambias de navegador, no esta. Solo se
// guardan clave/valor anterior/deseado/via, nunca secretos.
export const ROLLBACK_STORAGE_KEY = 'tylluan-operator-modes-rollback-v1';

export interface StoredRollback {
  presetId: string;
  at: string;
  lines: PresetDiffLine[];
}

export function serializeRollback(presetId: string, lines: PresetDiffLine[]): string {
  return JSON.stringify({ presetId, at: new Date().toISOString(), lines });
}

export function parseRollback(raw: string | null): StoredRollback | null {
  if (!raw) return null;
  try {
    const data = JSON.parse(raw) as Partial<StoredRollback>;
    if (typeof data.presetId !== 'string' || !Array.isArray(data.lines)) return null;
    const lines = data.lines.filter(
      (l): l is PresetDiffLine =>
        Boolean(l) &&
        typeof (l as PresetDiffLine).key === 'string' &&
        ((l as PresetDiffLine).via === 'config-edit' ||
          (l as PresetDiffLine).via === 'sandbox-profile'),
    );
    if (lines.length === 0) return null;
    return { presetId: data.presetId, at: typeof data.at === 'string' ? data.at : '', lines };
  } catch {
    return null;
  }
}

/** Fragmento TOML exacto para las lineas pendientes del operador. */
export function pendingTomlSnippet(diff: PresetDiffLine[]): string {
  const pending = diff.filter((l) => l.status === 'pending-operator');
  if (pending.length === 0) return '';
  const bySection = new Map<string, string[]>();
  for (const line of pending) {
    const parts = line.key.split('.');
    const leaf = parts[parts.length - 1];
    const section = parts.slice(0, -1).join('.');
    const rendered =
      typeof line.desired === 'string' ? `"${line.desired}"` : String(line.desired);
    const rows = bySection.get(section) ?? [];
    rows.push(`${leaf} = ${rendered}`);
    bySection.set(section, rows);
  }
  const out: string[] = [];
  for (const [section, rows] of bySection) {
    if (section) out.push(`[${section}]`);
    out.push(...rows);
    out.push('');
  }
  return out.join('\n').trimEnd();
}

/**
 * Errores de validacion del servidor en lenguaje llano. La config es
 * estricta: una errata no se ignora, se nombra.
 */
export function plainConfigError(raw: string, lang: Lang): string {
  const lower = raw.toLowerCase();
  if (lower.includes('unknown field') || lower.includes('clave desconocida') || lower.includes('unknown key')) {
    return lang === 'es'
      ? `Errata en la configuración: hay una clave que esta version no conoce y no se ha aplicado nada. Detalle: ${raw}`
      : `Configuration typo: there is a key this version does not know and nothing was applied. Detail: ${raw}`;
  }
  if (lower.includes('sensible') || lower.includes('sensitive') || lower.includes('no editable')) {
    return lang === 'es'
      ? `Ese interruptor es de seguridad y solo lo cambia el operador en tylluan.toml. Detalle: ${raw}`
      : `That switch is a security switch and only the operator changes it in tylluan.toml. Detail: ${raw}`;
  }
  if (lower.includes('etag')) {
    return lang === 'es'
      ? 'La configuración cambió desde que la leíste. Vuelve a cargar y repite: no se ha escrito nada a ciegas.'
      : 'The configuration changed since you read it. Reload and retry: nothing was written blind.';
  }
  return raw;
}

// --- Modo menor: clasificacion de herramientas a nivel config/API ---
// Espejo de la regla que el kernel impone con security.modo_menor
// (security::minor_mode + decide_with_minor): peligroso/desconocido ->
// sandbox estricto real o aprobacion del operador; seguro -> fluye.

export type MinorToolVerdict = 'fluid' | 'approval-or-sandbox';

const DANGEROUS_TOOL_HINTS = [
  'bash', 'shell', 'exec', 'filesystem.delete', 'file.delete', 'delete', 'remove',
  'payment', 'purchase', 'buy', 'checkout', 'computer', 'desktop', 'browser.click',
  'network', 'http.post', 'egress', 'send_email', 'git.push', 'docker', 'process.kill',
];

const SAFE_TOOL_HINTS = [
  'draw', 'image.generate', 'paint', 'story', 'remember', 'recall', 'search',
  'summarize', 'translate', 'quiz', 'music', 'read',
];

export function minorToolVerdict(tool: string): { verdict: MinorToolVerdict; plain: Bilingual } {
  const name = tool.toLowerCase();
  if (DANGEROUS_TOOL_HINTS.some((h) => name.includes(h))) {
    return {
      verdict: 'approval-or-sandbox',
      plain: b(
        'Herramienta peligrosa o irreversible en modo menor: sandbox estricto de Tylluan o aprobacion del operador antes de ejecutar.',
        'Dangerous or irreversible tool in minor mode: Tylluan strict sandbox or operator approval before running.',
      ),
    };
  }
  if (SAFE_TOOL_HINTS.some((h) => name.includes(h))) {
    return {
      verdict: 'fluid',
      plain: b(
        'Uso seguro en modo menor: fluye sin friccion ni vigilancia.',
        'Safe use in minor mode: flows without friction or watching.',
      ),
    };
  }
  return {
    verdict: 'approval-or-sandbox',
    plain: b(
      'Herramienta no clasificada en modo menor: por defecto, aprobacion del operador. Lo desconocido no pasa en silencio.',
      'Unclassified tool in minor mode: operator approval by default. The unknown does not pass silently.',
    ),
  };
}

export const MINOR_AGENT_NOTICE: Bilingual = b(
  'Aviso del operador: en este nodo se trabaja con menores (modo menor). Lo seguro fluye; lo peligroso o irreversible va a sandbox estricto o a aprobacion del operador. No vigiles ni moralices al menor: para el peligro y avisa al operador.',
  'Operator notice: this node works with minors (minor mode). Safe things flow; dangerous or irreversible actions go to the strict sandbox or operator approval. Do not watch or moralise the minor: stop the danger and tell the operator.',
);
