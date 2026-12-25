import { render, screen, waitFor, fireEvent } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import React from 'react';
import { DefenseIncidentsPanel, type DefenseIncident } from '../DefenseIncidentsPanel';
import type { NexusBridge } from '../../lib/nexus-bridge';

// Incidente con la forma exacta que devuelve el kernel
// (GET /api/v1/security/defense/incidents, IncidentView + alerts).
const incidente: DefenseIncident = {
  id: 'inc-0123456789abcdef',
  actor: 'agente-desconocido',
  session_id: 'sesion-sintetica-1',
  source: 'canary',
  severity: 'despierta-ahora',
  confidence: 'high',
  state: 'contained',
  opened_at: 1_700_000_000,
  containment: ['isolate-session', 'alert-operator'],
  reporters: ['organo:canary'],
  office: 'casa',
  containment_detail: [
    { kind: 'isolate-session', applied_at: 1_700_000_000, expires_at: 1_700_003_600, reason: 'canario' },
    { kind: 'alert-operator', applied_at: 1_700_000_000, expires_at: 1_700_003_600, reason: 'canario' },
  ],
  tasks: [
    { role: 'vigia', state: 'claimed', assignee: 'agente-del-portatil', acked_by: [] },
    { role: 'aviso', state: 'open', assignee: null, acked_by: [] },
  ],
  evidence_count: 1,
};

const aviso = {
  incident_id: incidente.id,
  at: 1_700_000_000,
  wake_targets: ['operador'],
  plain_message: 'Incidente inc-0123456789abcdef: actor agente-desconocido sesión sesion-sintetica-1 (canario).',
  acked: false,
};

function webhook(activo: boolean) {
  return {
    defense: {
      aviso_webhook: {
        activo,
        configurado: activo,
        firmado: activo,
        permitir_loopback: false,
        destino_tipo: activo ? 'externo-https' : 'sin-configurar',
        ultimo_envio: null,
        nota: 'Apagado por defecto. La URL y el secreto nunca se muestran aquí.',
      },
    },
  };
}

function bridgeCon(impl: (url: string, opts?: { method?: string; body?: string }) => Promise<unknown>) {
  const fetchRaw = vi.fn((url: string, opts?: { method?: string; body?: string }) => impl(url, opts));
  return { bridge: { fetchRaw } as unknown as NexusBridge, fetchRaw };
}

describe('DefenseIncidentsPanel (oleada 5 D)', () => {
  it('lista el incidente real de la API en llano, con aviso pendiente', async () => {
    const { bridge } = bridgeCon(async (url) =>
      url.endsWith('/incidents')
        ? { ok: true, incidents: [incidente], alerts: [aviso] }
        : webhook(false),
    );
    render(<DefenseIncidentsPanel bridge={bridge} />);
    expect(await screen.findByText('Despierta ahora')).toBeTruthy();
    expect(screen.getByText('Contenido (reversible)')).toBeTruthy();
    expect(screen.getByText(/Sesión aislada — expira sola/)).toBeTruthy();
    expect(screen.getByText(/Avisos sin confirmar \(1\)/)).toBeTruthy();
    expect(screen.getByText(/Apagado\. Nadie fuera de esta máquina recibe avisos/)).toBeTruthy();
    // Sin humo: no se inventa URL ni secreto.
    expect(screen.queryByText(/https:\/\//)).toBeNull();
  });

  it('confirmar aviso pide confirmación y aplica por la API real', async () => {
    let acked = false;
    const { bridge, fetchRaw } = bridgeCon(async (url, opts) => {
      if (url.endsWith('/alerts/ack')) {
        acked = true;
        expect(JSON.parse(opts?.body ?? '{}')).toEqual({ incident_id: incidente.id });
        return { ok: true, acked: true };
      }
      if (url.endsWith('/incidents')) {
        return { ok: true, incidents: [incidente], alerts: acked ? [] : [aviso] };
      }
      return webhook(false);
    });
    render(<DefenseIncidentsPanel bridge={bridge} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Confirmar aviso' }));
    expect(screen.getByRole('alertdialog')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Sí, aplicar' }));
    expect(await screen.findByText(/confirmado\./)).toBeTruthy();
    await waitFor(() => expect(screen.queryByText(/Avisos sin confirmar/)).toBeNull());
    expect(fetchRaw).toHaveBeenCalledWith(
      '/api/v1/security/defense/alerts/ack',
      expect.objectContaining({ method: 'POST' }),
    );
  });

  it('liberar pide confirmación, aplica y muestra el estado recargado', async () => {
    let liberado = false;
    const { bridge } = bridgeCon(async (url, opts) => {
      if (url.endsWith('/release')) {
        liberado = true;
        expect(JSON.parse(opts?.body ?? '{}')).toEqual({
          incident_id: incidente.id,
          falso_positivo: false,
        });
        return { ok: true };
      }
      if (url.endsWith('/incidents')) {
        return {
          ok: true,
          incidents: [{ ...incidente, state: liberado ? 'released' : 'contained', containment_detail: liberado ? [] : incidente.containment_detail }],
          alerts: [],
        };
      }
      return webhook(false);
    });
    render(<DefenseIncidentsPanel bridge={bridge} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Liberar' }));
    fireEvent.click(screen.getByRole('button', { name: 'Sí, aplicar' }));
    expect(await screen.findByText(/liberado\. La sesión tendrá que reautenticarse/)).toBeTruthy();
    expect(await screen.findByText('Liberado por ti')).toBeTruthy();
  });

  it('si la API deniega, muestra el error real y no finge éxito', async () => {
    const { bridge } = bridgeCon(async (url) => {
      if (url.endsWith('/release')) throw new Error('HTTP 403 solo el operador libera');
      if (url.endsWith('/incidents')) return { ok: true, incidents: [incidente], alerts: [] };
      return webhook(false);
    });
    render(<DefenseIncidentsPanel bridge={bridge} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Liberar' }));
    fireEvent.click(screen.getByRole('button', { name: 'Sí, aplicar' }));
    expect(await screen.findByText(/No se aplicó: HTTP 403/)).toBeTruthy();
    expect(screen.getByText('Contenido (reversible)')).toBeTruthy();
  });

  it('sin incidentes lo dice; webhook encendido se puede probar y da el resultado real', async () => {
    const { bridge } = bridgeCon(async (url) => {
      if (url.endsWith('/webhook/test')) {
        return { ok: true, envio: { at: 1_700_000_100, ok: true, intentos: 1, detalle: 'aviso entregado (HTTP 200)' } };
      }
      if (url.endsWith('/incidents')) return { ok: true, incidents: [], alerts: [] };
      return webhook(true);
    });
    render(<DefenseIncidentsPanel bridge={bridge} />);
    expect(await screen.findByText(/Sin incidentes registrados/)).toBeTruthy();
    expect(screen.getByText(/Encendido · destino externo por https · avisos firmados/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Probar aviso externo' }));
    expect(await screen.findByText(/Prueba de aviso externo: aviso entregado \(HTTP 200\)/)).toBeTruthy();
  });

  it('sin conexión declara que no puede mostrar incidentes reales', () => {
    render(<DefenseIncidentsPanel bridge={null} />);
    expect(screen.getByText(/Sin conexión con el kernel/)).toBeTruthy();
  });
});
