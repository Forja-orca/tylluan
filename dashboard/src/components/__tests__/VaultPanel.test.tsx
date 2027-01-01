import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { VaultPanel } from '../VaultPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

const folder = {
  id: 7,
  name: 'proyecto',
  path: '/srv/proyecto',
  last_scan: null,
  scanning: false,
  files: 3,
  name_only: 1,
  excluded_secrets: 2,
  notice: null,
};

function bridgeWith(initial: (typeof folder)[]) {
  let folders = initial;
  const fetchRaw = vi.fn(async (url: string, options: RequestInit = {}) => {
    if (options.method === 'POST' && url === '/api/v1/vault/folders') {
      folders = [folder];
      return { folder };
    }
    if (options.method === 'DELETE') {
      folders = [];
      return { removed: 7 };
    }
    return { folders };
  });
  return { fetchRaw, bridge: { fetchRaw } as unknown as NexusBridge };
}

describe('VaultPanel', () => {
  afterEach(() => vi.restoreAllMocks());

  it('añade una carpeta y la muestra con sus cifras', async () => {
    const { fetchRaw, bridge } = bridgeWith([]);
    render(<VaultPanel bridge={bridge} notify={vi.fn()} />);
    await screen.findByText('Todavía no hay carpetas.');
    fireEvent.change(screen.getByLabelText('Ruta completa de la carpeta'), { target: { value: ' /srv/proyecto ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Añadir carpeta' }));
    await screen.findByText('/srv/proyecto');
    expect(screen.getByText(/3 ficheros · 1 solo por nombre · 2 secretos fuera/)).toBeTruthy();
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/vault/folders', {
      method: 'POST',
      body: JSON.stringify({ path: '/srv/proyecto' }),
    });
  });

  it('quita la carpeta solo si el operador lo confirma', async () => {
    const { fetchRaw, bridge } = bridgeWith([folder]);
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
    render(<VaultPanel bridge={bridge} notify={vi.fn()} />);
    const button = await screen.findByRole('button', { name: 'Quitar /srv/proyecto' });
    fireEvent.click(button);
    expect(fetchRaw.mock.calls.some(([, o]) => o?.method === 'DELETE')).toBe(false);
    confirm.mockReturnValue(true);
    fireEvent.click(button);
    await waitFor(() => expect(screen.getByText('Todavía no hay carpetas.')).toBeTruthy());
    expect(fetchRaw).toHaveBeenCalledWith('/api/v1/vault/folders/7', { method: 'DELETE' });
  });

  it('enseña el error del kernel en vez de callarlo', async () => {
    const bridge = {
      fetchRaw: vi.fn(async () => {
        throw new Error('HTTP Error: 403');
      }),
    } as unknown as NexusBridge;
    render(<VaultPanel bridge={bridge} notify={vi.fn()} />);
    expect((await screen.findByRole('alert')).textContent).toContain('HTTP Error: 403');
  });
});
