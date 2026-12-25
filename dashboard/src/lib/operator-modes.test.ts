import { describe, expect, it } from 'vitest';
import {
  MINOR_AGENT_NOTICE,
  OPERATOR_PRESETS,
  applicableEdits,
  applyOutcome,
  diffPreset,
  minorToolVerdict,
  pendingTomlSnippet,
  parseRollback,
  plainConfigError,
  rollbackEdits,
  rollbackSandboxProfile,
  serializeRollback,
  type OperatorPreset,
  type SchemaFieldMeta,
} from './operator-modes';

// Config realista tal como la devuelve GET /api/v1/config (TylluanConfig).
const CONFIG: Record<string, unknown> = {
  low_memory_mode: false,
  nexus: { allow_hf_download: false, expose_guild_tools: false },
  security: {
    intent_filter: true,
    capabilities_enforce: true,
    sandbox: { enabled: false, profile: 'balanced', network: true },
    external_acl: { enabled: false },
    guardian_cedar: { mode: 'enforce' },
    injection_classifier_mode: 'off',
    deterministic_judge_fallback: true,
    fleet_visible_to_agents: false,
    public_diagnostics: false,
    allow_a2a_agents_on_local_network: false,
    encrypt_at_rest: true,
    modo_menor: false,
  },
  inference: {
    points: { chat: { cloud_enabled: false } },
    llama: { temperature: 0.7 },
  },
  p2p: { enabled: false },
  tunnel: { enabled: false },
  mdns: { advertise: false, discover: false },
  guilds: { guild_max_concurrent_calls: 3 },
  memory: { background_concurrency: 2, reindex_node_delay_ms: 200 },
  silva: { reranker_enabled: true },
  // [defense] tal como lo serializa TylluanConfig (defectos prudentes).
  defense: {
    engano: 'solo-avisar',
    perimetro: 'solo-esta-maquina',
    equipo: 'solo-avisar',
    contencion_automatica: 'solo-aislar-sesion',
    a_quien_despertar: 'solo-a-mi',
  },
};

// Esquema tal como lo declara config_safe.rs: solo rendimiento editable por
// API; seguridad sensible/solo lectura.
const SCHEMA: SchemaFieldMeta[] = [
  { key: 'low_memory_mode', editable_via_api: true, sensitive: false },
  { key: 'guilds.guild_max_concurrent_calls', editable_via_api: true, sensitive: false, requires_restart: true },
  { key: 'inference.llama.temperature', editable_via_api: true, sensitive: false },
  { key: 'silva.reranker_enabled', editable_via_api: true, sensitive: false, requires_restart: true },
  { key: 'memory.background_concurrency', editable_via_api: true, sensitive: false, requires_restart: true },
  { key: 'memory.reindex_node_delay_ms', editable_via_api: true, sensitive: false },
  { key: 'security.intent_filter', editable_via_api: false, sensitive: true },
  { key: 'security.modo_menor', editable_via_api: false, sensitive: true },
  { key: 'security.capabilities_enforce', editable_via_api: false, sensitive: true },
  { key: 'security.external_acl.enabled', editable_via_api: false, sensitive: true },
  { key: 'inference.points.chat.cloud_enabled', editable_via_api: false, sensitive: true },
  { key: 'nexus.allow_hf_download', editable_via_api: false, sensitive: true },
  { key: 'nexus.expose_guild_tools', editable_via_api: false, sensitive: true },
  { key: 'p2p.enabled', editable_via_api: false, sensitive: true },
  { key: 'tunnel.enabled', editable_via_api: false, sensitive: true },
  { key: 'mdns.advertise', editable_via_api: false, sensitive: true },
  { key: 'mdns.discover', editable_via_api: false, sensitive: true },
  // [defense] expuesto en el esquema como sensible solo-TOML, con opciones.
  { key: 'defense.engano', editable_via_api: false, sensitive: true, requires_restart: true, options: ['apagado', 'solo-avisar', 'espejo'] },
  { key: 'defense.perimetro', editable_via_api: false, sensitive: true, requires_restart: true, options: ['solo-esta-maquina', 'mis-agentes', 'mi-red-hasta-router', 'mi-circulo'] },
  { key: 'defense.equipo', editable_via_api: false, sensitive: true, requires_restart: true, options: ['apagado', 'solo-avisar', 'coordinarse'] },
  { key: 'defense.contencion_automatica', editable_via_api: false, sensitive: true, requires_restart: true, options: ['nunca-sin-mi', 'solo-aislar-sesion', 'aislar-y-congelar'] },
  { key: 'defense.a_quien_despertar', editable_via_api: false, sensitive: true, requires_restart: true, options: ['solo-a-mi', 'mi-circulo', 'persona-de-guardia'] },
];

