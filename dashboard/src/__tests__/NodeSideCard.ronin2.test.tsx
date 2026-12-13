// U-RT-NODOCARD (ronin-2, TL T7167): los 5 estados + truncado con {max} + XSS + Esc + open_card + paridad.
// Claves runtime.node.* del catalogo de qwen (T7169). Cada test fija su idioma explicitamente
// (currentLang es singleton de modulo en i18n.ts).
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import es from '../i18n/es.json';
import en from '../i18n/en.json';
import { useT } from '../i18n';
import { NodeSideCard, type NodeSilva } from '../components/runtime/NodeSideCard';

const nodo: NodeSilva = {
  id: 'n1',
  kind: 'memoria',
  label: 'Nodo uno',
  content: 'Contenido del nodo uno',
  content_truncated: false,
  created_at: '2026-12-13T10:00:00Z',
  weight: 7,
  author: 'ronin-2',
  agent_card_id: 'c1',
  edges_count: 4,
};

function Changer() {
  const { setLang } = useT();
  return (
    <>
      <button type="button" onClick={() => setLang('es')}>ES</button>
      <button type="button" onClick={() => setLang('en')}>EN</button>
    </>
  );
}

describe('U-RT-NODOCARD (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('estado carga pinta el mensaje (role status) y no muestra contenido', () => {
    render(
      <>
        <Changer />
        <NodeSideCard node={null} estado="carga" onClose={vi.fn()} onOpenCard={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByRole('status')).toHaveTextContent(es['runtime.node.carga']);
    expect(screen.queryByText(nodo.label)).toBeNull();
  });

  it('estados error, sin_permiso y no_encontrado pinta su mensaje (role alert)', () => {
    render(
      <>
        <Changer />
        <NodeSideCard node={null} estado="error" onClose={vi.fn()} onOpenCard={vi.fn()} />
        <NodeSideCard node={null} estado="sin_permiso" onClose={vi.fn()} onOpenCard={vi.fn()} />
        <NodeSideCard node={null} estado="no_encontrado" onClose={vi.fn()} onOpenCard={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    const alertas = screen.getAllByRole('alert');
    expect(alertas).toHaveLength(3);
    expect(alertas[0]).toHaveTextContent(es['runtime.node.error']);
    expect(alertas[1]).toHaveTextContent(es['runtime.node.sin_permiso']);
    expect(alertas[2]).toHaveTextContent(es['runtime.node.no_encontrado']);
  });

  it('estado ok muestra titulo del catalogo, etiqueta del nodo, metadatos compartidos y contenido COMO TEXTO', () => {
    render(
      <>
        <Changer />
        <NodeSideCard node={nodo} estado="ok" onClose={vi.fn()} onOpenCard={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByRole('dialog', { name: es['runtime.node.title'] })).toBeInTheDocument();
    expect(screen.getByText('Nodo uno')).toBeInTheDocument();
    expect(screen.getByText(es['runtime.nodes.col_kind'] + ': memoria')).toBeInTheDocument();
    expect(screen.getByText(es['runtime.node.col_author'] + ': ronin-2')).toBeInTheDocument();
    expect(screen.getByText(es['runtime.nodes.col_weight'] + ': 7')).toBeInTheDocument();
    expect(screen.getByText(es['runtime.node.col_edges'] + ': 4')).toBeInTheDocument();
    expect(screen.getByText('Contenido del nodo uno')).toBeInTheDocument();
    expect(screen.getByRole('dialog')).toHaveFocus();
  });

  it('content_truncated sustituye {max} por 2000; false no muestra aviso', () => {
    const trunc = { ...nodo, content_truncated: true };
    const { unmount } = render(
      <>
        <Changer />
        <NodeSideCard node={trunc} estado="ok" onClose={vi.fn()} onOpenCard={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText(es['runtime.node.truncado'].replace('{max}', '2000'))).toBeInTheDocument();
    unmount();
    render(<NodeSideCard node={nodo} estado="ok" onClose={vi.fn()} onOpenCard={vi.fn()} />);
    expect(screen.queryByText(es['runtime.node.truncado'].replace('{max}', '2000'))).toBeNull();
  });

  it('el contenido con HTML se pinta como TEXTO PLANO, sin <script> inyectado', () => {
    const malo: NodeSilva = { ...nodo, content: '<script>alert(1)</script>texto visible' };
    const { container } = render(
      <NodeSideCard node={malo} estado="ok" onClose={vi.fn()} onOpenCard={vi.fn()} />
    );
    expect(container.querySelector('script')).toBeNull();
    expect(screen.getByText('<script>alert(1)</script>texto visible')).toBeInTheDocument();
  });

  it('Esc llama a onClose', () => {
    const onClose = vi.fn();
    render(<NodeSideCard node={nodo} estado="ok" onClose={onClose} onOpenCard={vi.fn()} />);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('open_card dispara onOpenCard con el card_id; sin card no hay boton', () => {
    const onOpenCard = vi.fn();
    const { unmount } = render(
      <NodeSideCard node={nodo} estado="ok" onClose={vi.fn()} onOpenCard={onOpenCard} />
    );
    fireEvent.click(screen.getByText(es['runtime.node.open_card']));
    expect(onOpenCard).toHaveBeenCalledWith('c1');
    unmount();
    const sinCard: NodeSilva = { ...nodo, agent_card_id: null };
    render(<NodeSideCard node={sinCard} estado="ok" onClose={vi.fn()} onOpenCard={onOpenCard} />);
    expect(screen.queryByText(es['runtime.node.open_card'])).toBeNull();
  });

  it('el catalogo runtime.node.* de qwen tiene paridad ES/EN en las 10 claves', () => {
    const enDict = en as Record<string, string>;
    const claves = [
      'runtime.node.carga', 'runtime.node.close', 'runtime.node.col_author', 'runtime.node.col_edges',
      'runtime.node.error', 'runtime.node.no_encontrado', 'runtime.node.open_card',
      'runtime.node.sin_permiso', 'runtime.node.title', 'runtime.node.truncado',
    ];
    for (const k of claves) {
      expect(typeof es[k as keyof typeof es], k).toBe('string');
      expect(enDict[k], k).toBeTruthy();
    }
    expect(es['runtime.node.sin_permiso']).toBe('Sin permiso para ver este nodo');
    expect(enDict['runtime.node.sin_permiso']).toBe('No permission to view this node');
    expect(es['runtime.node.truncado']).toContain('{max}');
    expect(enDict['runtime.node.truncado']).toContain('{max}');
  });

  it('traduce en vivo — en EN no queda el literal ES del estado de error ni del truncado', () => {
    const trunc = { ...nodo, content_truncated: true };
    render(
      <>
        <Changer />
        <NodeSideCard node={trunc} estado="ok" onClose={vi.fn()} onOpenCard={vi.fn()} />
        <NodeSideCard node={null} estado="error" onClose={vi.fn()} onOpenCard={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('EN'));
    expect(screen.getByRole('alert')).toHaveTextContent(en['runtime.node.error']);
    expect(screen.queryByText(es['runtime.node.error'])).toBeNull();
    expect(screen.getByText(en['runtime.node.truncado'].replace('{max}', '2000'))).toBeInTheDocument();
    expect(screen.queryByText(es['runtime.node.truncado'].replace('{max}', '2000'))).toBeNull();
  });
});
