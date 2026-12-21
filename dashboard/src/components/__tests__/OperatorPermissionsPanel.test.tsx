import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { OperatorPermissionsPanel } from '../settings/OperatorPermissionsPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

// Mock NexusBridge: mockFns conserva los tipos vi.fn() (necesita
// .mockResolvedValue/.mockRejectedValue en tsc); mockBridge es la vista NexusBridge.
const mockFns = {
  fetchRaw: vi.fn(),
  getConfig: vi.fn(),
  setConfig: vi.fn(),
};
const mockBridge = mockFns as unknown as NexusBridge;

const mockNotify = vi.fn();

const defaultConfig = {
  security: {
    acl: { trust_agent_id_header: false },
    bash: { allow_interpreters: false },
  },
};

const mockPeers = [
  { name: 'peer-1', permissions: { dispatch_allow: ['bash.exec', 'filesystem.read'] } },
];

describe('OperatorPermissionsPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockFns.fetchRaw.mockResolvedValue({ peers: mockPeers });
    mockFns.getConfig.mockResolvedValue(defaultConfig);
    mockFns.setConfig.mockResolvedValue({ ok: true, applied: [], diff: [] });
  });

  afterEach(() => {
    vi.resetAllMocks();
  });

  it('renders without crashing', () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    expect(screen.getByTestId('operator-permissions-panel')).toBeInTheDocument();
  });

  it('shows operator mode switch', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    await waitFor(() => {
      expect(screen.getByTestId('operator-mode-switch')).toBeInTheDocument();
    });
  });

  it('does not show trust-agent-id-toggle when operatorMode is off', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    await waitFor(() => {
      expect(screen.queryByTestId('trust-agent-id-toggle')).not.toBeInTheDocument();
    });
  });

  it('does not show bash-interpreters-toggle when operatorMode is off', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    await waitFor(() => {
      expect(screen.queryByTestId('bash-interpreters-toggle')).not.toBeInTheDocument();
    });
  });

  it('shows trust-agent-id-toggle and bash-interpreters-toggle when operatorMode is on', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    
    // Enable operator mode
    const operatorSwitch = screen.getByTestId('operator-mode-switch');
    fireEvent.click(operatorSwitch);
    
    await waitFor(() => {
      expect(screen.getByTestId('trust-agent-id-toggle')).toBeInTheDocument();
      expect(screen.getByTestId('bash-interpreters-toggle')).toBeInTheDocument();
    });
  });

  it('calls bridge.setConfig when trust-agent-id-toggle is clicked', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    
    const operatorSwitch = screen.getByTestId('operator-mode-switch');
    fireEvent.click(operatorSwitch);
    
    await waitFor(() => {
      const toggle = screen.getByTestId('trust-agent-id-toggle');
      fireEvent.click(toggle);
    });
    
    await waitFor(() => {
      expect(mockBridge.setConfig).toHaveBeenCalledWith('security.acl.trust_agent_id_header', true);
    });
  });

  it('calls bridge.setConfig when bash-interpreters-toggle is clicked', async () => {
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    
    const operatorSwitch = screen.getByTestId('operator-mode-switch');
    fireEvent.click(operatorSwitch);
    
    await waitFor(() => {
      const toggle = screen.getByTestId('bash-interpreters-toggle');
      fireEvent.click(toggle);
    });
    
    await waitFor(() => {
      expect(mockBridge.setConfig).toHaveBeenCalledWith('security.bash.allow_interpreters', true);
    });
  });

  it('mutation test: shows error notification when setConfig fails', async () => {
    mockFns.setConfig.mockRejectedValue(new Error('API error'));
    
    render(<OperatorPermissionsPanel bridge={mockBridge} notify={mockNotify} />);
    
    const operatorSwitch = screen.getByTestId('operator-mode-switch');
    fireEvent.click(operatorSwitch);
    
    await waitFor(() => {
      const toggle = screen.getByTestId('trust-agent-id-toggle');
      fireEvent.click(toggle);
    });
    
    await waitFor(() => {
      expect(mockNotify).toHaveBeenCalledWith('Error: API error', 'error');
    });
  });
});
