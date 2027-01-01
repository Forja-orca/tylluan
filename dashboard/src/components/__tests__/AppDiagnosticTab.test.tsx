// CIERRE-31dic (strata3) — 5b.1-a: DiagnosticTab debe ser alcanzable.
// La fuente real de dev_mode es config.nexus.dev_mode (/api/v1/config,
// NexusConfig del kernel, config.rs:915/960). sysStatus NO trae dev_mode,
// asi que App leia sysStatus.dev_mode (siempre undefined) y la pestana
// nunca se montaba.
import React from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import App from '../../App';
import { useAppStore } from '../../stores/useAppStore';

let configResponse: Record<string, unknown> = {};

const fetchRaw = vi.fn().mockImplementation((url: string) => {
  if (url === '/health') return Promise.resolve({ status: 'ok', version: '0.17.4', commit: 'd5d8a990' });
  if (url === '/api/v1/whoami') return Promise.resolve({ agent_id: 'strata3' });
  if (url === '/api/v1/system/status') return Promise.resolve({ uptime_secs: 100 });
  if (url === '/api/v1/config') return Promise.resolve(configResponse);
  if (url === '/api/v1/config/schema') return Promise.resolve({ fields: [] });
  return Promise.resolve({});
});

const mockBridge = {
  fetchRaw,
  getToken: vi.fn(() => null),
  setToken: vi.fn(),
  getBaseUrl: () => 'http://127.0.0.1:47004',
} as unknown as never;

(HTMLCanvasElement.prototype as unknown as Record<string, unknown>).getContext = vi.fn().mockReturnValue(new Proxy({}, { get: () => vi.fn(() => ({ width: 0 })) }));

vi.mock('../../hooks/useNexus', () => ({
  useNexus: () => ({
    agentProfiles: [], online: true, events: [], guilds: [], stats: null, memoryStats: null, approvals: [], error: null,
    goldenSignals: null, guildsUtilization: null, memoryRetention: null, sloSummary: null,
    // sysStatus SIN dev_mode: el kernel no lo manda (p5b 5b.1-a).
    healthDetailed: null, sysStatus: { uptime_secs: 100, version: '0.17.4' },
    interoception: null, bridge: mockBridge, refreshData: vi.fn(), clearLogs: vi.fn(),
  }),
}));
vi.mock('../../hooks/usePolling', () => ({ usePolling: () => undefined }));
vi.mock('../../hooks/useNexusSSE', () => ({ useNexusSSE: () => ({ triggerImmediateReconnect: vi.fn(), reconnectAttempts: 0, isProbing: false }) }));
vi.mock('../../hooks/useThemeManager', () => ({ useThemeManager: () => ({}) }));
vi.mock('../../hooks/useHitlGrants', () => ({ useHitlGrants: () => ({}) }));
vi.mock('../../hooks/useColoquioMentions', () => ({ useColoquioMentions: () => ({}) }));
vi.mock('../../hooks/useSSEBridgeEvents', () => ({ useSSEBridgeEvents: () => ({}) }));
vi.mock('../OverviewConsolidated', () => ({ OverviewConsolidated: () => <div data-testid="mock-overview-consolidated" /> }));
vi.mock('../ui/MetricPrimitives', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../ui/MetricPrimitives');
  return { ...actual, MiniSparkline: () => <div /> };
});

describe('5b.1-a — DiagnosticTab alcanzable desde config.nexus.dev_mode', () => {
  beforeEach(() => {
    localStorage.clear();
    fetchRaw.mockClear();
    // SettingsTab lee ?section= al montar (SettingsTab.tsx:43).
    window.history.replaceState(null, '', '/?section=technical');
    useAppStore.setState({ activeTab: 'settings' });
  });

  it('con config.nexus.dev_mode = true, DiagnosticTab se monta (encabezado visible)', async () => {
    configResponse = { nexus: { host: '127.0.0.1', port: 47004, dev_mode: true } };
    render(<App />);
    // Anclas: SettingsTab montado y su seccion 'technical' activa
    // (OverviewConsolidated solo vive dentro del prop technical de App:691-693).
    // El import lazy de SettingsTab/VisualControlRoom tarda ~1.5s en frio: timeouts amplios.
    expect(await screen.findByText('Detalle técnico', {}, { timeout: 20000 })).toBeInTheDocument();
    expect(await screen.findByTestId('mock-overview-consolidated', {}, { timeout: 20000 })).toBeInTheDocument();
    // La proteccion: con dev_mode true, DiagnosticTab alcanza a montarse.
    expect(await screen.findByText(/Diagnóstico e Inspección Avanzada/, {}, { timeout: 20000 })).toBeInTheDocument();
  });

  it('con dev_mode ausente, DiagnosticTab NO se monta (sin inventar)', async () => {
    configResponse = { nexus: { host: '127.0.0.1', port: 47004 } };
    render(<App />);
    expect(await screen.findByText('Detalle técnico', {}, { timeout: 20000 })).toBeInTheDocument();
    expect(await screen.findByTestId('mock-overview-consolidated', {}, { timeout: 20000 })).toBeInTheDocument();
    expect(screen.queryByText(/Diagnóstico e Inspección Avanzada/)).toBeNull();
  });
});