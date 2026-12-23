import React from 'react';
import { describe, it, expect, vi } from 'vitest';
import { render, waitFor } from '@testing-library/react';
import { WelcomeEmptyState } from '../WelcomeEmptyState';

// U67d (clase A): aunque un kernel viejo devuelva en el setup-hint la URL
// SSE con el token en claro, el panel solo muestra/copia /mcp sin token.
// Mutacion: guardar la URL del hint sin normalizar pone este test rojo.
vi.mock('../../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    agentProfiles: [],
    bridge: {
      getBaseUrl: () => 'http://127.0.0.1:47004',
      fetchRaw: vi.fn().mockResolvedValue({
        mcp_clients: {
          claude_desktop: {
            config: {
              mcpServers: {
                tylluan: {
                  type: 'sse',
                  url: 'http://127.0.0.1:47004/sse?token=SECRETO-U67D-NO-DEBE-SALIR',
                },
              },
            },
          },
        },
      }),
    },
    sessions: [],
  })),
}));

describe('U67d WelcomeEmptyState sin URL SSE con token', () => {
  it('muestra el fragmento /mcp tipo http y nunca el token del hint', async () => {
    render(
      <WelcomeEmptyState
        bridge={null}
        sysStatus={{ silva_healthy: true, embeddings_loaded: true }}
        sessions={[]}
        memoryStats={null}
        notify={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(document.body.textContent ?? '').toContain('http://127.0.0.1:47004/mcp');
    });
    const body = document.body.textContent ?? '';
    expect(body).toContain('"type": "http"');
    expect(body).not.toContain('SECRETO-U67D-NO-DEBE-SALIR');
    expect(body).not.toContain('token=');
    expect(body).not.toMatch(/\/sse(?![\w-])/i);
    expect(body).not.toContain('"type": "sse"');
  });
});
