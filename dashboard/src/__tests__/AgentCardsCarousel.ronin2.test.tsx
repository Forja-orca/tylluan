// U-RT-CARRUSEL (ronin-2, TL T7127): el carrusel habla ES/EN con runtime.* de qwen (T7147).
// Mismo patron aprobado en U-UI-I18N-FEDERACION r2 — clave cruda de error traduce en vivo.
// Cada test fija su idioma explicitamente (currentLang es singleton de modulo en i18n.ts).
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import es from '../i18n/es.json';
import en from '../i18n/en.json';
import { useT } from '../i18n';
import { AgentCardsCarousel, type AgentCard } from '../components/runtime/AgentCardsCarousel';

const cards: AgentCard[] = [
  { card_id: 'c1', nombre: 'nexus-uno', arnes: 'harness-a', puesto: 'TL', sessions_count: 3 },
  { card_id: 'c2', nombre: 'nexus-dos', arnes: 'harness-b', puesto: null, sessions_count: 0 },
];

function Changer() {
  const { setLang } = useT();
  return (
    <>
      <button type="button" onClick={() => setLang('es')}>ES</button>
      <button type="button" onClick={() => setLang('en')}>EN</button>
    </>
  );
}

describe('U-RT-CARRUSEL (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('muestra las cards y dispara onSelect con la card pulsada', () => {
    const onSelect = vi.fn();
    const onOpenNodes = vi.fn();
    render(
      <>
        <Changer />
        <AgentCardsCarousel cards={cards} onSelect={onSelect} onOpenNodes={onOpenNodes} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText('nexus-uno')).toBeInTheDocument();
    expect(screen.getByText('nexus-dos')).toBeInTheDocument();
    fireEvent.click(screen.getByText('nexus-uno'));
    expect(onSelect).toHaveBeenCalledWith(cards[0]);
    expect(onOpenNodes).not.toHaveBeenCalled();
  });

  it('expandir muestra el detalle interpolado y onOpenNodes dispara con la card', () => {
    const onSelect = vi.fn();
    const onOpenNodes = vi.fn();
    render(
      <>
        <Changer />
        <AgentCardsCarousel cards={cards} onSelect={onSelect} onOpenNodes={onOpenNodes} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.queryByText('3 sesiones')).toBeNull();
    fireEvent.click(screen.getAllByText(es['runtime.cards.expand'])[0]);
    expect(screen.getByText('3 sesiones')).toBeInTheDocument();
    fireEvent.click(screen.getByText(es['runtime.cards.open_nodes']));
    expect(onOpenNodes).toHaveBeenCalledWith(cards[0]);
    fireEvent.click(screen.getAllByText(es['runtime.cards.collapse'])[0]);
    expect(screen.queryByText('3 sesiones')).toBeNull();
  });

  it('en ES pinta el literal de vacio y en EN el traducido', () => {
    render(
      <>
        <Changer />
        <AgentCardsCarousel cards={[]} onSelect={vi.fn()} onOpenNodes={vi.fn()} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText(es['runtime.cards.empty'])).toBeInTheDocument();
    fireEvent.click(screen.getByText('EN'));
    expect(screen.getByText(en['runtime.cards.empty'])).toBeInTheDocument();
    expect(screen.queryByText(es['runtime.cards.empty'])).toBeNull();
  });

  it('loading pinta runtime.cards.loading', () => {
    render(
      <>
        <Changer />
        <AgentCardsCarousel cards={[]} onSelect={vi.fn()} onOpenNodes={vi.fn()} loading={true} />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText(es['runtime.cards.loading'])).toBeInTheDocument();
  });

  it('error con clave cruda runtime.* traduce en vivo (ES literal del fuente, EN traducido)', () => {
    render(
      <>
        <Changer />
        <AgentCardsCarousel cards={[]} onSelect={vi.fn()} onOpenNodes={vi.fn()} error="runtime.error.load" />
      </>
    );
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText(es['runtime.error.load'])).toBeInTheDocument();
    fireEvent.click(screen.getByText('EN'));
    expect(screen.getByText(en['runtime.error.load'])).toBeInTheDocument();
    expect(screen.queryByText(es['runtime.error.load'])).toBeNull();
  });

  it('error que no es clave runtime.* se pinta tal cual', () => {
    render(<AgentCardsCarousel cards={[]} onSelect={vi.fn()} onOpenNodes={vi.fn()} error="fallo de red" />);
    expect(screen.getByText('fallo de red')).toBeInTheDocument();
  });

  it('el catalogo runtime.* tiene paridad ES/EN en las claves del carrusel', () => {
    const enDict = en as Record<string, string>;
    const claves = [
      'runtime.cards.empty', 'runtime.cards.loading', 'runtime.cards.expand', 'runtime.cards.collapse',
      'runtime.cards.open_nodes', 'runtime.cards.col_harness', 'runtime.cards.col_post', 'runtime.cards.title',
      'runtime.sessions.count', 'runtime.error.load',
    ];
    for (const k of claves) {
      expect(typeof es[k as keyof typeof es], k).toBe('string');
      expect(enDict[k], k).toBeTruthy();
    }
    expect(es['runtime.cards.empty']).toBe('No hay cards registradas');
    expect(en['runtime.cards.empty']).toBe('No cards registered');
  });
});
