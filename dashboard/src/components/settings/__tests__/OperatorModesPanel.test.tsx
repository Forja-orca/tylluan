import React from 'react';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { OperatorModesPanel } from '../OperatorModesPanel';
import type { NexusBridge } from '../../../lib/nexus-bridge';

const CONFIG = {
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
    // Oleada 5-C: modo menor en el kernel, apagado por defecto y solo-TOML.
    modo_menor: false,
  },
  inference: { points: { chat: { cloud_enabled: false } }, llama: { temperature: 0.7 } },
  p2p: { enabled: false },
  tunnel: { enabled: false },
  mdns: { advertise: false, discover: false },
  guilds: { guild_max_concurrent_calls: 3 },
  memory: { background_concurrency: 2, reindex_node_delay_ms: 200 },
  silva: { reranker_enabled: true },
  defense: {
    engano: 'solo-avisar',
    perimetro: 'solo-esta-maquina',
    equipo: 'solo-avisar',
    contencion_automatica: 'solo-aislar-sesion',
    a_quien_despertar: 'solo-a-mi',
  },
};

const SCHEMA = {
  fields: [
    { key: 'low_memory_mode', editable_via_api: true, sensitive: false },
    { key: 'guilds.guild_max_concurrent_calls', editable_via_api: true, sensitive: false, requires_restart: true },
    { key: 'inference.llama.temperature', editable_via_api: true, sensitive: false },
    { key: 'silva.reranker_enabled', editable_via_api: true, sensitive: false, requires_restart: true },
    { key: 'memory.background_concurrency', editable_via_api: true, sensitive: false, requires_restart: true },
    { key: 'memory.reindex_node_delay_ms', editable_via_api: true, sensitive: false },
    { key: 'security.intent_filter', editable_via_api: false, sensitive: true },
    { key: 'security.modo_menor', editable_via_api: false, sensitive: true },
    { key: 'security.external_acl.enabled', editable_via_api: false, sensitive: true },
    { key: 'defense.engano', editable_via_api: false, sensitive: true, requires_restart: true, options: ['apagado', 'solo-avisar', 'espejo'] },
    { key: 'defense.perimetro', editable_via_api: false, sensitive: true, requires_restart: true, options: ['solo-esta-maquina', 'mis-agentes', 'mi-red-hasta-router', 'mi-circulo'] },
    { key: 'defense.equipo', editable_via_api: false, sensitive: true, requires_restart: true, options: ['apagado', 'solo-avisar', 'coordinarse'] },
    { key: 'defense.contencion_automatica', editable_via_api: false, sensitive: true, requires_restart: true, options: ['nunca-sin-mi', 'solo-aislar-sesion', 'aislar-y-congelar'] },
    { key: 'defense.a_quien_despertar', editable_via_api: false, sensitive: true, requires_restart: true, options: ['solo-a-mi', 'mi-circulo', 'persona-de-guardia'] },
  ],
};

function makeBridge(config: unknown = CONFIG, schema: unknown = SCHEMA) {
  const calls: Array<{ url: string; body?: string }> = [];
  const fetchRaw = vi.fn((url: string, init?: RequestInit) => {
    calls.push({ url, body: typeof init?.body === 'string' ? init.body : undefined });
    if (url === '/api/v1/config') return Promise.resolve(structuredClone(config));
    if (url === '/api/v1/config/schema') return Promise.resolve(structuredClone(schema));
    if (url === '/api/v1/config/validate') return Promise.resolve({ ok: true, etag: 'etag-1', diff: [] });
    if (url === '/api/v1/config/edit') return Promise.resolve({ ok: true, status: 'applied', backup: 'b.toml' });
    if (url === '/api/v1/config/sandbox-profile') return Promise.resolve({ profile: 'strict', restart_required: false });
    if (url === '/api/v1/coloquio/channels/general/post') return Promise.resolve({ turn: 7 });
    return Promise.resolve({});
  });
  return { bridge: { fetchRaw } as unknown as NexusBridge, calls, fetchRaw };
}

