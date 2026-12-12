// Tests de ronin-2 para U-UI-CUADROS-FALSOS (T6876): cada test falla si deshaces el cambio correspondiente.
import React from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import App from '../../App';
import { OverviewTab } from '../OverviewTab';
import { GeneralSettingsPanel } from '../settings/GeneralSettingsPanel';
import { ColoquioMessagesPanel } from '../ColoquioMessagesPanel';
import type { ColoquioChannel, ColoquioMessage } from '../coloquio-types';

const UPTIME = 125788; // 34h 56m 28s
const UPTIME_TXT = '34h 56m 28s';

// ---- mocks compartidos ----
const nowSecs = () => Date.now() / 1000;

const coloquioMessages = {
  messages: [
    { msg_id: 'm1', channel_id: 'general', author_id: 'qwen', role: 'agent', content: 'hola', turn: 1, created_at: nowSecs() - 60, metadata: '{}' },
    { msg_id: 'm2', channel_id: 'general', author_id: 'dsh', role: 'agent', content: 'hola', turn: 2, created_at: nowSecs() - 300, metadata: '{}' },
    { msg_id: 'm3', channel_id: 'general', author_id: 'viejo', role: 'agent', content: 'hola', turn: 3, created_at: nowSecs() - 99999, metadata: '{}' },
  ],
};

const fetchRaw = vi.fn().mockImplementation((url: string) => {
  if (url.startsWith('/api/v1/coloquio/channels/general/messages')) return Promise.resolve(coloquioMessages);
  if (url === '/api/v1/system/status') return Promise.resolve({ uptime_secs: UPTIME, score: 100 });
  if (url === '/health') return Promise.resolve({ status: 'ok', version: '0.17.4', commit: 'd5d8a990' }); // SIN uptime_secs
  if (url === '/api/v1/config') return Promise.resolve({ low_memory_mode: false, nexus: { host: '127.0.0.1', port: 47004 } });
  if (url === '/api/v1/config/schema') return Promise.resolve({ fields: [] });
  if (url === '/api/v1/metrics/history') return Promise.resolve({ snapshots: [] });
  return Promise.resolve({});
});

(HTMLCanvasElement.prototype as unknown as Record<string, unknown>).getContext = vi.fn().mockReturnValue({ fillRect: vi.fn(), fill: vi.fn(), strokeRect: vi.fn(), arc: vi.fn(), beginPath: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(), closePath: vi.fn(), fillText: vi.fn(), measureText: vi.fn(() => ({ width: 0 })), clearRect: vi.fn(), clearRect: vi.fn(), getImageData: vi.fn(), putImageData: vi.fn(), createImageData: vi.fn(), setTransform: vi.fn(), drawImage: vi.fn(), save: vi.fn(), fillText: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(), closePath: vi.fn(), stroke: vi.fn(), translate: vi.fn(), scale: vi.fn() });

const mockBridge = {
  fetchRaw,
  getToken: vi.fn(() => null),
  setToken: vi.fn(),
  getBlackboard: vi.fn().mockResolvedValue({ active_agents: [], completed_today: 0, pending: [], total_tasks: 0 }),
  getCollectivePulse: vi.fn().mockResolvedValue(null),
  getInteroception: vi.fn().mockResolvedValue(null),
  getBaseUrl: () => 'http://127.0.0.1:47004',
} as unknown as never;

