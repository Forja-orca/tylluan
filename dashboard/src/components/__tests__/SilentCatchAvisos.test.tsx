import { render, screen, fireEvent } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import React from 'react';

// useNexus se reexporta desde @tylluan/ui-core (hooks/useNexus.ts). Se mockea el
// reexport local para controlar lo que devuelve el hook sin provider; el estado es
// mutable por prueba (nexusState).
const nexusState: {
  bridge: unknown;
  events: unknown[];
  agentProfiles: unknown;
  guilds: unknown[];
} = { bridge: null, events: [], agentProfiles: null, guilds: [] };
vi.mock('../../hooks/useNexus', () => ({
  useNexus: () => nexusState,
}));

import { ColoquioTab } from '../ColoquioTab';
import { HomeostasisWidget } from '../HomeostasisWidget';
import { OverviewTab } from '../OverviewTab';
import { IngestPanel } from '../IngestPanel';
import { HomeTab } from '../HomeTab';
import { InteroceptionTab } from '../InteroceptionTab';

const CH = { channel_id: 'general', name: 'general', created_at: 0, message_count: 0, last_turn: 0 };

// NexusBridge se reexporta desde @tylluan/ui-core (sin dist en el baseline; el
// error TS2305 de ese import es preexistente en decenas de tests). Se devuelve
// never para no arrastrarlo en este fichero.
const bridgeOf = (methods: Record<string, unknown>): never => methods as never;

// 5b.2-a (p5b): «Errores mudos» — catch {} en ColoquioTab, OverviewTab, IngestPanel,
// HomeostasisWidget, InteroceptionTab, y coloquio solo-console en
// HomeTab. Cada fallo debe dejar un aviso visible (role="alert"), no silencio.

describe('5b.2-a — cada error mudo deja aviso visible', () => {
  it('ColoquioTab: un hilo que falla muestra aviso (no silencio)', async () => {
    nexusState.events = [];
    render(
      <ColoquioTab
        bridge={bridgeOf({
          getColoquioChannels: vi.fn().mockResolvedValue({ channels: [CH] }),
          getColoquioThread: vi.fn().mockRejectedValue(new Error('boom')),
          getColoquioUnread: vi.fn().mockResolvedValue({ channels: [] }),
          postColoquioTyping: vi.fn().mockResolvedValue({}),
        })}
        initialChannels={[CH]}
      />,
    );
    const alert = await screen.findByRole('alert', {}, { timeout: 5000 });
    expect(alert.textContent).toMatch(/hilo/i);
  });

  it('ColoquioTab: un envio que falla muestra aviso', async () => {
    nexusState.events = [];
    render(
      <ColoquioTab
        bridge={bridgeOf({
          getColoquioChannels: vi.fn().mockResolvedValue({ channels: [CH] }),
          getColoquioThread: vi.fn().mockResolvedValue({ messages: [] }),
          getColoquioUnread: vi.fn().mockResolvedValue({ channels: [] }),
          postColoquioMessage: vi.fn().mockRejectedValue(new Error('boom')),
          postColoquioTyping: vi.fn().mockResolvedValue({}),
        })}
        initialChannels={[CH]}
      />,
    );
    const ta = await screen.findByPlaceholderText(/Escriba un mensaje/);
    fireEvent.change(ta, { target: { value: 'hola' } });
    fireEvent.click(screen.getByRole('button', { name: /Enviar mensaje/i }));
    const alert = await screen.findByRole('alert', {}, { timeout: 5000 });
    expect(alert.textContent).toMatch(/enviar/i);
  });

  it('HomeostasisWidget: la salud que falla muestra aviso', async () => {
    render(
      <HomeostasisWidget
        bridge={bridgeOf({ health_detailed: vi.fn().mockRejectedValue(new Error('boom')) })}
      />,
    );
    expect(await screen.findByRole('alert', {}, { timeout: 5000 })).toBeDefined();
  });

  it('OverviewTab: las fuentes del resumen que fallan muestran aviso', async () => {
    render(
      <OverviewTab
        bridge={bridgeOf({
          getBlackboard: vi.fn().mockRejectedValue(new Error('boom')),
          getCollectivePulse: vi.fn().mockRejectedValue(new Error('boom')),
          getInteroception: vi.fn().mockRejectedValue(new Error('boom')),
          fetchRaw: vi.fn().mockResolvedValue({}),
        })}
        goldenSignals={null}
        guildsUtilization={null}
        memoryRetention={null}
        sloSummary={null}
        guilds={[]}
        approvals={[]}
        events={[]}
        memoryStats={{ node_count: 5 } as never}
        healthDetailed={null}
        sysStatus={null as never}
        notify={vi.fn()}
        refreshData={vi.fn()}
        online
      />,
    );
    expect(await screen.findByRole('alert', {}, { timeout: 5000 })).toBeDefined();
  });

  it('IngestPanel: una respuesta de URL ilegable muestra aviso', async () => {
    render(
      <IngestPanel
        bridge={bridgeOf({
          ingestUrl: vi.fn().mockResolvedValue({ response: 'texto sin json' }),
          getRecentNodes: vi.fn().mockResolvedValue([]),
        })}
        notify={vi.fn()}
        onIngestComplete={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Ingesta de Conocimiento/i }));
    fireEvent.click(screen.getByRole('tab', { name: /Enlace URL/i }));
    fireEvent.change(screen.getByPlaceholderText('https://ejemplo.com/articulo'), {
      target: { value: 'http://ejemplo.com' },
    });
    fireEvent.click(screen.getByRole('button', { name: /^Ingestar$/ }));
    expect(await screen.findByRole('alert', {}, { timeout: 5000 })).toBeDefined();
  });

  it('HomeTab: el coloquio que falla muestra aviso', async () => {
    const fetchRaw = vi.fn(async (path: string) =>
      path === '/api/v1/approvals' ? { approvals: [{}, {}] } : Promise.reject(new Error('boom')),
    );
    render(
      <HomeTab bridge={{ fetchRaw } as never} online contradictions={0} healthDetailed={null} onOpen={vi.fn()} />,
    );
    const alert = await screen.findByRole('alert', {}, { timeout: 5000 });
    expect(alert.textContent).toMatch(/coloquio/i);
  });

  it('InteroceptionTab: la memoria que falla muestra aviso (ForestStatus)', async () => {
    nexusState.bridge = bridgeOf({
      getMemoryStats: vi.fn().mockRejectedValue(new Error('boom')),
      getAgentProfiles: vi.fn().mockResolvedValue([]),
      getHormones: vi.fn().mockResolvedValue({}),
    });
    nexusState.guilds = [];
    render(<InteroceptionTab interoception={null} memoryStats={null} />);
    expect(await screen.findByRole('alert', {}, { timeout: 5000 })).toBeDefined();
    nexusState.bridge = null;
  });
});