const preset = (id: string): OperatorPreset => {
  const p = OPERATOR_PRESETS.find((x) => x.id === id);
  if (!p) throw new Error(`preset ${id} no existe`);
  return p;
};

describe('presets del operador: diff honesto contra config/API real', () => {
  it('modo menor: sandbox estricto aplicable por su endpoint, seguridad pendiente, nada fingido', () => {
    const diff = diffPreset(preset('minor'), CONFIG, SCHEMA);
    const byKey = new Map(diff.map((l) => [l.key, l]));

    // Ya seguro por defecto: se dice, no se reaplica.
    expect(byKey.get('security.intent_filter')?.status).toBe('already');
    expect(byKey.get('inference.points.chat.cloud_enabled')?.status).toBe('already');

    // Perfil sandbox: endpoint dirigido real del operador.
    const profile = byKey.get('security.sandbox.profile');
    expect(profile?.status).toBe('applicable');
    expect(profile?.via).toBe('sandbox-profile');
    expect(profile?.current).toBe('balanced');
    expect(profile?.desired).toBe('strict');

    // Modo menor en kernel: pendiente de la mano del operador, nunca fingido.
    expect(byKey.get('security.modo_menor')?.status).toBe('pending-operator');
    expect(byKey.get('security.modo_menor')?.desired).toBe(true);
    expect(pendingTomlSnippet(diff)).toContain('modo_menor = true');
    // Dev apaga el modo menor solo como decision peligrosa confirmada.
    const devDiff = diffPreset(preset('dev'), CONFIG, SCHEMA);
    const devMinor = devDiff.find((l) => l.key === 'security.modo_menor');
    expect(devMinor?.desired).toBe(false);
    expect(devMinor?.dangerous).toBe(true);
    expect(devMinor?.status).toBe('already');

    // Interruptores de seguridad que la API no escribe: pendientes, con TOML.
    expect(byKey.get('security.external_acl.enabled')?.status).toBe('pending-operator');
    expect(byKey.get('security.sandbox.enabled')?.status).toBe('pending-operator');
    expect(byKey.get('security.sandbox.network')?.status).toBe('pending-operator');

    // Editable por API de verdad.
    expect(applicableEdits(diff)).toContainEqual({ key: 'guilds.guild_max_concurrent_calls', value: 2 });

    const snippet = pendingTomlSnippet(diff);
    expect(snippet).toContain('[security.external_acl]');
    expect(snippet).toContain('enabled = true');
    expect(snippet).toContain('[security.sandbox]');
    expect(snippet).toContain('network = false');
    // Lo ya aplicado/ya asi no se cuela en el fragmento pendiente.
    expect(snippet).not.toContain('intent_filter');
  });

  it('vuelta atras: inverse exacto de lo aplicado, sin inventar anteriores', () => {
    const diff = diffPreset(preset('code'), CONFIG, SCHEMA);
    const applied = diff.filter((l) => l.status === 'applicable');
    expect(rollbackEdits(applied)).toContainEqual({ key: 'guilds.guild_max_concurrent_calls', value: 3 });
    expect(rollbackEdits(applied)).toContainEqual({ key: 'inference.llama.temperature', value: 0.7 });
    // Code pide balanced y ya es balanced: no hay perfil que revertir.
    expect(rollbackSandboxProfile(applied)).toBeNull();

    const minorApplied = diffPreset(preset('minor'), CONFIG, SCHEMA).filter((l) => l.status === 'applicable');
    expect(rollbackSandboxProfile(minorApplied)).toBe('balanced');
  });

  it('errata estricta: clave desconocida = error en llano, no aplicacion a ciegas', () => {
    const typo: OperatorPreset = {
      id: 'typo',
      name: { es: 'x', en: 'x' },
      summary: { es: 'x', en: 'x' },
      limits: { es: 'x', en: 'x' },
      edits: [
        {
          key: 'security.intent_filterr',
          value: true,
          plain: { es: 'errata', en: 'typo' },
        },
      ],
      unavailable: [],
    };
    const diff = diffPreset(typo, CONFIG, SCHEMA);
    expect(diff[0].status).toBe('unknown-key');
    expect(diff[0].reason?.es).toContain('no existe');
    expect(applicableEdits(diff)).toEqual([]);
    expect(plainConfigError('unknown field `intent_filterr`', 'es')).toContain('Errata');
    expect(plainConfigError('campo sensible: security.intent_filter', 'en')).toContain('tylluan.toml');
    expect(plainConfigError('etag_mismatch', 'es')).toContain('cambió desde que la leíste');
  });

  it('dev marca lo que afloja como peligroso; code no afloja nada', () => {
    const dev = diffPreset(preset('dev'), CONFIG, SCHEMA);
    const dangerous = dev.filter((l) => l.dangerous && l.status !== 'already');
    expect(dangerous.map((l) => l.key)).toEqual(
      expect.arrayContaining([
        'security.guardian_cedar.mode',
        'security.injection_classifier_mode',
        'security.fleet_visible_to_agents',
        'defense.contencion_automatica',
      ]),
    );
    const code = diffPreset(preset('code'), CONFIG, SCHEMA);
    // Oleada 5-C: code apaga el modo menor (peligroso si estaba
    // encendido); con el fixture apagado ya esta 'already' y no
    // pide confirmacion. Nada mas afloja.
    expect(code.filter((l) => l.dangerous && l.status !== 'already')).toEqual([]);
    expect(code.find((l) => l.key === 'security.modo_menor')?.status).toBe('already');
  });

  it('controles que no existen se declaran no entregados con resolucion, no como interruptores', () => {
    const computer = preset('computer');
    expect(computer.unavailable.map((u) => u.id)).toContain('computer-use-scope');
    expect(computer.limits.es).toContain('NO enciende el uso de la computadora');
    // Ningun preset finge claves de computadora; la defensa si es real
    // (claves defense.* del kernel, ver test de cableado abajo).
    for (const p of OPERATOR_PRESETS) {
      for (const e of p.edits) {
        expect(e.key).not.toMatch(/computer|mirage|incident/);
      }
      for (const u of p.unavailable) {
        expect(u.plain.es).toContain('no disponible');
        expect(u.resolution.es.length).toBeGreaterThan(20);
      }
    }
    // Oleada 5-C: el aviso automatico a agentes ya existe en el kernel
    // (initialize/bootstrap), no se declara no entregado.
    expect(preset('minor').unavailable.map((u) => u.id)).not.toContain('minor-notice-auto');
    // Shell/espejismo/incidente ya existen en el kernel: lo no entregado es
    // el alta declarada desde el panel, adaptadores IDE/router y el canal
    // externo de aviso.
    expect(preset('home').unavailable.map((u) => u.id)).toEqual(
      expect.arrayContaining([
        'defense-declared-roster',
        'defense-ide-router-adapters',
        'defense-wake-channel',
      ]),
    );
    for (const p of OPERATOR_PRESETS) {
      expect(p.unavailable.map((u) => u.id)).not.toContain('protective-shell');
      expect(p.unavailable.map((u) => u.id)).not.toContain('mirage-decoy');
      expect(p.unavailable.map((u) => u.id)).not.toContain('incident-mode');
    }
  });

  it('todos los presets pedidos existen con textos ES/EN en llano', () => {
    expect(OPERATOR_PRESETS.map((p) => p.id)).toEqual([
      'minor', 'dev', 'code', 'computer', 'home', 'small-business',
      'small-hospital', 'inference-farm', 'office-team',
    ]);
    for (const p of OPERATOR_PRESETS) {
      expect(p.name.es.length).toBeGreaterThan(2);
      expect(p.name.en.length).toBeGreaterThan(2);
      expect(p.summary.es.length).toBeGreaterThan(40);
      expect(p.summary.en.length).toBeGreaterThan(40);
      expect(p.limits.es.length).toBeGreaterThan(20);
      for (const e of p.edits) {
        expect(e.plain.es.length).toBeGreaterThan(10);
        expect(e.plain.en.length).toBeGreaterThan(10);
      }
    }
    // Hospital: humano al mando, no medico.
    expect(preset('small-hospital').limits.es).toContain('no es un dispositivo medico');
  });
});

