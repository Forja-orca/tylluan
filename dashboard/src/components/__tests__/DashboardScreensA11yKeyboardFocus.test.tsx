import { fireEvent, render, screen } from '@testing-library/react';
import React from 'react';
import { describe, expect, it, vi } from 'vitest';
import { VisualControlRoom } from '../VisualControlRoom';
import { MemoryConsolidated } from '../MemoryConsolidated';
import { InferenceSettingsPanel } from '../settings/InferenceSettingsPanel';
import { MaintenanceTab } from '../MaintenanceTab';
import type { NexusBridge } from '../../lib/nexus-bridge';
import { SettingsTab } from '../SettingsTab';
import { IngestPanel } from '../IngestPanel';

vi.mock('../../hooks/useNexus', () => ({
  useNexus: () => ({
    bridge: {
      fetchRaw: vi.fn().mockResolvedValue({}),
      getCapabilities: vi.fn().mockResolvedValue({
        sovereign_contract: { tools: [] },
        guilds: [],
        all_guild_tools: [],
        mcp: { prompts: [], resources: [] },
        sessions: [],
      }),
      revokeSession: vi.fn().mockResolvedValue({}),
      getBaseUrl: () => 'http://127.0.0.1:47004',
    },
    sessions: [],
    loading: false,
    refreshData: vi.fn(),
    events: [],
    sysStatus: {},
  }),
}));

vi.mock('../hooks/useNexus', () => ({
  useNexus: () => ({
    bridge: {
      fetchRaw: vi.fn().mockResolvedValue({}),
      getCapabilities: vi.fn().mockResolvedValue({
        sovereign_contract: { tools: [] },
        guilds: [],
        all_guild_tools: [],
        mcp: { prompts: [], resources: [] },
        sessions: [],
      }),
      revokeSession: vi.fn().mockResolvedValue({}),
      getBaseUrl: () => 'http://127.0.0.1:47004',
    },
    sessions: [],
    loading: false,
    refreshData: vi.fn(),
    events: [],
    sysStatus: {},
  }),
}));

vi.mock('../../hooks/usePolling', () => ({
  usePolling: () => undefined,
}));

vi.mock('../hooks/usePolling', () => ({
  usePolling: () => undefined,
}));