vi.mock('../../hooks/useNexus', () => ({
  useNexus: () => ({
    agentProfiles: [{ agent_id: 'deep', competencies: {}, first_seen: '2026-08-01', total_calls: 1 }],
    online: true, events: [], guilds: [], stats: null, memoryStats: null, approvals: [], error: null,
    goldenSignals: null, guildsUtilization: null, memoryRetention: null, sloSummary: null,
    healthDetailed: null, sysStatus: { uptime_secs: UPTIME, version: '0.17.4', dev_mode: false },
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
vi.mock('../HomeostasisWidget', () => ({ HomeostasisWidget: () => <div /> }));
vi.mock('../DreamStatusWidget', () => ({ DreamStatusWidget: () => <div /> }));
vi.mock('../CanaryStatusWidget', () => ({ CanaryStatusWidget: () => <div /> }));
vi.mock('../ui/MetricPrimitives', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../ui/MetricPrimitives');
  return { ...actual, MiniSparkline: () => <div data-testid="mock-mini-sparkline" /> };
});
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: () => ({ getVirtualItems: () => [], getTotalSize: () => 0, measureElement: () => undefined, scrollToIndex: () => undefined }),
}));

const memoryStats = { document_count: 1, disk_usage_bytes: 1024, node_count: 5, edge_count: 2 } as never;

describe('U-UI-CUADROS-FALSOS (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
    fetchRaw.mockClear();
    fetchRaw.mockImplementation((url: string) => {
      if (url.startsWith('/api/v1/coloquio/channels/general/messages')) return Promise.resolve(coloquioMessages);
      if (url === '/api/v1/system/status') return Promise.resolve({ uptime_secs: UPTIME, score: 100 });
      if (url === '/health') return Promise.resolve({ status: 'ok', version: '0.17.4', commit: 'd5d8a990' });
      if (url === '/api/v1/config') return Promise.resolve({ low_memory_mode: false, nexus: { host: '127.0.0.1', port: 47004 } });
      if (url === '/api/v1/config/schema') return Promise.resolve({ fields: [] });
      if (url === '/api/v1/metrics/history') return Promise.resolve({ snapshots: [] });
      return Promise.resolve({});
    });
  });

  it('(a) OverviewTab deriva los agentes en linea de la presencia del Coloquio, no de blackboard.active_agents', async () => {
    render(
      <OverviewTab
        bridge={mockBridge}
        goldenSignals={null} guildsUtilization={null} memoryRetention={null} sloSummary={null}
        guilds={[]} approvals={[]} memoryStats={memoryStats} healthDetailed={null}
        sysStatus={{ embeddings_loaded: true, silva_healthy: true } as never}
        events={[]} notify={vi.fn()} refreshData={vi.fn()} online={true}
      />
    );
    // blackboard.active_agents esta vacio ([]), pero hay 2 autores activos (<1800s) en el Coloquio
    expect(await screen.findByText('2 agentes en línea')).toBeInTheDocument();
    expect(screen.queryByText('En espera')).not.toBeInTheDocument();
  });

  it('(b) la cabecera de App muestra el uptime real de /api/v1/system/status (no el contador local)', async () => {
    render(<App />);
    expect(await screen.findByText(UPTIME_TXT)).toBeInTheDocument();
    expect(screen.queryByText('0h 0m 0s')).not.toBeInTheDocument();
  });

  it('(c) Ajustes > General muestra el uptime real aunque /health no lo traiga', async () => {
    render(<GeneralSettingsPanel bridge={mockBridge} notify={vi.fn()} />);
    expect(await screen.findByText(UPTIME_TXT)).toBeInTheDocument();
    expect(screen.queryByText('desconocido')).not.toBeInTheDocument();
  });

  it('(e) ColoquioMessagesPanel rotula "N de M mensajes" con el message_count del canal', async () => {
    const channel = { channel_id: 'general', name: 'general', last_turn: 6865, message_count: 6736, created_at: 0 } as unknown as ColoquioChannel;
    const msgs = coloquioMessages.messages as unknown as ColoquioMessage[];
    const props = {
      selectedId: 'general', selectedChannel: channel, messages: msgs, activeStreams: {},
      msgSearch: '', setMsgSearch: vi.fn(), compactMode: false, setCompactMode: vi.fn(),
      needsScrollToBottom: false, setNeedsScrollToBottom: vi.fn(), isAtBottom: { current: true },
      typingStatuses: {}, authorId: 'ronin-2', setAuthorId: vi.fn(), showTemplates: false, setShowTemplates: vi.fn(),
      attachments: [], setAttachments: vi.fn(), uploading: false, isDragging: false, setIsDragging: vi.fn(),
      draft: '', setDraft: vi.fn(), posting: false, postMessage: vi.fn(), handleFileUpload: vi.fn(),
      bridge: null, fetchThread: vi.fn(), hasMoreOlder: false, loadingOlder: false,
    };
    render(<ColoquioMessagesPanel {...(props as never)} />);
    expect(await screen.findByText('3 de 6736 mensajes')).toBeInTheDocument();
  });
});