describe('cableado panel-defensa: interruptores [defense] reales en cada preset', () => {
  const DEFENSE = [
    'defense.engano',
    'defense.perimetro',
    'defense.equipo',
    'defense.contencion_automatica',
    'defense.a_quien_despertar',
  ];

  it('cada preset trae los 5 interruptores con valores del enum real', () => {
    const options = new Map(SCHEMA.filter((f) => f.options).map((f) => [f.key, f.options]));
    for (const p of OPERATOR_PRESETS) {
      const keys = p.edits.filter((e) => e.key.startsWith('defense.')).map((e) => e.key);
      expect(keys, p.id).toEqual(DEFENSE);
      for (const e of p.edits.filter((x) => x.key.startsWith('defense.'))) {
        expect(options.get(e.key), `${p.id} ${e.key}`).toContain(e.value);
        expect(e.plain.es.length).toBeGreaterThan(30);
        expect(e.plain.en.length).toBeGreaterThan(30);
      }
    }
  });

  it('valores prudentes por modo: menor/hospital sin espejo, casa/empresa con espejo y router, oficina circulo', () => {
    const val = (id: string, key: string) =>
      preset(id).edits.find((e) => e.key === key)?.value;
    // Menor: defectos prudentes, sin laberinto.
    expect(val('minor', 'defense.engano')).toBe('solo-avisar');
    expect(val('minor', 'defense.perimetro')).toBe('solo-esta-maquina');
    expect(val('minor', 'defense.contencion_automatica')).toBe('solo-aislar-sesion');
    expect(val('minor', 'defense.a_quien_despertar')).toBe('solo-a-mi');
    // Hospital: humano al mando, sin espejo ni contencion automatica.
    expect(val('small-hospital', 'defense.engano')).toBe('solo-avisar');
    expect(val('small-hospital', 'defense.equipo')).toBe('solo-avisar');
    expect(val('small-hospital', 'defense.contencion_automatica')).toBe('nunca-sin-mi');
    // Casa y empresa: espejo + hasta el router + equipo + aislar-y-congelar.
    for (const id of ['home', 'small-business']) {
      expect(val(id, 'defense.engano')).toBe('espejo');
      expect(val(id, 'defense.perimetro')).toBe('mi-red-hasta-router');
      expect(val(id, 'defense.equipo')).toBe('coordinarse');
      expect(val(id, 'defense.contencion_automatica')).toBe('aislar-y-congelar');
    }
    // Code e inferencia: espejo con agentes declarados, sin abrir la red.
    for (const id of ['code', 'inference-farm']) {
      expect(val(id, 'defense.engano')).toBe('espejo');
      expect(val(id, 'defense.perimetro')).toBe('mis-agentes');
      expect(val(id, 'defense.equipo')).toBe('coordinarse');
    }
    // Oficina: circulo declarado y aviso al circulo.
    expect(val('office-team', 'defense.perimetro')).toBe('mi-circulo');
    expect(val('office-team', 'defense.a_quien_despertar')).toBe('mi-circulo');
    // Ningun preset inventa persona de guardia (exige nombre en el TOML).
    for (const p of OPERATOR_PRESETS) {
      expect(val(p.id, 'defense.a_quien_despertar')).not.toBe('persona-de-guardia');
    }
  });

  it('diff: defensa ya-asi en menor, pendiente-TOML exacto en casa, nunca aplicable por API', () => {
    const minor = diffPreset(preset('minor'), CONFIG, SCHEMA);
    for (const l of minor.filter((x) => x.key.startsWith('defense.'))) {
      expect(l.status, l.key).toBe('already');
    }
    const home = diffPreset(preset('home'), CONFIG, SCHEMA);
    const defense = home.filter((x) => x.key.startsWith('defense.'));
    // a_quien_despertar ya es solo-a-mi; el resto pendiente de tu mano.
    expect(defense.find((l) => l.key === 'defense.a_quien_despertar')?.status).toBe('already');
    for (const l of defense.filter((x) => x.key !== 'defense.a_quien_despertar')) {
      expect(l.status, l.key).toBe('pending-operator');
      expect(l.requiresRestart, l.key).toBe(true);
      expect(l.reason?.es).toContain('tylluan.toml');
    }
    // Ampliar el perimetro a la red pide confirmacion (dangerous).
    expect(defense.find((l) => l.key === 'defense.perimetro')?.dangerous).toBe(true);
    // Nada de defensa se cuela en lo aplicable desde el panel.
    expect(applicableEdits(home).some((e) => e.key.startsWith('defense.'))).toBe(false);
    const snippet = pendingTomlSnippet(home);
    expect(snippet).toContain('[defense]');
    expect(snippet).toContain('engano = "espejo"');
    expect(snippet).toContain('perimetro = "mi-red-hasta-router"');
    expect(snippet).toContain('equipo = "coordinarse"');
    expect(snippet).toContain('contencion_automatica = "aislar-y-congelar"');
    expect(snippet).not.toContain('a_quien_despertar');
  });

  it('errata de valor defense segun esquema real: error en llano con valores validos', () => {
    const typo: OperatorPreset = {
      id: 'typo-defense',
      name: { es: 'x', en: 'x' },
      summary: { es: 'x', en: 'x' },
      limits: { es: 'x', en: 'x' },
      edits: [{ key: 'defense.engano', value: 'espejoo', plain: { es: 'errata', en: 'typo' } }],
      unavailable: [],
    };
    const diff = diffPreset(typo, CONFIG, SCHEMA);
    expect(diff[0].status).toBe('unknown-key');
    expect(diff[0].reason?.es).toContain('espejoo');
    expect(diff[0].reason?.es).toContain('solo-avisar');
    expect(applicableEdits(diff)).toEqual([]);
    expect(pendingTomlSnippet(diff)).toBe('');
  });

  it('kernel sin defensa en config ni esquema: error honesto, no pendiente fingido', () => {
    const { defense: _omit, ...sinDefensa } = CONFIG;
    const schemaSin = SCHEMA.filter((f) => !f.key.startsWith('defense.'));
    const diff = diffPreset(preset('home'), sinDefensa, schemaSin);
    for (const l of diff.filter((x) => x.key.startsWith('defense.'))) {
      expect(l.status, l.key).toBe('unknown-key');
    }
  });
});

