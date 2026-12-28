import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { ToolsList } from '../components/ToolsList';
import type { Guild, NexusBridge } from '../lib/nexus-bridge';

const guild = (name: string, over: Partial<Guild> = {}) =>
  ({ name, running: false, always_on: false, tools_count: 0, total_calls: 0, ...over }) as Guild;

const guilds = [guild('websearch'), guild('memory', { running: true, always_on: true, tools_count: 5 }), guild('git', { running: true })];

describe('Herramientas', () => {
  it('pone primero las que están en marcha y filtra por nombre', () => {
    render(<ToolsList guilds={guilds} bridge={null} notify={vi.fn()} refresh={vi.fn()} />);
    expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('2 en marcha de 3');
    expect(screen.getAllByRole('listitem').map((li) => li.querySelector('p')?.textContent)).toEqual(['git', 'memory', 'websearch']);
    fireEvent.change(screen.getByLabelText('Buscar herramienta'), { target: { value: 'web' } });
    expect(screen.getAllByRole('listitem')).toHaveLength(1);
  });

  it('enciende y apaga; las permanentes no se pueden apagar desde aquí', async () => {
    const startGuild = vi.fn().mockResolvedValue({});
    const stopGuild = vi.fn().mockResolvedValue({});
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<ToolsList guilds={guilds} bridge={{ startGuild, stopGuild } as unknown as NexusBridge} notify={vi.fn()} refresh={refresh} />);
    fireEvent.click(screen.getByRole('button', { name: 'Encender websearch' }));
    await waitFor(() => expect(startGuild).toHaveBeenCalledWith('websearch'));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Apagar git' })).not.toBeDisabled());
    fireEvent.click(screen.getByRole('button', { name: 'Apagar git' }));
    await waitFor(() => expect(stopGuild).toHaveBeenCalledWith('git'));
    expect(screen.queryByRole('button', { name: 'Apagar memory' })).toBeNull();
  });

  it('si falla lo dice', async () => {
    const notify = vi.fn();
    const startGuild = vi.fn().mockRejectedValue(new Error('sin permiso'));
    render(<ToolsList guilds={guilds} bridge={{ startGuild } as unknown as NexusBridge} notify={notify} refresh={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Encender websearch' }));
    await waitFor(() => expect(notify).toHaveBeenCalledWith('No se pudo encender websearch: sin permiso', 'error'));
  });
});
