import { render, screen, waitFor, fireEvent } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import React from 'react';
import { OperatorPermissionsPanel } from '../settings/OperatorPermissionsPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

function createMockBridge(
  fetchRawImpl?: (url: string, opts?: Record<string, unknown>) => Promise<unknown>
): NexusBridge {
  return {
    fetchRaw: fetchRawImpl || vi.fn().mockResolvedValue({ peers: [] }),
  } as unknown as NexusBridge;
}

const peersConPeligro = {
  peers: [
    {
      name: 'peer-x',
      approved: true,
      permissions: { sync_spaces: [], dispatch_allow: ['bash.execute', 'git.status'] },
    },
  ],
};

describe('OperatorPermissionsPanel (U-PANEL-PERMISOS-OPERADOR, decision TL T7657)', () => {
  it('sin permiso (modo operador apagado por defecto) NO muestra el control activo de edicion', async () => {
    const bridge = createMockBridge(vi.fn().mockResolvedValue(peersConPeligro));
    render(<OperatorPermissionsPanel bridge={bridge} notify={vi.fn()} />);
    await waitFor(() => expect(screen.getByTestId('peer-peer-x')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: /(editar permisos|edit permissions)/i })).toBeNull();
    expect(screen.queryByLabelText(/permisos de/i)).toBeNull();
  });

  it('muestra el aviso de familia peligrosa cuando un peer tiene dispatch_allow de bash/filesystem/code', async () => {
    const bridge = createMockBridge(vi.fn().mockResolvedValue(peersConPeligro));
    render(<OperatorPermissionsPanel bridge={bridge} notify={vi.fn()} />);
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent(/(familia peligrosa|dangerous-family)/i));
  });

  it('el modo operador es reversible: al encenderlo aparece el control activo y al apagarlo desaparece', async () => {
    const bridge = createMockBridge(vi.fn().mockResolvedValue(peersConPeligro));
    render(<OperatorPermissionsPanel bridge={bridge} notify={vi.fn()} />);
    await waitFor(() => expect(screen.getByTestId('peer-peer-x')).toBeInTheDocument());
    fireEvent.click(screen.getByTestId('operator-mode-switch'));
    await waitFor(() => expect(screen.getByRole('button', { name: /(editar permisos|edit permissions)/i })).toBeInTheDocument());
    expect(screen.getByRole('alert')).toHaveTextContent(/(aviso|warning)/i);
    fireEvent.click(screen.getByTestId('operator-mode-switch'));
    await waitFor(() => expect(screen.queryByRole('button', { name: /(editar permisos|edit permissions)/i })).toBeNull());
  });
});
