import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { Bosque } from '../components/bosque/Bosque';
import { FondoRaiz } from '../components/bosque/FondoRaiz';
import { COLOR_SECCION, ramas, sitio } from '../components/bosque/secciones';
import { MAIN_TABS } from '../lib/home';

const secciones = [
  { tab: 'memory', nombre: 'Memoria', detalle: '26.000 recuerdos' },
  { tab: 'approvals', nombre: 'Aprobaciones', detalle: '2 por decidir', aviso: true },
];

describe('bosque', () => {
  it('cada raíz es un botón con su dato que abre su sección', () => {
    const onOpen = vi.fn();
    render(<Bosque etiqueta="Bosque" secciones={secciones} onOpen={onOpen} />);
    fireEvent.click(screen.getByRole('button', { name: /Memoria.*26\.000 recuerdos/ }));
    fireEvent.click(screen.getByRole('button', { name: /Aprobaciones.*2 por decidir/ }));
    expect(onOpen.mock.calls).toEqual([['memory'], ['approvals']]);
  });

  it('marca la raíz que pide atención y no las demás', () => {
    render(<Bosque etiqueta="Bosque" secciones={secciones} onOpen={() => {}} />);
    expect(screen.getByRole('button', { name: /Aprobaciones/ })).toHaveAttribute('data-aviso', 'true');
    expect(screen.getByRole('button', { name: /Memoria/ })).toHaveAttribute('data-aviso', 'false');
  });

  it('todas las pestañas tienen color y el fondo es decorativo', () => {
    for (const tab of MAIN_TABS) expect(COLOR_SECCION[tab]).toMatch(/^\d+,\d+,\d+$/);
    const { container } = render(<FondoRaiz tab="memory" />);
    expect(container.firstChild).toHaveAttribute('aria-hidden', 'true');
  });

  it('las raíces caben en el lienzo y no cambian entre cuadros', () => {
    for (let i = 0; i < 5; i++) {
      const [x, y] = sitio(i, 5);
      expect(x).toBeGreaterThan(0.1);
      expect(x).toBeLessThan(0.9);
      expect(y).toBeGreaterThan(0.08);
      expect(y).toBeLessThan(0.92);
    }
    expect(ramas('memory')).toEqual(ramas('memory'));
  });
});
