import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import A2aPanel from '../A2aPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

// Estado mutable para el mock de useNexus (las variables `mock*` sobreviven el hoisting de vi.mock).
let mockApprovals: Array<{ id: string; guild?: string; tool?: string; params?: Record<string, unknown> }> = [];
const mockApproveAction = vi.fn();
const mockRejectAction = vi.fn();
const mockRefreshData = vi.fn().mockResolvedValue(undefined);

vi.mock('../../hooks/useNexus', () => ({
  useNexus: vi.fn(() => ({
    approvals: mockApprovals,
    bridge: {
      getAgentCard: vi.fn().mockRejectedValue(new Error('no card in test')),
      getA2aTaskStatus: vi.fn(),
      approveAction: mockApproveAction,
      rejectAction: mockRejectAction,
    } as unknown as NexusBridge,
    refreshData: mockRefreshData,
  })),
}));

describe('A2aPanel — Sandbox Approvals', () => {
  const notify = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    mockApprovals = [{ id: 'a-1', guild: 'vision', tool: 'analyze_image', params: { intent: 'describe' } }];
  });

  const renderPanel = () => render(<A2aPanel notify={notify} />);

  it('aprueba y refresca solo cuando la respuesta del backend confirma success:true', async () => {
    mockApproveAction.mockResolvedValue({ success: true });
    renderPanel();
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Approve/i }));

    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith('Action approved successfully', 'info');
    });
    expect(mockRefreshData).toHaveBeenCalledTimes(1);
    expect(notify).not.toHaveBeenCalledWith(expect.stringContaining('Approval failed'), 'error');
  });

  it('NO dice éxito cuando la respuesta es success:false: muestra el error', async () => {
    mockApproveAction.mockResolvedValue({ success: false, message: 'grant expired' });
    renderPanel();
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Approve/i }));

    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith('Approval failed: grant expired', 'error');
    });
    expect(notify).not.toHaveBeenCalledWith('Action approved successfully', 'info');
    expect(mockRefreshData).not.toHaveBeenCalled();
  });

  it('rechaza y refresca solo cuando la respuesta del backend confirma success:true', async () => {
    mockRejectAction.mockResolvedValue({ success: true });
    renderPanel();
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Reject/i }));

    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith('Action rejected successfully', 'info');
    });
    expect(mockRefreshData).toHaveBeenCalledTimes(1);
    expect(notify).not.toHaveBeenCalledWith(expect.stringContaining('Rejection failed'), 'error');
  });

  it('NO dice éxito cuando el rechazo devuelve success:false: muestra el error', async () => {
    mockRejectAction.mockResolvedValue({ success: false, message: 'already resolved' });
    renderPanel();
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Reject/i }));

    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith('Rejection failed: already resolved', 'error');
    });
    expect(notify).not.toHaveBeenCalledWith('Action rejected successfully', 'info');
    expect(mockRefreshData).not.toHaveBeenCalled();
  });

  it('muestra el error lanzado por el bridge si la llamada a aprobar rechaza', async () => {
    mockApproveAction.mockRejectedValue(new Error('HTTP Error: 500: kernel offline'));
    renderPanel();
    await waitFor(() => expect(screen.getByText('ID: a-1')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Approve/i }));

    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith('Approval error: HTTP Error: 500: kernel offline', 'error');
    });
    expect(notify).not.toHaveBeenCalledWith('Action approved successfully', 'info');
  });
});