describe('modo menor a nivel config/API disponible', () => {
  it('dibujo seguro fluye; herramienta peligrosa va a sandbox/aprobacion; lo desconocido no pasa', () => {
    expect(minorToolVerdict('image.generate').verdict).toBe('fluid');
    expect(minorToolVerdict('draw.picture').verdict).toBe('fluid');
    expect(minorToolVerdict('bash.execute').verdict).toBe('approval-or-sandbox');
    expect(minorToolVerdict('filesystem.delete').verdict).toBe('approval-or-sandbox');
    expect(minorToolVerdict('payment.checkout').verdict).toBe('approval-or-sandbox');
    expect(minorToolVerdict('computer.control').verdict).toBe('approval-or-sandbox');
    expect(minorToolVerdict('herramienta.rara').verdict).toBe('approval-or-sandbox');
    expect(minorToolVerdict('bash.execute').plain.es).toContain('sandbox estricto');
  });

  it('aviso a agentes: texto listo para Coloquio, sin vigilar ni moralizar', () => {
    expect(MINOR_AGENT_NOTICE.es).toContain('se trabaja con menores');
    expect(MINOR_AGENT_NOTICE.es).toContain('No vigiles ni moralices');
    expect(MINOR_AGENT_NOTICE.en).toContain('works with minors');
  });
});

