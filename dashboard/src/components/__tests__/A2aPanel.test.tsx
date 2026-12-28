import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import A2aPanel from '../A2aPanel';
import { useAppStore } from '../../stores/useAppStore';
import type { NexusBridge } from '../../lib/nexus-bridge';

// Estado mutable para el mock de useNexus (las variables `mock*` sobreviven el hoisting de vi.mock).
let mockApprovals: Array<{ id: string; guild?: string; tool?: string; params?: Record<string, unknown> }> = [];
const mockRefreshData = vi.fn().mockResolvedValue(undefined);

vi.mock('../../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    approvals: mockApprovals,
    bridge: {
      getAgentCard: vi.fn().mockRejectedValue(new Error('no card in test')),
      getA2aTaskStatus: vi.fn(),
    } as unknown as NexusBridge,
    refreshData: mockRefreshData,
  })),
}));

describe('A2aPanel — Sandbox Approvals', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockApprovals = [{ id: 'a-1', guild: 'vision', tool: 'analyze_image', params: { intent: 'describe' } }];
  });

  it('enseña lo pendiente y manda a decidir en Aprobaciones, sin botones que no hacen nada', async () => {
    render(<A2aPanel notify={vi.fn()} />);
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: /^(approve|reject)$/i })).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: /Decidir en Aprobaciones/i }));
    expect(useAppStore.getState().activeTab).toBe('approvals');
  });
});
