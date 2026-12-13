// U-UI-I18N-FEDERACION (ronin-2, TL T7109): la pantalla Federation habla ES/EN.
// Cubre las 40 claves federacion.* del catalogo v3 de qwen y 6 claves delta de estados de error.
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import es from '../i18n/es.json';
import en from '../i18n/en.json';
import { useT } from '../i18n';
import { FederationTab } from '../components/FederationTab';
import type { NexusBridge } from '../lib/nexus-bridge';

vi.mock('../hooks/usePolling', () => ({
  usePolling: () => undefined,
}));

function bridge403(): NexusBridge {
  const fetchRaw = vi.fn().mockImplementation((url: string) => {
    if (url === '/api/v1/mesh/peers') return Promise.reject(new Error('HTTP 403 Forbidden'));
    if (url === '/api/v1/federation/nodes') return Promise.reject(new Error('HTTP 403 Forbidden: Operator credential required'));
    if (url === '/api/v1/federation/peers') return Promise.resolve([]);
    if (url === '/api/v1/federation/sharing') return Promise.resolve(null);
    return Promise.resolve({});
  });
  return {
    fetchRaw,
    listPeers: vi.fn().mockResolvedValue([]),
    listFederationPeers: vi.fn().mockResolvedValue([]),
    getFederationStatus: vi.fn().mockResolvedValue({ enabled: false, peers_count: 0 }),
  } as unknown as NexusBridge;
}

function Changer() {
  const { setLang } = useT();
  return (
    <>
      <button type="button" onClick={() => setLang('es')}>ES</button>
      <button type="button" onClick={() => setLang('en')}>EN</button>
    </>
  );
}

const renderTab = () => render(<><Changer /><FederationTab bridge={bridge403()} notify={vi.fn()} /></>);

describe('U-UI-I18N-FEDERACION (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
  });

  it('en ES muestra los literales originales en espanol', async () => {
    renderTab();
    fireEvent.click(screen.getByText('ES'));
    await waitFor(() => {
      expect(screen.getAllByText(es['federation.mesh.credential_error']).length).toBeGreaterThanOrEqual(2);
    });
    expect(screen.getByText(es['federacion.mesh.error_credencial_token'])).toBeInTheDocument();
    expect(screen.queryByText(en['federation.mesh.credential_error'])).toBeNull();
    expect(screen.queryByText(en['federacion.mesh.error_credencial_token'])).toBeNull();
  });

  it('en EN no queda espanol en los errores de Federation', async () => {
    renderTab();
    await waitFor(() => {
      expect(screen.getAllByText(es['federation.mesh.credential_error']).length).toBeGreaterThanOrEqual(2);
    });
    fireEvent.click(screen.getByText('EN'));
    await waitFor(() => {
      expect(screen.getAllByText(en['federation.mesh.credential_error']).length).toBeGreaterThanOrEqual(2);
    });
    expect(screen.getByText(en['federacion.mesh.error_credencial_token'])).toBeInTheDocument();
    expect(screen.getByText(en['federacion.nodos.error_credencial_token'])).toBeInTheDocument();
    expect(screen.queryByText(es['federation.mesh.credential_error'])).toBeNull();
    expect(screen.queryByText(es['federacion.mesh.error_credencial_token'])).toBeNull();
    expect(screen.queryByText(es['federacion.nodos.error_credencial_token'])).toBeNull();
  });

  it('el catalogo federacion.* esta completo y con paridad ES/EN', () => {
    const enDict = en as Record<string, string>;
    const keys = Object.keys(es).filter((k) => k.startsWith('federation.'));
    expect(keys.length).toBeGreaterThanOrEqual(40);
    for (const k of keys) {
      expect(enDict[k], k).toBeTruthy();
      expect(typeof enDict[k], k).toBe('string');
    }
    expect(es['federation.mesh.credential_error']).toBe('Requiere credencial de operador (HTTP 403)');
    expect(en['federation.mesh.credential_error']).toBe('Requires operator credential (HTTP 403)');
    expect(en['federacion.mesh.error_cancelado']).toContain('cancelled by the user');
    expect(en['federacion.nodos.error_timeout']).toContain('federation/nodes query exceeded');
  });
});