describe('union H+J: relato honesto post-H, parcial declarado, vuelta atras persistente', () => {
  it('cada preset declara los huecos reales y declara entregados webhook y pantalla', () => {
    for (const p of OPERATOR_PRESETS) {
      expect(p.unavailable.map((u) => u.id), p.id).toContain('defense-remaining');
      const texto = [
        p.summary.es, p.limits.es,
        ...p.edits.map((e) => e.plain.es),
      ].join(' ');
      // Post-H la puerta SI corta; oleada 5-D entrego webhook y
      // pantalla: ninguno los declara no entregados, y lo no
      // entregado (router, movil directo) no se vende.
      expect(texto, p.id).not.toContain('no corta sesiones reales');
      expect(texto, p.id).not.toContain('es registro, no contencion');
      expect(texto, p.id).not.toContain('parser de router ya');
      expect(texto, p.id).not.toContain('te avisa al movil');
    }
    const gaps = preset('home').unavailable.find((u) => u.id === 'defense-remaining');
    expect(gaps?.plain.es).toContain('parser de logs de router');
    expect(gaps?.plain.es).not.toContain('no hay pantalla de incidentes');
    expect(gaps?.plain.es).toContain('pantalla de incidentes en el panel');
    expect(gaps?.plain.es).toContain('aviso externo por webhook firmado');
    expect(gaps?.plain.es).toContain('procesos ya en ejecucion');
    const wake = preset('home').unavailable.find((x) => x.id === 'defense-wake-channel');
    expect(wake?.plain.es).toContain('el canal webhook ya esta entregado');
    expect(wake?.plain.es).toContain('no disponible): llamada o movil directo');
    expect(gaps?.plain.es).toContain('cortan la sesion-credencial sospechosa');
  });

  it('exito parcial declarado con conteos; perfil sin sandbox no aisla', () => {
    const diff = diffPreset(preset('minor'), CONFIG, SCHEMA);
    const applied = diff.filter((l) => l.status === 'applicable');
    const outcome = applyOutcome(diff, applied);
    expect(outcome.partial).toBe(true);
    expect(outcome.pending).toBeGreaterThan(0);
    expect(outcome.message.es).toContain('Aplicacion parcial');
    expect(outcome.message.es).toContain('NO queda completo');
    // Perfil strict aplicable pero sandbox.enabled pendiente: ineficaz declarado.
    const profile = diff.find((l) => l.key === 'security.sandbox.profile');
    expect(profile?.reason?.es).toContain('no aisla nada todavia');
    expect(outcome.message.es).toContain('no aisla hasta encender el sandbox');
  });

  it('vuelta atras serializable y parseo defensivo', () => {
    const applied = diffPreset(preset('minor'), CONFIG, SCHEMA)
      .filter((l) => l.status === 'applicable');
    const stored = parseRollback(serializeRollback('minor', applied));
    expect(stored?.presetId).toBe('minor');
    expect(stored?.lines.map((l) => l.key)).toEqual(applied.map((l) => l.key));
    expect(rollbackEdits(stored?.lines ?? [])).toContainEqual(
      { key: 'guilds.guild_max_concurrent_calls', value: 3 },
    );
    expect(parseRollback(null)).toBeNull();
    expect(parseRollback('no-json')).toBeNull();
    expect(parseRollback('{"presetId":1,"lines":[]}')).toBeNull();
  });
});
