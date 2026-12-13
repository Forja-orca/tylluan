// U-UI-I18N-CONNECTORS (ronin-2, TL T7075): la pantalla Conectores habla ES/EN.
// Cubre el catalogo v3 de qwen (conectores.*) y los huecos de fragmentos que el v3 no inventario.
import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import es from '../i18n/es.json';
import en from '../i18n/en.json';
import { useT } from '../i18n';
import { ConnectorsTab } from '../components/ConnectorsTab';
import type { NexusBridge } from '../lib/nexus-bridge';

vi.mock('../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    bridge: {
      getCapabilities: vi.fn(async () => ({
        status: 'ok', version: 'test', sovereign_contract: { tools: [] }, guilds: [],
        all_guild_tools: [], mcp: { prompts: [], resources: [] }, sessions: [],
      })),
      fetchRaw: vi.fn(async () => ({ tokens: [] })),
      getBaseUrl: () => 'http://127.0.0.1:47004',
      revokeSession: vi.fn(async () => ({})),
    } as unknown as NexusBridge,
    sessions: [], loading: false, refreshData: vi.fn(async () => {}),
  })),
}));

function Changer() {
  const { setLang } = useT();
  return (
    <>
      <button type="button" onClick={() => setLang('es')}>ES</button>
      <button type="button" onClick={() => setLang('en')}>EN</button>
    </>
  );
}

const renderTab = () => render(<><Changer /><ConnectorsTab notify={vi.fn()} /></>);

describe('U-UI-I18N-CONNECTORS (ronin-2)', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
  });

  it('en ES muestra los textos en espanol', () => {
    renderTab();
    fireEvent.click(screen.getByText('ES'));
    expect(screen.getByText(es['conectores.header.titulo'])).toBeInTheDocument();
    expect(screen.getByText(es['conectores.sesiones.titulo'])).toBeInTheDocument();
    expect(screen.getByText(es['conectores.sesiones.vacio'])).toBeInTheDocument();
    expect(screen.queryByText(en['conectores.sesiones.titulo'])).toBeNull();
  });

  it('en EN no queda espanol en la pantalla Conectores', () => {
    renderTab();
    fireEvent.click(screen.getByText('EN'));
    expect(screen.getByText(en['conectores.header.titulo'])).toBeInTheDocument();
    expect(screen.getByText(en['conectores.sesiones.titulo'])).toBeInTheDocument();
    expect(screen.getByText(en['conectores.sesiones.vacio'])).toBeInTheDocument();
    expect(screen.getByText(en['conectores.sesiones.vacio_desc'])).toBeInTheDocument();
    expect(screen.queryByText(es['conectores.sesiones.titulo'])).toBeNull();
    expect(screen.queryByText(es['conectores.sesiones.vacio_desc'])).toBeNull();
  });

  it('el catalogo conectores.* esta completo y con paridad ES/EN', () => {
    const enDict = en as Record<string, string>;
    const keys = Object.keys(es).filter((k) => k.startsWith('conectores.'));
    expect(keys.length).toBeGreaterThanOrEqual(95);
    for (const k of keys) {
      expect(enDict[k], k).toBeTruthy();
      expect(typeof enDict[k], k).toBe('string');
    }
    expect(en['conectores.guias.cursor_desc_fragmento2']).toContain('load it directly');
    expect(en['conectores.mcp.servidor_activo']).toBe('Active server (retained)');
  });
});
