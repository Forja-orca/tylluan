import React from 'react';
import { describe, it, expect, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import { within } from '@testing-library/react';
import { NodesTab } from '../NodesTab';

// useNexus devuelve bridge null -> NodesTab usa la prop `bridge` (_bridgeProp).
vi.mock('../../hooks/useNexus', () => ({
  useNexus: () => ({ bridge: null }),
}));
// usePolling no-op: el fetchNodes del useEffect basta para la prueba.
vi.mock('../../hooks/usePolling', () => ({
  usePolling: () => {},
}));

describe('NodesTab — 5b.1-c nombres e insignias desde datos', () => {
  it('seleccion rapida desde /api/v1/nodes y sin insignias fijas', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/nodes') {
        return Promise.resolve({
          nodes: [
            { agent_id: 'alpha', inbox_pending: 0, rules: 1, registered_at: 1, last_active: 1 },
            { agent_id: 'beta', inbox_pending: 0, rules: 2, registered_at: 1, last_active: 1 },
          ],
        });
      }
      return Promise.resolve({});
    });
    const bridge = { fetchRaw } as unknown as React.ComponentProps<typeof NodesTab>['bridge'];
    const notify = vi.fn();

    render(<NodesTab bridge={bridge} notify={notify} />);

    await waitFor(() =>
      expect(screen.getByText('Nodos Conectados a la Flota (2)')).toBeInTheDocument(),
    );

    // Insignias fijas retiradas (p5b 5b.1-c: «Topologia P2P», «Pizarra Activa»).
    expect(screen.queryByText('Topología P2P')).not.toBeInTheDocument();
    expect(screen.queryByText('Pizarra Activa')).not.toBeInTheDocument();

    // Seleccion rapida derivada de los nodos reales, no de la lista fija.
    const group = screen.getByRole('group', { name: /Selección rápida de agente/i });
    expect(within(group).getByText('@alpha')).toBeInTheDocument();
    expect(within(group).getByText('@beta')).toBeInTheDocument();
    // 'buffy' solo existia en la lista fija; con datos no debe aparecer.
    expect(within(group).queryByText('@buffy')).not.toBeInTheDocument();
  });
});