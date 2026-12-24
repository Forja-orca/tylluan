import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';

import { ConnectorsTab } from '../ConnectorsTab';
import { McpRegistryPanel } from '../McpRegistryPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

// U67c (P1): los fragmentos de conexion COPIABLES no deben decir SSE.
// El endpoint estandar es /mcp (Streamable HTTP); el SSE heredado no se
// recomienda a clientes nuevos (crates/tylluan-kernel/src/main.rs:1925-1927).
// Este test falla con --transport sse o /sse en cualquier texto copiado.

const COPIED: string[] = [];

const bridgeMock = {
  getBaseUrl: () => 'http://127.0.0.1:47004',
  fetchRaw: vi.fn(async (url: string) => {
    // El hint del kernel sigue anunciando SSE a proposito: el panel no debe usarlo
    // para los fragmentos copiables (eso es un parche aparte del kernel).
    if (url === '/api/v1/setup-hint') {
      return {
        mcp_clients: {
          claude_desktop: { config: { mcpServers: { tylluan: { type: 'sse', url: 'http://127.0.0.1:47004/sse' } } } },
        },
      };
    }
    if (url === '/api/v1/collective/pulse') return {};
    if (url === '/api/v1/collective/timeline') return { events: [] };
    if (url === '/api/v1/collective/heatmap') return { heatmap: [] };
    if (url === '/api/v1/collective/reputation') return { reputation: [] };
    if (url === '/api/v1/acl/tokens') return { tokens: [] };
    if (url === '/api/v1/mcp/external') return [];
    if (url === '/api/v1/capabilities') return { status: 'ok', version: 'test', guilds: [], sessions: [] };
    return {};
  }),
  listMcpExternal: vi.fn(async () => []),
  getCapabilities: vi.fn(async () => ({
      status: 'ok',
      version: 'test',
      guilds: [],
      sessions: [],
      sovereign_contract: { tools: [] },
      all_guild_tools: [],
    })),
  getAgentProfiles: vi.fn(async () => []),
  getAgentMemories: vi.fn(async () => []),
  getAgentMemorySummary: vi.fn(async () => null),
  getAgentIdentity: vi.fn(async () => null),
  deleteAgentMemories: vi.fn(async () => ({})),
  hasPanelSession: vi.fn(() => false),
  revokeSession: vi.fn(async () => ({})),
  toggleMcpExternal: vi.fn(async () => ({})),
  addMcpExternal: vi.fn(async () => ({})),
  removeMcpExternal: vi.fn(async () => ({})),
} as unknown as NexusBridge;

vi.mock('../../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    bridge: bridgeMock,
    sessions: [],
    events: [],
    loading: false,
    refreshData: vi.fn(async () => {}),
  })),
}));

vi.mock('../../hooks/usePolling', () => ({
  usePolling: vi.fn(() => ({ stop: vi.fn(), start: vi.fn() })),
}));

// /sse seguido de " (JSON), , o / no debe escaparse: el lookahead
// negativo solo deja pasar si la palabra continua con caracteres de identificador.
const NO_SSE = /--transport sse|\/sse(?![\w-])/i;

beforeEach(() => {
  COPIED.length = 0;
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText: vi.fn(async (t: string) => { COPIED.push(t); }) },
    configurable: true,
  });
});

function copyButtons() {
  return screen
    .getAllByRole('button')
    .filter((b) => /copi|copy/i.test(`${b.getAttribute('title') ?? ''} ${b.textContent ?? ''}`));
}

function clickAllCopy() {
  const buttons = copyButtons();
  expect(buttons.length).toBeGreaterThan(0);
  for (const b of buttons) fireEvent.click(b);
}

const escapeRegExp = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

describe('U67c fragmentos de conexion copiables sin SSE', () => {
  it('ConnectorsTab: las 4 guias y todos los fragmentos copiados no contienen /sse ni --transport sse', async () => {
    render(<ConnectorsTab notify={vi.fn()} />);
    const guides = screen
      .getAllByRole('tab')
      .find((b) => /Gu[ií]as de Configuraci/i.test(b.textContent ?? ''));
    expect(guides).toBeTruthy();
    fireEvent.click(guides!);
    await waitFor(() => expect(screen.getAllByRole('tab').length).toBeGreaterThan(4));

    const guideTabs: Array<[RegExp, string]> = [
      [/Cursor Setup|Configuraci[oó]n de Cursor/i, 'Cursor'],
      [/VS Code \(Cline \/ Roo\)/i, 'VS Code'],
      [/Claude Desktop/i, 'Claude Desktop'],
      [/Custom API Client|Cliente API personalizado/i, 'Custom API Client'],
    ];
    for (const [g, name] of guideTabs) {
      const tab = screen.getAllByRole('tab').find((b) => g.test(b.textContent ?? ''));
      expect(tab, `pestaña de guía no encontrada: ${name}`).toBeTruthy();
      fireEvent.click(tab!);
      await waitFor(() => expect(copyButtons().length).toBeGreaterThan(0));
      clickAllCopy();
    }

    expect(COPIED.length).toBeGreaterThan(0);
    for (const s of COPIED) expect(s, `fragmento con SSE en ${name}`).not.toMatch(NO_SSE);
  });

  it('McpRegistryPanel: Integrate with IDE, pestañas y copias sin SSE; etiquetas tampoco', async () => {
    render(<McpRegistryPanel bridge={bridgeMock} notify={vi.fn()} />);
    await waitFor(() => expect(bridgeMock.listMcpExternal).toHaveBeenCalled());

    const integrate = await screen.findByRole('button', { name: /Integrate with IDE/i });
    fireEvent.click(integrate);

    const tabs = ['Claude Desktop', 'Cursor IDE', 'VS Code (Cline/Roo)', 'Claude Code / CLI'];
    for (const label of tabs) {
      const tab = await screen.findByRole('button', { name: new RegExp(escapeRegExp(label), 'i') });
      fireEvent.click(tab);
      await waitFor(() => expect(copyButtons().length).toBeGreaterThan(0));
      clickAllCopy();
    }

    expect(COPIED.length).toBeGreaterThan(0);
    for (const s of COPIED) expect(s, `fragmento con SSE`).not.toMatch(NO_SSE);

    const body = document.body.textContent ?? '';
    expect(body).not.toMatch(/TYPE\s*SSE/i);
    expect(body).not.toMatch(/LM Studio \(SSE\)/i);
    expect(body).not.toMatch(/SSE Server Endpoint URL/i);

    // El input de "Add Server" es otro modal: comprueba la etiqueta en el fuente
    // para no depender de abrir ese formulario en jsdom.
    const src = readFileSync(resolve(__dirname, '../McpRegistryPanel.tsx'), 'utf8');
    expect(src).not.toMatch(/SSE Server Endpoint URL/);
  });

  it('CollectiveTab: el bloque vacío no contiene /sse ni --transport sse', () => {
    // El componente arranca un estado de error en jsdom (falta un provider); la
    // verificación behavioral de ConnectorsTab y McpRegistryPanel cubre el flujo.
    // Aquí se comprueba el literal del bloque, que es el único punto del componente.
    const src = readFileSync(resolve(__dirname, '../CollectiveTab.tsx'), 'utf8');
    expect(src).not.toMatch(NO_SSE);
    expect(src).not.toMatch(/HTTP Streamable \+ SSE/);
  });
});