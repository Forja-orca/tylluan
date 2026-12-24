// HERDR-F1: pestana «Equipo y workflows», interruptor de Herdr apagado por
// defecto con control en pantalla, y presencia de panel separada de la
// disponibilidad (un panel idle no pinta «disponible»).
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import es from '../i18n/es.json';
import en from '../i18n/en.json';
import { useT } from '../i18n';
import { RuntimeTab } from '../components/runtime/RuntimeTab';

function Changer() {
  const { setLang } = useT();
  return <button type="button" onClick={() => setLang('es')}>ES</button>;
}

const posts = [{ post_id: 'p1', kind: 'TL', label: 'TL lead', card_id: null }];

function monta(fetchRaw: ReturnType<typeof vi.fn>) {
  render(
    <>
      <Changer />
      <RuntimeTab bridge={{ fetchRaw } as never} />
    </>
  );
  fireEvent.click(screen.getByText('ES'));
}

describe('HERDR-F1 presencia en Equipo y workflows', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('la pestana se llama Equipo y workflows en es y Team and workflows en en', () => {
    expect(es['app.tabs.runtime']).toBe('Equipo y workflows');
    expect(en['app.tabs.runtime']).toBe('Team and workflows');
    for (const clave of [
      'runtime.herdr.title', 'runtime.herdr.switch_label', 'runtime.herdr.presence_note',
      'runtime.herdr.state_idle', 'runtime.herdr.availability_unknown',
    ] as const) {
      expect(es[clave]).toBeTruthy();
      expect(en[clave]).toBeTruthy();
    }
  });

  it('apagado por defecto: interruptor en pantalla sin marcar y presencia desconocida', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve(posts);
      if (url === '/api/v1/agent-cards') return Promise.resolve([]);
      if (url === '/api/v1/runtime/herdr/presence')
        return Promise.resolve({ enabled: false, status: 'disabled', panels: [] });
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByTestId('runtime-herdr-disabled')).toBeInTheDocument());
    const interruptor = screen.getByTestId('runtime-herdr-switch') as HTMLInputElement;
    expect(interruptor.checked).toBe(false);
    expect(screen.getByText(es['runtime.herdr.switch_label'])).toBeInTheDocument();
  });

  it('panel idle es presencia, no disponibilidad', async () => {
    const fetchRaw = vi.fn((url: string) => {
      if (url === '/api/v1/runtime/posts') return Promise.resolve(posts);
      if (url === '/api/v1/agent-cards') return Promise.resolve([]);
      if (url === '/api/v1/runtime/herdr/presence')
        return Promise.resolve({
          enabled: true,
          status: 'ok',
          panels: [{
            pane_id: 'w1:p1', workspace_id: 'w1', tab_id: 'w1:t1', harness: 'claude',
            agent_name: 'revisor', presence: 'idle',
            availability: 'unknown', availability_source: 'not_declared',
          }],
        });
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByTestId('runtime-herdr-table')).toBeInTheDocument());
    expect(screen.getByText(es['runtime.herdr.state_idle'])).toBeInTheDocument();
    expect(screen.getByText(es['runtime.herdr.availability_unknown'])).toBeInTheDocument();
    expect(screen.getByText(es['runtime.herdr.presence_note'])).toBeInTheDocument();
  });

  it('encender el interruptor escribe herdr.enabled con etag de validate', async () => {
    const llamadas: Array<[string, RequestInit | undefined]> = [];
    let encendido = false;
    const fetchRaw = vi.fn((url: string, init?: RequestInit) => {
      llamadas.push([url, init]);
      if (url === '/api/v1/runtime/posts') return Promise.resolve(posts);
      if (url === '/api/v1/agent-cards') return Promise.resolve([]);
      if (url === '/api/v1/runtime/herdr/presence')
        return Promise.resolve(
          encendido
            ? { enabled: true, status: 'unreachable', panels: [] }
            : { enabled: false, status: 'disabled', panels: [] }
        );
      if (url === '/api/v1/config/validate') return Promise.resolve({ ok: true, etag: 'abc123' });
      if (url === '/api/v1/config/edit') {
        encendido = true;
        return Promise.resolve({ ok: true });
      }
      return Promise.resolve({});
    });
    monta(fetchRaw);
    await waitFor(() => expect(screen.getByTestId('runtime-herdr-disabled')).toBeInTheDocument());
    fireEvent.click(screen.getByTestId('runtime-herdr-switch'));
    await waitFor(() => expect(screen.getByTestId('runtime-herdr-unreachable')).toBeInTheDocument());
    const edit = llamadas.find(([url]) => url === '/api/v1/config/edit');
    expect(edit).toBeTruthy();
    const cuerpo = JSON.parse(String(edit?.[1]?.body));
    expect(cuerpo.etag).toBe('abc123');
    expect(cuerpo.edits).toEqual([{ key: 'herdr.enabled', value: true }]);
  });
});
