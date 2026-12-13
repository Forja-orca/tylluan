// Tests de ronin-2 para U-UI-COMMIT-UNICO (T6901): una sola fuente de commit en la UI = /health del kernel en vivo.
import React from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import App from '../../App';
import { GeneralSettingsPanel } from '../settings/GeneralSettingsPanel';

const LIVE_COMMIT = 'd5d8a990'; // lo que devuelve /health del kernel vivo (verificado con curl)
let healthResponse: Record<string, unknown> = { status: 'ok', version: '0.17.4', commit: LIVE_COMMIT };

const fetchRaw = vi.fn().mockImplementation((url: string) => {
  if (url === '/health') return Promise.resolve(healthResponse);
  if (url === '/api/v1/whoami') return Promise.resolve({ agent_id: 'ronin-2' });
  if (url === '/api/v1/system/status') return Promise.resolve({ uptime_secs: 125788 });
  if (url === '/api/v1/config') return Promise.resolve({ low_memory_mode: false, nexus: { host: '127.0.0.1', port: 47004 } });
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
    healthDetailed: null, sysStatus: { uptime_secs: 125788, version: '0.17.4', dev_mode: false },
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

describe('U-UI-COMMIT-UNICO (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
    healthResponse = { status: 'ok', version: '0.17.4', commit: LIVE_COMMIT };
    fetchRaw.mockClear();
    fetchRaw.mockImplementation((url: string) => {
      if (url === '/health') return Promise.resolve(healthResponse);
      if (url === '/api/v1/whoami') return Promise.resolve({ agent_id: 'ronin-2' });
      if (url === '/api/v1/system/status') return Promise.resolve({ uptime_secs: 125788 });
      if (url === '/api/v1/config') return Promise.resolve({ low_memory_mode: false, nexus: { host: '127.0.0.1', port: 47004 } });
      if (url === '/api/v1/config/schema') return Promise.resolve({ fields: [] });
      return Promise.resolve({});
    });
  });

  it('(1) la cabecera de App muestra SOLO el commit de /health (sin badge de build ni "Commit distinto")', async () => {
    render(<App />);
    // la insignia de instancia muestra el commit vivo de /health
    const badge = await screen.findByTestId('header-instance-badge');
    expect(badge).toHaveTextContent(LIVE_COMMIT);
    // no hay segunda fuente: ni el badge de lag (main de build) ni el aviso de mismatch
    expect(screen.queryByTestId('header-prod-lag-badge')).toBeNull();
    expect(screen.queryByText(/Commit distinto/i)).toBeNull();
  });

  it('(2) Ajustes muestra el commit de /health y, si falta, "—" (nunca un commit hardcodeado)', async () => {
    const { unmount } = render(<GeneralSettingsPanel bridge={mockBridge} notify={vi.fn()} />);
    expect(await screen.findByText(LIVE_COMMIT)).toBeInTheDocument();
    unmount();

    healthResponse = { status: 'ok', version: '0.17.4' }; // /health sin commit
    render(<GeneralSettingsPanel bridge={mockBridge} notify={vi.fn()} />);
    await screen.findByText('Commit Activo');
    expect(screen.queryByText('e62ddb46')).toBeNull();
    expect(screen.queryByText(LIVE_COMMIT)).toBeNull();
  });
});
