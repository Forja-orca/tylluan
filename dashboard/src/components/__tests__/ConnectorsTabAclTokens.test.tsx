import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { ConnectorsTab } from '../ConnectorsTab';
import type { NexusBridge } from '../../lib/nexus-bridge';

// U-PANEL-UI (T6586): la pantalla Conectores no muestra TU_TOKEN_AQUI, dice que
// en local no hace falta token, y lista los tokens ACL via GET /api/v1/acl/tokens
// mostrando solo metadatos — nunca el valor del token.

const SECRET = 'SECRET_SENTINEL_NO_MOSTRAR_12345';

let mockAclTokensResponse: unknown = {
  tokens: [
    // el backend real NUNCA envia `value`; se incluye aqui a propósito para
    // probar que el componente no renderiza campos desconocidos con secretos
    { id: 'sha256:deadbeefcafe', agent_id: 'deep', scope: 'read-write', denied_tools: ['tylluan_decide'], plaintext_stored: false, value: SECRET },
    { id: 'legacy', agent_id: 'qwen', scope: 'read-only', denied_tools: [], plaintext_stored: true, value: SECRET },
  ],
};
let mockAclTokensError: Error | null = null;

const mockFetchRaw = vi.fn(async (url: string, _init?: RequestInit) => {
  if (url === '/api/v1/acl/tokens') {
    if (mockAclTokensError) throw mockAclTokensError;
    return mockAclTokensResponse;
  }
  if (url === '/api/v1/setup-hint') return { mcp_clients: {} };
  if (url === '/api/v1/mcp/external') return [];
  return {};
});

vi.mock('../../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    bridge: {
      getCapabilities: vi.fn(async () => ({
        status: 'ok',
        version: 'test',
        sovereign_contract: { tools: [] },
        guilds: [],
        all_guild_tools: [],
        mcp: { prompts: [], resources: [] },
        sessions: [],
      })),
      fetchRaw: mockFetchRaw,
      getBaseUrl: () => 'http://127.0.0.1:47004',
      revokeSession: vi.fn(async () => ({})),
    } as unknown as NexusBridge,
    sessions: [],
    loading: false,
    refreshData: vi.fn(async () => {}),
  })),
}));

const notify = vi.fn();
const renderTab = () => render(<ConnectorsTab notify={notify} />);

describe('U-PANEL-UI Conectores: sin placeholder de token y lista ACL segura', () => {
  beforeEach(() => {
    mockAclTokensError = null;
    mockAclTokensResponse = {
      tokens: [
        { id: 'sha256:deadbeefcafe', agent_id: 'deep', scope: 'read-write', denied_tools: ['tylluan_decide'], plaintext_stored: false, value: SECRET },
        { id: 'legacy', agent_id: 'qwen', scope: 'read-only', denied_tools: [], plaintext_stored: true, value: SECRET },
      ],
    };
  });

  it('lista los tokens via GET /api/v1/acl/tokens mostrando solo metadatos (nunca el valor)', async () => {
    const { container } = renderTab();
    await waitFor(() => expect(mockFetchRaw).toHaveBeenCalledWith('/api/v1/acl/tokens', expect.anything()));
    await screen.findByText('Tokens de Acceso (ACL)');
    expect(screen.getByText('deep')).toBeInTheDocument();
    expect(screen.getByText('qwen')).toBeInTheDocument();
    expect(screen.getByText('sha256:deadbeefcafe')).toBeInTheDocument();
    expect(screen.getByText('read-write')).toBeInTheDocument();
    expect(screen.getByText('tylluan_decide')).toBeInTheDocument();
    expect(screen.getByText(/valor en claro en config/)).toBeInTheDocument();
    expect(screen.getByText(/solo hash sha256/)).toBeInTheDocument();
    // defensa en profundidad: aunque el payload trajera un campo secreto, no se renderiza
    expect(container.textContent).not.toContain(SECRET);
  });

  it('no muestra TU_TOKEN_AQUI en ninguna parte y dice que en local no hace falta token', async () => {
    const { container } = renderTab();
    await screen.findByText('Tokens de Acceso (ACL)');
    fireEvent.click(screen.getByRole('tab', { name: /Guías de Configuración/ }));
    fireEvent.click(screen.getByRole('tab', { name: /Custom API Client/ }));
    await waitFor(() => expect(container.textContent).toContain('Bearer $TYLLUAN_TOKEN'));
    expect(container.textContent).not.toContain('TU_TOKEN_AQUI');
    expect(container.textContent).toContain('en local no hace falta');
    fireEvent.click(screen.getByRole('tab', { name: /Cursor/ }));
    await waitFor(() => expect(container.textContent).toContain('En local (127.0.0.1) no hace falta token'));
    expect(container.textContent).not.toContain('TU_TOKEN_AQUI');
  });

  it('si GET /api/v1/acl/tokens falla con 403 no rompe y avisa de clase Operador', async () => {
    mockAclTokensError = new Error('HTTP Error: 403');
    const { container } = renderTab();
    await screen.findByText(/clase Operador/);
    expect(container.textContent).toContain('En local (127.0.0.1) no hace falta token');
    expect(container.textContent).not.toContain('Tokens de Acceso (ACL)');
  });
});