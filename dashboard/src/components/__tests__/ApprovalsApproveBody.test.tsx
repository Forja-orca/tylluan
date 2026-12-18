import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import React from 'react';
import { ApprovalsAndSecurityTab } from '../ApprovalsAndSecurityTab';
import type { NexusBridge } from '../../lib/nexus-bridge';

vi.mock('../TrustConsoleTab', () => ({ TrustConsoleTab: () => <div /> }));
vi.mock('../QuarantinePanel', () => ({ QuarantinePanel: () => <div /> }));
vi.mock('../AuditTrailPanel', () => ({ default: () => <div /> }));
vi.mock('../CoherenceGatePanel', () => ({ default: () => <div /> }));
vi.mock('../FrictionPanel', () => ({ default: () => <div /> }));
vi.mock('../DecisionServicePanel', () => ({ DecisionServicePanel: () => <div /> }));

// Regresion 14-dic-2026: el kernel responde 400 "Failed to parse the request body
// as JSON: EOF" a POST /approvals/{id}/approve sin cuerpo (curl lo reproduce), asi que
// el boton Aprobar no hacia nada. La UI debe mandar siempre un cuerpo JSON valido.
describe('Aprobar manda un cuerpo JSON valido', () => {
  it('POST /approvals/{id}/approve lleva expected_hash (1.3) y no undefined', async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchRaw = vi.fn().mockImplementation(async (url: string, init?: RequestInit) => {
      calls.push({ url, init });
      if (url === '/api/v1/setup-hint') return { auth_required: false };
      if (url === '/api/v1/approvals') {
        return {
          approvals: [
            {
              id: 'ap-body-1',
              kind: 'plan',
              guild: 'coloquio',
              tool: 'read_channel',
              agent_id: 'ronin-2',
              state: 'pending',
              can_approve: true,
              content_hash: 'a'.repeat(64),
              can_hold: true,
              can_withdraw: false,
            },
          ],
          count: 1,
          judgement: { held: 0, withdrawn: 0 },
        };
      }
      return {};
    });
    const bridge = { fetchRaw } as unknown as NexusBridge;
    render(<ApprovalsAndSecurityTab bridge={bridge} />);

    await screen.findByText('ap-body-1');
    fireEvent.click(screen.getByRole('button', { name: /Aprobar/i }));

    await waitFor(() => {
      expect(calls.some((c) => c.url === '/api/v1/approvals/ap-body-1/approve')).toBe(true);
    });
    const post = calls.find((c) => c.url === '/api/v1/approvals/ap-body-1/approve');
    expect(post?.init?.method).toBe('POST');
    expect(JSON.parse(String(post?.init?.body))).toEqual({ expected_hash: 'a'.repeat(64) });
  });
});
