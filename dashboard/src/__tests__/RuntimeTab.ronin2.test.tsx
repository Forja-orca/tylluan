// U-UI-RUNTIME (ronin-2, TL T7234): 10 casos — carga, sin bridge, render, asignar/quitar PUT,
// vacio, error, 401, nodos de card y detalle de nodo via NodeSideCard. Cada test fija su idioma
// explicitamente (currentLang es singleton de modulo en i18n.ts); expects contra claves de es.json.
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import es from '../i18n/es.json';
import { useT } from '../i18n';
import { RuntimeTab, type RuntimePost, type AgentCardData } from '../components/runtime/RuntimeTab';

const postsData: RuntimePost[] = [
  { post_id: 'p1', kind: 'TL', label: 'TL lead', card_id: null },
  { post_id: 'p2', kind: 'operario', label: 'Operario Uno', card_id: 'c1' },
];

const cardsData: AgentCardData[] = [
  {
    card_id: 'c1',
    harness: 'ronin-2',
    name: 'Card Uno',
    born_at: '2026-01-01',
    last_seen: '2026-01-02',
    sessions_count: 2,
    post_id: null,
    birth_node_id: null,
  },
];

const nodoData = { id: 'n1', kind: 'memoria', label: 'Nodo uno', weight: 7, content: 'contenido', content_truncated: false, created_at: '2026-12-13T10:00:00Z', author: 'ronin-2', agent_card_id: 'c1', edges_count: 4 };

function asBridge(fetchRaw: ReturnType<typeof vi.fn>) {
  return { fetchRaw } as never;
}

function Changer() {
  const { setLang } = useT();
  return <button type="button" onClick={() => setLang('es')}>ES</button>;
}

function monta(fetchRaw: ReturnType<typeof vi.fn>) {
  render(
    <>
      <Changer />
      <RuntimeTab bridge={asBridge(fetchRaw)} />
    </>
  );
  fireEvent.click(screen.getByText('ES'));
}

describe('U-UI-RUNTIME (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('estado de carga mientras posts y cards estan en vuelo', () => {
    monta(vi.fn(() => new Promise(() => {})));
    expect(screen.getByTestId('runtime-loading')).toHaveTextContent(es['runtime.loading']);
  });

  it('sin bridge pinta vacio en lugar de colgar en carga', () => {
    render(
      <>
        <Changer />
        <RuntimeTab bridge={null} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByTestId('runtime-posts-empty')).toHaveTextContent(es['runtime.posts.empty']);
  });

  it('renderiza puestos y cards con datos mockeados y llama a los 2 endpoints', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve(postsData);
      if (url === '/api/v1/agent-cards') return Promise.resolve(cardsData);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByText('TL lead')).toBeInTheDocument());
    expect(screen.getByText(es['runtime.posts.kind_tl'])).toBeInTheDocument();
    expect(screen.getByText(es['runtime.posts.kind_operario'])).toBeInTheDocument();
    expect(screen.getByText('Card Uno', { selector: 'td' })).toBeInTheDocument();
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/runtime/posts');
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/agent-cards');
  });

  it('asignar una card a un puesto envia PUT con {card_id}', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve([postsData[0]]);
      if (url === '/api/v1/agent-cards') return Promise.resolve(cardsData);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByText('TL lead')).toBeInTheDocument());
    fireEvent.change(screen.getByLabelText(es['runtime.posts.assign_title'].replace('{post}', 'TL lead')), {
      target: { value: 'c1' },
    });
    await waitFor(() => {
      expect(fetchRaw).toHaveBeenCalledWith('/api/v1/runtime/posts/p1', expect.objectContaining({
        method: 'PUT',
        body: JSON.stringify({ card_id: 'c1' }),
      }));
    });
  });

  it('quitar card envia PUT con {card_id} null', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve(postsData);
      if (url === '/api/v1/agent-cards') return Promise.resolve(cardsData);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByText('Operario Uno')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: es['runtime.posts.unassign'] }));
    await waitFor(() => {
      expect(fetchRaw).toHaveBeenCalledWith('/api/v1/runtime/posts/p2', expect.objectContaining({
        method: 'PUT',
        body: JSON.stringify({ card_id: null }),
      }));
    });
  });

  it('estados vacios cuando no hay posts ni cards', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve([]);
      if (url === '/api/v1/agent-cards') return Promise.resolve([]);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByTestId('runtime-posts-empty')).toHaveTextContent(es['runtime.posts.empty']));
    expect(screen.getByText(es['runtime.cards.empty'])).toBeInTheDocument();
  });

  it('muestra el error cuando la carga falla', async () => {
    monta(vi.fn(() => Promise.reject(new Error('HTTP Error: 500: boom'))));
    await waitFor(() => expect(screen.getByTestId('runtime-error')).toHaveTextContent(es['runtime.error.load']));
  });

  it('sin acceso ante 401', async () => {
    monta(vi.fn(() => Promise.reject(new Error('Unauthorized'))));
    await waitFor(() => expect(screen.getByTestId('runtime-unauthorized')).toHaveTextContent(es['runtime.cards.no_access']));
    expect(screen.getByText(es['runtime.cards.no_access_note'])).toBeInTheDocument();
  });

  it('abre los nodos de una card y pinta el total interpolado', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve([postsData[0]]);
      if (url === '/api/v1/agent-cards' && !url.includes('/nodes')) return Promise.resolve(cardsData);
      if (url.includes('/nodes')) return Promise.resolve([nodoData]);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByText('Card Uno', { selector: 'span.runtime-card-nombre' })).toBeInTheDocument());
    fireEvent.click(screen.getByText(es['runtime.cards.expand']));
    fireEvent.click(screen.getByText(es['runtime.cards.open_nodes']));
    await waitFor(() => expect(screen.getByText('Nodo uno')).toBeInTheDocument());
    expect(screen.getByText(es['runtime.nodes.total'].replace('{count}', '1'))).toBeInTheDocument();
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/agent-cards/c1/nodes?limit=500&offset=0');
  });

  it('el label de un nodo abre el NodeSideCard con su detalle', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve([postsData[0]]);
      if (url === '/api/v1/agent-cards' && !url.includes('/nodes')) return Promise.resolve(cardsData);
      if (url.includes('/nodes')) return Promise.resolve([nodoData]);
      if (url === '/api/v1/silva/node/n1') return Promise.resolve(nodoData);
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByText('Card Uno', { selector: 'span.runtime-card-nombre' })).toBeInTheDocument());
    fireEvent.click(screen.getByText(es['runtime.cards.expand']));
    fireEvent.click(screen.getByText(es['runtime.cards.open_nodes']));
    await waitFor(() => expect(screen.getByText('Nodo uno')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: 'Nodo uno' }));
    await waitFor(() => expect(screen.getByRole('dialog', { name: es['runtime.node.title'] })).toBeInTheDocument());
    expect(screen.getByText(nodoData.content)).toBeInTheDocument();
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/silva/node/n1');
  });
});