describe('Dashboard Screens — Keyboard & Focus Accessibility (AG-27)', () => {
  describe('VisualControlRoom Tablist Keyboard Navigation', () => {
    it('supports ArrowRight, ArrowLeft, Home, and End across view tabs', () => {
      render(<VisualControlRoom bridge={null} online={false} />);

      const tablist = screen.getByRole('tablist', { name: /vistas de la sala de control visual/i });
      expect(tablist).toBeInTheDocument();

      const ringsTab = screen.getByRole('tab', { name: /1\. anillos de estado/i });
      const heatmapTab = screen.getByRole('tab', { name: /2\. mapa de calor/i });

      expect(ringsTab).toHaveAttribute('aria-selected', 'true');
      expect(ringsTab).toHaveAttribute('tabIndex', '0');
      expect(heatmapTab).toHaveAttribute('aria-selected', 'false');
      expect(heatmapTab).toHaveAttribute('tabIndex', '-1');

      // ArrowRight: rings -> heatmap
      ringsTab.focus();
      fireEvent.keyDown(ringsTab, { key: 'ArrowRight' });
      expect(heatmapTab).toHaveAttribute('aria-selected', 'true');
      expect(heatmapTab).toHaveAttribute('tabIndex', '0');
      expect(document.activeElement).toBe(heatmapTab);

      // ArrowLeft: heatmap -> rings
      fireEvent.keyDown(heatmapTab, { key: 'ArrowLeft' });
      expect(ringsTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(ringsTab);

      // End: jump to last tab (heatmap)
      fireEvent.keyDown(ringsTab, { key: 'End' });
      expect(heatmapTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(heatmapTab);

      // Home: jump to first tab (rings)
      fireEvent.keyDown(heatmapTab, { key: 'Home' });
      expect(ringsTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(ringsTab);
    });
  });

  describe('MemoryConsolidated Tablist Keyboard Navigation', () => {
    it('supports ArrowRight, ArrowLeft, Home, and End across SilvaDB memory tabs', () => {
      render(
        <MemoryConsolidated
          bridge={null}
          notify={vi.fn()}
          memoryStats={null}
        />
      );

      const tablist = screen.getByRole('tablist', { name: /vistas de memoria silvadb/i });
      expect(tablist).toBeInTheDocument();

      const graphTab = screen.getByRole('tab', { name: /grafo de conocimiento/i });
      const nodesTab = screen.getByRole('tab', { name: /nodos de la flota/i });
      const contradictionsTab = screen.getByRole('tab', { name: /contradicciones cognitivas/i });

      expect(graphTab).toHaveAttribute('aria-selected', 'true');
      expect(graphTab).toHaveAttribute('tabIndex', '0');

      // ArrowRight: graph -> nodes
      graphTab.focus();
      fireEvent.keyDown(graphTab, { key: 'ArrowRight' });
      expect(nodesTab).toHaveAttribute('aria-selected', 'true');
      expect(nodesTab).toHaveAttribute('tabIndex', '0');
      expect(document.activeElement).toBe(nodesTab);

      // ArrowRight: nodes -> contradictions
      fireEvent.keyDown(nodesTab, { key: 'ArrowRight' });
      expect(contradictionsTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(contradictionsTab);

      // Home: jump back to graph
      fireEvent.keyDown(contradictionsTab, { key: 'Home' });
      expect(graphTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(graphTab);
    });
  });

  describe('InferenceSettingsPanel Accessibility & Presets', () => {
    it('supports selecting generation presets and accessible controls', async () => {
      const mockBridge = {
        fetchRaw: vi.fn().mockImplementation((url: string) => {
          if (url === '/api/v1/config') return Promise.resolve({ inference: { device: 'cpu' } });
          if (url === '/api/v1/config/schema') return Promise.resolve({ fields: [] });
          if (url === '/api/v1/models') return Promise.resolve({ detected_local_models: [] });
          if (url === '/api/v1/inference/points') return Promise.resolve({ points: {} });
          if (url === '/api/v1/external-providers') return Promise.resolve([]);
          return Promise.resolve({});
        }),
      };
      render(<InferenceSettingsPanel bridge={mockBridge as unknown as NexusBridge} notify={vi.fn()} />);

      const heading = await screen.findByRole('heading', { name: /Configuración de Inferencia & Modelos/i });
      expect(heading).toBeInTheDocument();

      const accordionBtn = screen.getByRole('button', { name: /Ajustes Avanzados & Motor de Inferencia/i });
      fireEvent.click(accordionBtn);

      const deviceSelect = screen.getByLabelText(/Dispositivo de Aceleración/i);
      deviceSelect.focus();
      expect(document.activeElement).toBe(deviceSelect);

      const threadsInput = screen.getByLabelText(/Hilos Máximos de Inferencia/i);
      threadsInput.focus();
      expect(document.activeElement).toBe(threadsInput);
      fireEvent.change(threadsInput, { target: { value: '8' } });
      expect((threadsInput as HTMLInputElement).value).toBe('8');
    });
  });

  describe('SettingsTab Tablist Navigation', () => {
    it('supports Arrow navigation and focus rings across the settings tabs (human modes first)', () => {
      const mockOpenAuth = vi.fn();
      render(
        <SettingsTab
          bridge={null}
          notify={vi.fn()}
          onOpenAuthModal={mockOpenAuth}
        />
      );

      const tablist = screen.getByRole('tablist', { name: /secciones de ajustes/i });
      expect(tablist).toBeInTheDocument();

      const modesTab = screen.getByRole('tab', { name: /^modos$/i });
      const generalTab = screen.getByRole('tab', { name: /^general$/i });
      const inferenceTab = screen.getByRole('tab', { name: /^inferencia$/i });
      const securityTab = screen.getByRole('tab', { name: /^seguridad$/i });
      const permissionsTab = screen.getByRole('tab', { name: /^permisos$/i });
      const connectorsTab = screen.getByRole('tab', { name: /^conectores$/i });
      const maintenanceTab = screen.getByRole('tab', { name: /^mantenimiento$/i });

      // La capa humana manda: Modos es la pestana por defecto.
      expect(modesTab).toHaveAttribute('aria-selected', 'true');

      // ArrowRight switches to general (technical tabs stay reachable)
      modesTab.focus();
      fireEvent.keyDown(modesTab, { key: 'ArrowRight' });
      expect(generalTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(generalTab);

      // ArrowRight switches to inference
      generalTab.focus();
      fireEvent.keyDown(generalTab, { key: 'ArrowRight' });
      expect(inferenceTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(inferenceTab);

      // ArrowRight switches to security
      fireEvent.keyDown(inferenceTab, { key: 'ArrowRight' });
      expect(securityTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(securityTab);

      // ArrowRight switches to permissions (operator switches, lote 59)
      fireEvent.keyDown(securityTab, { key: 'ArrowRight' });
      expect(permissionsTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(permissionsTab);

      // ArrowRight switches to connectors
      fireEvent.keyDown(permissionsTab, { key: 'ArrowRight' });
      expect(connectorsTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(connectorsTab);

      // End switches to the last section: Detalle técnico
      const technicalTab = screen.getByRole('tab', { name: /^detalle técnico$/i });
      fireEvent.keyDown(connectorsTab, { key: 'End' });
      expect(technicalTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(technicalTab);

      fireEvent.keyDown(technicalTab, { key: 'ArrowLeft' });
      expect(maintenanceTab).toHaveAttribute('aria-selected', 'true');

      // Home switches to modes (human layer first)
      fireEvent.keyDown(maintenanceTab, { key: 'Home' });
      expect(modesTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(modesTab);

      // Configurar Token button has focus-visible ring
      const tokenBtn = screen.getByRole('button', { name: /configurar token/i });
      expect(tokenBtn.className).toContain('focus-visible:ring-2');
    });
  });

  describe('IngestPanel Collapsible, Modes & Keyboard Upload', () => {
    it('collapses on Escape key returning focus to toggle button', () => {
      render(
        <IngestPanel
          bridge={null}
          notify={vi.fn()}
        />
      );

      const toggleBtn = screen.getByRole('button', { name: /ingesta de conocimiento en silvadb/i });
      expect(toggleBtn).toHaveAttribute('aria-expanded', 'false');

      // Open panel
      fireEvent.click(toggleBtn);
      expect(toggleBtn).toHaveAttribute('aria-expanded', 'true');
      expect(screen.getByRole('tablist', { name: /modo de ingesta/i })).toBeInTheDocument();

      // Press Escape inside panel
      const textarea = screen.getByPlaceholderText(/pegue texto, hechos o conocimiento/i);
      textarea.focus();
      fireEvent.keyDown(textarea, { key: 'Escape' });

      // Panel collapses and focus returns to toggle button
      expect(toggleBtn).toHaveAttribute('aria-expanded', 'false');
      expect(document.activeElement).toBe(toggleBtn);
    });

    it('supports arrow navigation across Ingest modes (Texto, Enlace URL, Archivo)', () => {
      render(
        <IngestPanel
          bridge={null}
          notify={vi.fn()}
        />
      );

      const toggleBtn = screen.getByRole('button', { name: /ingesta de conocimiento en silvadb/i });
      fireEvent.click(toggleBtn);

      const textTab = screen.getByRole('tab', { name: /texto/i });
      const urlTab = screen.getByRole('tab', { name: /enlace url/i });
      const fileTab = screen.getByRole('tab', { name: /archivo/i });

      expect(textTab).toHaveAttribute('aria-selected', 'true');

      // ArrowRight: text -> url
      textTab.focus();
      fireEvent.keyDown(textTab, { key: 'ArrowRight' });
      expect(urlTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(urlTab);

      // ArrowRight: url -> file
      fireEvent.keyDown(urlTab, { key: 'ArrowRight' });
      expect(fileTab).toHaveAttribute('aria-selected', 'true');
      expect(document.activeElement).toBe(fileTab);

      // File dropzone is keyboard-focusable with role="button" and tabindex="0"
      const dropzone = screen.getByRole('button', { name: /cargar archivo para ingesta/i });
      expect(dropzone).toHaveAttribute('tabIndex', '0');
      expect(dropzone.className).toContain('focus-visible:ring-2');
    });
  });

  describe('MaintenanceTab Keyboard & Focus Accessibility (AG-23)', () => {
    it('garantiza anillos de foco visible en botones de acción y campos numéricos', async () => {
      const mockBridge = {
        fetchRaw: vi.fn().mockImplementation((url: string) => {
          if (url === '/api/v1/config') {
            return Promise.resolve({
              memory: { background_concurrency: 2, background_max_wait_secs: 60 },
              logging: { max_file_size_mb: 50, max_files: 5 },
            });
          }
          return Promise.resolve({});
        }),
        maintenance_status: vi.fn().mockResolvedValue({
          status: 'ok',
          brain_size_bytes: 1048576,
          brain_size_human: '1.00 MB',
          last_export: '2026-11-03 10:00:00',
          storage_mode: 'SQLite WAL',
          node_count: 10,
          edge_count: 20,
        }),
        probe: vi.fn().mockResolvedValue({ kernel_version: '0.17.2', port: 47004, detected_dialect: 'standard' }),
        getMetricsHistory: vi.fn().mockResolvedValue({ snapshots: [] }),
      };

      render(<MaintenanceTab bridge={mockBridge as unknown as NexusBridge} notify={vi.fn()} />);

      // Botón Actualizar Estado
      const refreshBtn = screen.getByRole('button', { name: /actualizar estado/i });
      expect(refreshBtn.className).toContain('focus-visible:ring-2');
      refreshBtn.focus();
      expect(document.activeElement).toBe(refreshBtn);

      // Botones de acciones soberanas (Checkpoint, Decaimiento FSRS)
      const syncBtn = screen.getByRole('button', { name: /ejecutar checkpoint/i });
      expect(syncBtn.className).toContain('focus-visible:ring-2');
      syncBtn.focus();
      expect(document.activeElement).toBe(syncBtn);

      const fsrsBtn = screen.getByRole('button', { name: /aplicar fsrs/i });
      expect(fsrsBtn.className).toContain('focus-visible:ring-2');

      // Campos numéricos de configuración
      const bgConcurrencyInput = screen.getByLabelText(/hilos de fondo/i);
      expect(bgConcurrencyInput.className).toContain('focus:ring-2');
      bgConcurrencyInput.focus();
      expect(document.activeElement).toBe(bgConcurrencyInput);
    });
  });
});
