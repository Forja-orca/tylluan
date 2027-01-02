import { describe, it, expect, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import {
  construirRaices, engancharNodos, fraccionesVisibles, metricasARaices, direccionesEsfera,
} from '../modelo';
import { RaicesTylluan3D } from '../RaicesTylluan3D';
import type { NexusBridge } from '../../../../lib/nexus-bridge';

const METRICAS = {
  status: { system: { cpu_usage: 68.04, memory_percent: 47.1 } },
  golden: {
    inference_budget: { waiting_now: 3, permits: 1, wait_ms: { p95: 2556 } },
    errors: { rate_percent: 0 },
    saturation: { node_count: 21022, edge_count: 36163 },
  },
  utilization: {
    active: 2, total: 50,
    active_guilds: [{ name: 'coloquio', idle_secs: 30 }, { name: 'bash', idle_secs: 268393 }],
  },
  interoception: { stress_level: 0 },
};

describe('metricasARaices', () => {
  it('traduce el uso real a niveles 0-1 y valores legibles', () => {
    const r = Object.fromEntries(metricasARaices(METRICAS).map((x) => [x.id, x]));
    expect(r.cpu.nivel).toBeCloseTo(0.6804, 3);
    expect(r.cpu.valor).toBe('68 %');
    expect(r.ram.valor).toBe('47 %');
    expect(r.inferencia.valor).toContain('3 en cola');
    expect(r.guilds.valor).toBe('2 activos de 50');
    // un guild usado hace 30 s está casi crecido; uno parado 3 días queda en el mínimo
    const g = Object.fromEntries((r.guilds.hijos ?? []).map((h) => [h.nombre, h.nivel]));
    expect(g.coloquio).toBeGreaterThan(0.9);
    expect(g.bash).toBeCloseTo(0.08, 5);
  });

  it('sin datos no lanza: niveles a 0 y «—»', () => {
    const r = metricasARaices({ status: null, golden: null, utilization: null });
    expect(r.find((x) => x.id === 'cpu')?.valor).toBe('—');
    expect(r.find((x) => x.id === 'cpu')?.nivel).toBe(0);
    expect(r.every((x) => Number.isFinite(x.nivel))).toBe(true);
  });

  it('más carga de inferencia da una raíz más crecida', () => {
    const poca = metricasARaices({ golden: { inference_budget: { waiting_now: 0, wait_ms: { p95: 0 } } } });
    const mucha = metricasARaices({ golden: { inference_budget: { waiting_now: 12, wait_ms: { p95: 9000 } } } });
    expect(mucha.find((x) => x.id === 'inferencia')!.nivel).toBeGreaterThan(poca.find((x) => x.id === 'inferencia')!.nivel + 0.4);
  });
});

describe('construirRaices', () => {
  const raices = metricasARaices(METRICAS);

  it('es determinista y cada rama sale después de su madre', () => {
    const a = construirRaices(raices), b = construirRaices(raices);
    expect(a.length).toBe(b.length);
    expect(a[10].pts[5]).toEqual(b[10].pts[5]);
    a.forEach((r, i) => expect(r.padre).toBeLessThan(i));
  });

  it('crece en esfera: un tronco por recurso en direcciones distintas', () => {
    const troncos = construirRaices(raices).filter((r) => r.padre < 0);
    expect(troncos).toHaveLength(raices.length);
    const d = direccionesEsfera(raices.length);
    expect(Math.min(...d.map((v) => v[1]))).toBeLessThan(0);
    expect(Math.max(...d.map((v) => v[1]))).toBeGreaterThan(0);
  });

  it('los guilds activos son ramas con nombre propio', () => {
    const ramas = construirRaices(raices);
    expect(ramas.some((r) => r.clave === 'guild:coloquio' && r.prof === 1)).toBe(true);
  });
});

describe('fraccionesVisibles', () => {
  const raices = metricasARaices(METRICAS);
  const ramas = construirRaices(raices);

  it('con todo a 0 solo asoman los troncos', () => {
    const f = fraccionesVisibles(ramas, {});
    ramas.forEach((r, i) => (r.padre < 0 ? expect(f[i]).toBeGreaterThan(0) : expect(f[i]).toBe(0)));
  });

  it('una rama no asoma hasta que su madre pasa del punto donde nace (encoge desde las puntas)', () => {
    const niveles: Record<string, number> = {};
    for (const r of raices) niveles[r.id] = 1;
    for (const h of raices.flatMap((r) => r.hijos ?? [])) niveles[h.id] = 1;
    const llena = fraccionesVisibles(ramas, niveles);
    expect(Math.min(...Array.from(llena))).toBeGreaterThan(0);
    niveles.cpu = 0.2;
    const f = fraccionesVisibles(ramas, niveles);
    ramas.forEach((r, i) => {
      if (r.padre >= 0 && f[i] > 0) expect(f[r.padre]).toBeGreaterThanOrEqual(r.u);
    });
    const cpu = ramas.map((r, i) => (r.clave === 'cpu' ? f[i] : -1)).filter((x) => x >= 0);
    expect(cpu.filter((x) => x === 0).length).toBeGreaterThan(0);
  });
});

describe('fraccionesVisibles con ramas con nombre', () => {
  it('un guild muy activo no asoma si la raíz de guilds aún no llega a donde nace', () => {
    const raices = metricasARaices(METRICAS);
    const ramas = construirRaices(raices);
    const f = fraccionesVisibles(ramas, { guilds: 0, 'guild:coloquio': 1, 'guild:bash': 1 });
    const hijos = ramas.map((r, i) => ({ r, i })).filter(({ r }) => r.clave.startsWith('guild:') && r.prof === 1);
    expect(hijos.length).toBeGreaterThan(0);
    hijos.forEach(({ r, i }) => { if (f[r.padre] < r.u) expect(f[i]).toBe(0); });
    expect(hijos.some(({ r }) => f[r.padre] < r.u)).toBe(true);
  });
});

describe('engancharNodos', () => {
  it('los recuerdos del Coloquio van a los guilds y los de memoria a la memoria', () => {
    const raices = metricasARaices(METRICAS);
    const ramas = construirRaices(raices);
    const n = engancharNodos([
      { id: 'sync_semantic_cluster_routing_anchor:coloquio:1', etiqueta: 'a', tipo: '' },
      { id: 'x1', etiqueta: 'b', tipo: 'agent_memory' },
    ], ramas, raices);
    expect(raices[ramas[n[0].rama].raiz].id).toBe('guilds');
    expect(raices[ramas[n[1].rama].raiz].id).toBe('memoria');
    n.forEach((x) => { expect(x.u).toBeGreaterThanOrEqual(0.2); expect(x.u).toBeLessThanOrEqual(1); });
  });
});

describe('RaicesTylluan3D', () => {
  it('pide las métricas y el grafo al kernel y muestra la leyenda con los valores reales', async () => {
    const fetchRaw = vi.fn().mockImplementation((ruta: string) => {
      if (ruta.startsWith('/api/v1/system/status')) return Promise.resolve(METRICAS.status);
      if (ruta.startsWith('/api/v1/health/golden-signals')) return Promise.resolve(METRICAS.golden);
      if (ruta.startsWith('/api/v1/guilds/utilization')) return Promise.resolve(METRICAS.utilization);
      if (ruta.startsWith('/api/v1/interoception')) return Promise.resolve(METRICAS.interoception);
      if (ruta.startsWith('/api/v1/silva/graph')) {
        return Promise.resolve({
          nodes: [{ id: 'n1', label: 'uno', type: 'agent_memory' }, { id: 'n2', label: 'dos', type: 'memory' }],
          links: [{ source: 'n1', target: 'n2', weight: 0.7 }, { source: 'n1', target: 'fuera', weight: 1 }],
        });
      }
      return Promise.reject(new Error('ruta inesperada ' + ruta));
    });
    render(<RaicesTylluan3D bridge={{ fetchRaw } as unknown as NexusBridge} />);
    await waitFor(() => expect(screen.getByText('68 %')).toBeInTheDocument());
    expect(screen.getByText('2 activos de 50')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText(/2 recuerdos · 1 relaciones/)).toBeInTheDocument());
    const rutas = fetchRaw.mock.calls.map((c) => c[0] as string);
    expect(rutas).toEqual(expect.arrayContaining([
      '/api/v1/system/status', '/api/v1/health/golden-signals', '/api/v1/guilds/utilization', '/api/v1/silva/graph?limit=120&mix=true', '/api/v1/silva/graph?recalls=true',
    ]));
    expect(screen.getByRole('region', { name: /Raíces vivas de Tylluan/ })).toBeInTheDocument();
  });

  it('si el kernel no responde lo dice y no rompe', async () => {
    const fetchRaw = vi.fn().mockRejectedValue(new Error('caído'));
    render(<RaicesTylluan3D bridge={{ fetchRaw } as unknown as NexusBridge} />);
    await waitFor(() => expect(screen.getByText(/sin datos del kernel/)).toBeInTheDocument());
  });
});
