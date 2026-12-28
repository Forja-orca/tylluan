import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { HomeTab } from '../components/HomeTab';
import { homeAttention, resolveTab, MAIN_TABS } from '../lib/home';

describe('seis pestañas', () => {
  it('son exactamente seis, en orden', () => {
    expect(MAIN_TABS).toEqual(['overview', 'memory', 'coloquio', 'approvals', 'tools', 'settings']);
  });

  it('los nombres retirados o antiguos llevan a una pestaña que existe', () => {
    expect(resolveTab('runtime')).toBe('overview');
    expect(resolveTab('control-room')).toBe('settings');
    expect(resolveTab('team')).toBe('coloquio');
    expect(resolveTab('no-existe')).toBe('overview');
    expect(resolveTab('memory')).toBe('memory');
  });
});

describe('Inicio', () => {
  it('no afirma nada cuando no hay datos', () => {
    expect(homeAttention({ online: true, approvals: 0, contradictions: null, health: null })).toEqual([]);
  });

  it('avisa de embeddings solo si el kernel dice que no están', () => {
    const health = { components: { embeddings: { ok: false } } };
    expect(homeAttention({ online: true, approvals: 0, contradictions: 0, health }).map((a) => a.id)).toEqual(['embeddings']);
  });

  it('una memoria vacía recién instalada no se anuncia como rota', () => {
    const health = { status: 'healthy', components: { silva: { ok: false, nodes: 0 } } };
    expect(homeAttention({ online: true, approvals: 0, contradictions: 0, health })).toEqual([]);
  });

  it('un kernel degradado o sin herramientas no dice que no hay nada', () => {
    const degraded = { status: 'degraded' };
    expect(homeAttention({ online: true, approvals: 0, contradictions: 0, health: degraded }).map((a) => a.id)).toEqual(['degraded']);
    const sinHerramientas = { status: 'degraded', components: { guilds: { active: 0 } } };
    expect(homeAttention({ online: true, approvals: 0, contradictions: 0, health: sinHerramientas }).map((a) => a.id)).toEqual(['tools']);
  });

  it('al arrancar está cargando, no desconectado', () => {
    expect(homeAttention({ online: false, approvals: 0, contradictions: null, health: null })).toEqual([]);
  });

  it('cada aviso lleva a la subsección que anuncia', () => {
    const health = { components: { embeddings: { ok: false } } };
    expect(homeAttention({ online: true, approvals: 0, contradictions: 3, health })).toMatchObject([
      { tab: 'memory', section: 'contradictions' },
      { tab: 'settings', section: 'inference' },
    ]);
  });

  it('pinta lo pendiente y lleva a su pestaña; sin dato muestra una raya', async () => {
    const onOpen = vi.fn();
    const fetchRaw = vi.fn(async (path: string) =>
      path === '/api/v1/approvals' ? { approvals: [{}, {}] } : { messages: [] });
    render(<HomeTab bridge={{ fetchRaw } as never} online contradictions={186} healthDetailed={null} onOpen={onOpen} />);
    expect(await screen.findByText(/2 acciones esperan su permiso/)).toBeDefined();
    expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('2');
    expect(screen.getAllByText('—').length).toBeGreaterThan(0);
    fireEvent.click(screen.getAllByRole('button', { name: /revisar/i })[0]);
    expect(onOpen).toHaveBeenCalledWith('approvals', undefined);
  });
});

describe('en inglés', () => {
  it('Inicio y los avisos salen en inglés si ese es el idioma', async () => {
    const { dictionaries } = await import('../i18n');
    const used = ['offline', 'approvals', 'approvals_unknown', 'tools', 'degraded', 'contradictions', 'embeddings']
      .flatMap((id) => ['title', 'why', 'action'].map((part) => `home.${id}.${part}`));
    for (const key of used) {
      expect(dictionaries.en[key], key).toBeTruthy();
      expect(dictionaries.es[key], key).toBeTruthy();
    }
  });
});

describe('aprobaciones pendientes', () => {
  const mount = (fetchRaw: (path: string) => Promise<unknown>) =>
    render(
      <HomeTab bridge={{ fetchRaw } as never} online contradictions={0}
        healthDetailed={{ status: 'healthy' }} onOpen={vi.fn()} />,
    );

  it('cuenta las que devuelve el kernel', async () => {
    mount(async (path) => (path === '/api/v1/approvals' ? { approvals: [{}, {}] } : { messages: [] }));
    expect(await screen.findByText(/2 acciones esperan su permiso/)).toBeDefined();
  });

  it('si la consulta falla lo dice y no anuncia que no hay nada', async () => {
    mount(async (path) => {
      if (path === '/api/v1/approvals') throw new Error('401');
      return { messages: [] };
    });
    expect(await screen.findByText(/No se pudieron consultar las aprobaciones/)).toBeDefined();
    expect(screen.queryByText('Nada pendiente de su decisión')).toBeNull();
  });
});