describe('OperatorModesPanel (capa humana, sin humo)', () => {
  beforeEach(() => {
    localStorage.clear();
    localStorage.setItem('tylluan-lang', 'es');
  });

  it('muestra diff real con estados aplicado/pendiente/ya asi y lo no disponible declarado', async () => {
    const { bridge } = makeBridge();
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);

    const minorBtn = await screen.findByRole('button', { name: /modo menor/i });
    fireEvent.click(minorBtn);
    expect(minorBtn).toHaveAttribute('aria-pressed', 'true');

    // Diff visible antes de aplicar, con estados honestos.
    expect(await screen.findByText('security.sandbox.profile')).toBeInTheDocument();
    expect(screen.getAllByText(/se aplica desde aquí/i).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/pendiente: tu mano en tylluan\.toml/i).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/ya está así/i).length).toBeGreaterThan(0);
    // Fragmento TOML exacto de lo pendiente.
    expect(screen.getByText(/\[security\.external_acl\]/)).toBeInTheDocument();
    // Modo menor entregado en el kernel: linea real pendiente de tu mano
    // en el TOML (solo-TOML), con el fragmento exacto.
    expect(screen.getByText('security.modo_menor')).toBeInTheDocument();
    expect(
      screen.getByText(
        (content, el) => el?.tagName === 'PRE' && content.includes('modo_menor = true'),
      ),
    ).toBeInTheDocument();
    // El aviso automatico al conectar esta entregado (5-C): ya no se
    // declara no disponible.
    expect(screen.queryByTestId('unavailable-minor-notice-auto')).toBeNull();
    // Webhook firmado y pantalla de incidentes entregados (5-D): se
    // declaran como lo que ya hace, no como hueco; el hueco que queda
    // es parser de router y procesos/conexiones ya abiertas.
    const remaining = screen.getByTestId('unavailable-defense-remaining');
    expect(remaining).toHaveTextContent(/no disponible todavia el parser de logs de router/i);
    expect(remaining).toHaveTextContent(/pantalla de incidentes en el panel/i);
    expect(remaining).toHaveTextContent(/aviso externo por webhook firmado/i);
    expect(remaining).not.toHaveTextContent(/no hay pantalla de incidentes/i);
    expect(remaining).not.toHaveTextContent(/no sale a ningun canal externo/i);
    const wake = screen.getByTestId('unavailable-defense-wake-channel');
    expect(wake).toHaveTextContent(/el canal webhook ya esta entregado/i);
    expect(wake).toHaveTextContent(/no disponible.*llamada o movil directo/i);
    // No disponible = no entregado, con resolucion.
    expect(screen.getByTestId('unavailable-computer-use-scope')).toHaveTextContent(/no disponible/i);
    // Regla menor visible: dibujo fluye, bash a sandbox/aprobacion.
    expect(screen.getByText(/image\.generate/)).toBeInTheDocument();
    expect(screen.getByText(/bash\.execute/)).toBeInTheDocument();
  });

  it('aplica por la API real (validate+edit con etag y sandbox-profile) y permite vuelta atras', async () => {
    const { bridge, calls } = makeBridge();
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: /modo menor/i }));
    fireEvent.click(await screen.findByRole('button', { name: /aplicar lo aplicable/i }));

    await waitFor(() => {
      expect(calls.some((c) => c.url === '/api/v1/config/validate')).toBe(true);
      expect(calls.some((c) => c.url === '/api/v1/config/edit' && c.body?.includes('"etag":"etag-1"'))).toBe(true);
      expect(calls.some((c) => c.url === '/api/v1/config/sandbox-profile' && c.body?.includes('"profile":"strict"'))).toBe(true);
    });
    expect(await screen.findByText(/aplicacion parcial/i)).toBeInTheDocument();

    // Vuelta atras: inverse exacto (concurrencia 2 -> 3, perfil strict -> balanced).
    const before = calls.length;
    fireEvent.click(screen.getByRole('button', { name: /volver atrás/i }));
    await waitFor(() => {
      const later = calls.slice(before);
      expect(later.some((c) => c.url === '/api/v1/config/edit' && c.body?.includes('"value":3'))).toBe(true);
      expect(later.some((c) => c.url === '/api/v1/config/sandbox-profile' && c.body?.includes('"profile":"balanced"'))).toBe(true);
    });
    expect(await screen.findByText(/vuelta atrás aplicada/i)).toBeInTheDocument();
  });

  it('aviso a agentes del modo menor se publica por la API real de Coloquio', async () => {
    const { bridge, calls } = makeBridge();
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: /modo menor/i }));
    fireEvent.click(await screen.findByRole('button', { name: /avisar a los agentes/i }));

    await waitFor(() => {
      const post = calls.find((c) => c.url === '/api/v1/coloquio/channels/general/post');
      expect(post).toBeTruthy();
      expect(post?.body).toContain('se trabaja con menores');
    });
    expect(await screen.findByText(/aviso publicado en coloquio/i)).toBeInTheDocument();
  });

  it('dev exige confirmacion de lo que afloja antes de aplicar', async () => {
    const { bridge, calls } = makeBridge();
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: /modo dev/i }));
    const apply = await screen.findByRole('button', { name: /aplicar lo aplicable/i });
    expect(apply).toBeDisabled();
    expect(screen.getAllByText(/afloja una protección/i).length).toBeGreaterThan(0);

    fireEvent.click(screen.getByRole('checkbox', { name: /entiendo que este modo afloja/i }));
    expect(apply).not.toBeDisabled();
    fireEvent.click(apply);
    await waitFor(() => {
      expect(calls.some((c) => c.url === '/api/v1/config/edit')).toBe(true);
    });
  });

  it('sin kernel no finge: error en llano y ningun aplicar', async () => {
    render(<OperatorModesPanel bridge={null} notify={vi.fn()} />);
    expect(await screen.findByText(/sin conexión con el kernel/i)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /aplicar lo aplicable/i })).toBeNull();
  });

  it('error de validacion del servidor se muestra en llano, sin aplicar', async () => {
    const { bridge, fetchRaw } = makeBridge();
    fetchRaw.mockImplementation((url: string) => {
      if (url === '/api/v1/config') return Promise.resolve(structuredClone(CONFIG));
      if (url === '/api/v1/config/schema') return Promise.resolve(structuredClone(SCHEMA));
      if (url === '/api/v1/config/validate') {
        return Promise.resolve({ ok: false, errors: ['unknown field `intent_filterr`'] });
      }
      return Promise.resolve({});
    });
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: /aplicar lo aplicable/i }));
    expect(await screen.findByText(/errata en la configuración/i)).toBeInTheDocument();
  });

  it('clave desconocida no bloquea aplicar lo seguro; parcial declarado', async () => {
    const config = structuredClone(CONFIG) as Record<string, unknown>;
    delete config.guilds;
    const schema = {
      fields: SCHEMA.fields.filter((f) => f.key !== 'guilds.guild_max_concurrent_calls'),
    };
    const { bridge, calls } = makeBridge(config, schema);
    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);
    const apply = await screen.findByRole('button', { name: /aplicar lo aplicable/i });
    expect(screen.getByText(/no bloquean aplicar lo seguro/i)).toBeInTheDocument();
    expect(apply).not.toBeDisabled();
    fireEvent.click(apply);
    await waitFor(() => {
      expect(calls.some((c) => c.url === '/api/v1/config/edit')).toBe(true);
    });
    expect(await screen.findByText(/aplicacion parcial/i)).toBeInTheDocument();
    expect(screen.getByText(/clave\(s\) desconocida/i)).toBeInTheDocument();
  });

  it('vuelta atras persiste tras recargar (remontar) y cambiar de preset', async () => {
    const { bridge, calls } = makeBridge();
    const first = render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: /modo menor/i }));
    fireEvent.click(await screen.findByRole('button', { name: /aplicar lo aplicable/i }));
    expect(await screen.findByText(/aplicacion parcial/i)).toBeInTheDocument();
    first.unmount();

    render(<OperatorModesPanel bridge={bridge} notify={vi.fn()} />);
    // Cambiar de preset no pierde la vuelta atras guardada.
    fireEvent.click(await screen.findByRole('button', { name: /modo dev/i }));
    const rollback = await screen.findByRole('button', { name: /volver atrás/i });
    const before = calls.length;
    fireEvent.click(rollback);
    await waitFor(() => {
      const later = calls.slice(before);
      expect(later.some((c) => c.url === '/api/v1/config/edit' && c.body?.includes('"value":3'))).toBe(true);
    });
    expect(await screen.findByText(/vuelta atrás aplicada/i)).toBeInTheDocument();
  });
});
