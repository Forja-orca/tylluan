import React, { useCallback, useEffect, useRef, useState } from 'react';
import { AlertTriangle, BellRing, CheckCircle2, RefreshCw, ShieldAlert, Unlock } from 'lucide-react';
import type { NexusBridge } from '../lib/nexus-bridge';
import { cn } from '../lib/utils';

/**
 * Oleada 5 D: pantalla de incidentes de defensa, conectada a la API real
 * del kernel (solo operador):
 * - GET  /api/v1/security/defense/incidents  (incidentes + avisos)
 * - POST /api/v1/security/defense/alerts/ack (confirmar aviso)
 * - POST /api/v1/security/defense/release    (liberar / falso positivo)
 * - GET  /api/v1/security/defense            (estado + aviso externo)
 * - POST /api/v1/security/defense/webhook/test (probar aviso externo)
 * Nada de humo: lo que la API no da se declara en la propia pantalla
 * (la URL y el secreto del webhook nunca salen del kernel).
 */

export interface DefenseIncident {
  id: string;
  actor: string;
  session_id: string;
  source: string;
  severity: string;
  confidence: string;
  state: string;
  opened_at: number;
  containment: string[];
  reporters: string[];
  office?: string;
  containment_detail?: { kind: string; applied_at: number; expires_at: number; reason: string }[];
  tasks?: { role: string; state: string; assignee: string | null; acked_by: string[] }[];
  evidence_count?: number;
}

export interface DefenseAlert {
  incident_id: string;
  at: number;
  wake_targets: string[];
  plain_message: string;
  acked: boolean;
}

interface WebhookStatus {
  activo: boolean;
  configurado: boolean;
  firmado: boolean;
  permitir_loopback: boolean;
  destino_tipo: string;
  ultimo_envio: { at: number; ok: boolean; intentos: number; detalle: string } | null;
  nota: string;
}

const SEVERIDAD: Record<string, string> = {
  info: 'Informativo',
  'mira-hoy': 'Míralo hoy',
  'despierta-ahora': 'Despierta ahora',
};
const CONFIANZA: Record<string, string> = {
  low: 'baja',
  medium: 'media',
  high: 'alta',
};
const ESTADO: Record<string, string> = {
  open: 'Abierto, sin contener',
  contained: 'Contenido (reversible)',
  'waiting-operator': 'Esperando tu decisión',
  released: 'Liberado por ti',
  closed: 'Cerrado',
  'false-positive': 'Falso positivo (marcado por ti)',
  expired: 'Expirado solo',
};
const MEDIDA: Record<string, string> = {
  'isolate-session': 'Sesión aislada',
  'freeze-dangerous': 'Acciones peligrosas congeladas',
  mirror: 'En el espejismo señuelo',
  'alert-operator': 'Aviso al operador',
};
const ROL: Record<string, string> = {
  vigia: 'Vigía',
  contencion: 'Contención',
  evidencia: 'Evidencia',
  aviso: 'Aviso',
};
const TAREA: Record<string, string> = {
  open: 'sin reclamar',
  acked: 'confirmada',
  claimed: 'reclamada',
  done: 'hecha',
};

function llano(mapa: Record<string, string>, valor: string): string {
  return mapa[valor] ?? `${valor} (valor que este panel no reconoce)`;
}

function fecha(epochSecs: number): string {
  if (!epochSecs) return 'hora no disponible';
  return new Date(epochSecs * 1000).toLocaleString('es-ES');
}

type ConfirmAction =
  | { kind: 'ack'; incidentId: string }
  | { kind: 'release'; incidentId: string; falsoPositivo: boolean };

export function DefenseIncidentsPanel({ bridge }: { bridge: NexusBridge | null }) {
  const [incidents, setIncidents] = useState<DefenseIncident[] | null>(null);
  const [alerts, setAlerts] = useState<DefenseAlert[]>([]);
  const [webhook, setWebhook] = useState<WebhookStatus | null>(null);
  const [webhookError, setWebhookError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<ConfirmAction | null>(null);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);
  const cancelRef = useRef<HTMLButtonElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);

  const load = useCallback(async () => {
    if (!bridge) {
      setIncidents(null);
      return;
    }
    setLoading(true);
    setError(null);
    try {
      // signal propio: salta la caché GET de 5 s del bridge; tras liberar
      // o confirmar, el panel debe leer el estado real, no el de antes.
      const data = (await bridge.fetchRaw('/api/v1/security/defense/incidents', {
        signal: new AbortController().signal,
      })) as {
        incidents?: DefenseIncident[];
        alerts?: DefenseAlert[];
      } | null;
      if (!Array.isArray(data?.incidents)) {
        throw new Error('La API no devolvió la lista de incidentes.');
      }
      setIncidents(data.incidents);
      setAlerts(Array.isArray(data.alerts) ? data.alerts : []);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(
        /403/.test(msg)
          ? 'Solo el operador puede ver los incidentes (HTTP 403). Entra con tu credencial de operador.'
          : `No se pudo leer la lista real de incidentes: ${msg}`,
      );
      setIncidents(null);
    } finally {
      setLoading(false);
    }
    // El estado del aviso externo es aparte: si falla, se declara sin
    // tumbar la lista de incidentes.
    try {
      const st = (await bridge.fetchRaw('/api/v1/security/defense', {
        signal: new AbortController().signal,
      })) as {
        defense?: { aviso_webhook?: WebhookStatus };
      } | null;
      if (st?.defense?.aviso_webhook) {
        setWebhook(st.defense.aviso_webhook);
        setWebhookError(null);
      } else {
        setWebhook(null);
        setWebhookError('El kernel no expone el estado del aviso externo en esta versión.');
      }
    } catch (err) {
      setWebhook(null);
      setWebhookError(
        `No se pudo leer el estado del aviso externo: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }, [bridge]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (confirm) {
      previousFocusRef.current = document.activeElement as HTMLElement | null;
      cancelRef.current?.focus();
    } else if (previousFocusRef.current && document.contains(previousFocusRef.current)) {
      previousFocusRef.current.focus();
      previousFocusRef.current = null;
    }
  }, [confirm]);

  const runConfirm = async () => {
    if (!bridge || !confirm) return;
    setBusy(true);
    setFeedback(null);
    try {
      if (confirm.kind === 'ack') {
        const res = (await bridge.fetchRaw('/api/v1/security/defense/alerts/ack', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ incident_id: confirm.incidentId }),
        })) as { acked?: boolean } | null;
        setFeedback(
          res?.acked
            ? { ok: true, msg: `Aviso del incidente ${confirm.incidentId} confirmado.` }
            : { ok: false, msg: 'El kernel dice que no había aviso pendiente de ese incidente; puede que ya estuviera confirmado.' },
        );
      } else {
        await bridge.fetchRaw('/api/v1/security/defense/release', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            incident_id: confirm.incidentId,
            falso_positivo: confirm.falsoPositivo,
          }),
        });
        setFeedback({
          ok: true,
          msg: confirm.falsoPositivo
            ? `Incidente ${confirm.incidentId} marcado como falso positivo y liberado.`
            : `Incidente ${confirm.incidentId} liberado. La sesión tendrá que reautenticarse con credencial nueva (salvo tu agente local).`,
        });
      }
      setConfirm(null);
      await load();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setFeedback({ ok: false, msg: `No se aplicó: ${msg}` });
      setConfirm(null);
    } finally {
      setBusy(false);
    }
  };

  const testWebhook = async () => {
    if (!bridge) return;
    setBusy(true);
    setFeedback(null);
    try {
      const res = (await bridge.fetchRaw('/api/v1/security/defense/webhook/test', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
      })) as { ok?: boolean; envio?: { detalle: string }; error?: string } | null;
      setFeedback(
        res?.ok
          ? { ok: true, msg: `Prueba de aviso externo: ${res.envio?.detalle ?? 'entregada'}.` }
          : { ok: false, msg: `Prueba de aviso externo: ${res?.error ?? 'el kernel no confirmó la entrega'}.` },
      );
      await load();
    } catch (err) {
      setFeedback({
        ok: false,
        msg: `Prueba de aviso externo no aplicada: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setBusy(false);
    }
  };

  if (!bridge) {
    return (
      <section aria-label="Incidentes de defensa" className="border border-border bg-card p-3.5 rounded-lg">
        <h3 className="text-xs font-bold text-foreground flex items-center gap-1.5">
          <ShieldAlert className="w-4 h-4 text-primary" aria-hidden="true" />
          Incidentes de defensa
        </h3>
        <p className="text-[11px] text-muted-foreground mt-1">
          Sin conexión con el kernel: no puedo mostrar incidentes reales. Conecta el panel y recarga.
        </p>
      </section>
    );
  }

  const pendientes = alerts.filter((a) => !a.acked);

  return (
    <section aria-label="Incidentes de defensa" className="border border-border bg-card p-3.5 rounded-lg shadow-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-xs font-bold text-foreground flex items-center gap-1.5">
            <ShieldAlert className="w-4 h-4 text-primary" aria-hidden="true" />
            Incidentes de defensa
          </h3>
          <p className="text-[11px] text-muted-foreground mt-0.5">
            Lo que la lechuza detectó y contuvo, en llano. Liberar es tu decisión y se aplica al momento;
            nada de esto encierra a tu agente legítimo.
          </p>
        </div>
        <button
          type="button"
          onClick={() => void load()}
          disabled={loading}
          className="px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-muted/50 hover:bg-muted disabled:opacity-50 flex items-center gap-1.5"
        >
          <RefreshCw className={cn('w-3.5 h-3.5', loading && 'animate-spin')} aria-hidden="true" />
          Recargar
        </button>
      </div>

      <div aria-live="polite">
        {feedback && (
          <p
            role={feedback.ok ? 'status' : 'alert'}
            className={cn(
              'mt-2.5 text-[11px] border rounded-md px-2.5 py-2 flex items-start gap-1.5',
              feedback.ok
                ? 'border-emerald-500/40 bg-emerald-500/10 text-foreground'
                : 'border-red-500/40 bg-red-500/10 text-foreground',
            )}
          >
            {feedback.ok ? (
              <CheckCircle2 className="w-3.5 h-3.5 mt-px shrink-0" aria-hidden="true" />
            ) : (
              <AlertTriangle className="w-3.5 h-3.5 mt-px shrink-0" aria-hidden="true" />
            )}
            {feedback.msg}
          </p>
        )}
      </div>

      {error && (
        <p role="alert" className="mt-2.5 text-[11px] border border-red-500/40 bg-red-500/10 rounded-md px-2.5 py-2">
          {error}
        </p>
      )}

      {pendientes.length > 0 && (
        <div className="mt-3 space-y-2">
          <h4 className="text-[11px] font-bold text-foreground flex items-center gap-1.5">
            <BellRing className="w-3.5 h-3.5" aria-hidden="true" />
            Avisos sin confirmar ({pendientes.length})
          </h4>
          {pendientes.map((a) => (
            <div
              key={`${a.incident_id}-${a.at}`}
              className="border border-amber-500/40 bg-amber-500/10 rounded-md px-2.5 py-2 flex flex-wrap items-center justify-between gap-2"
            >
              <p className="text-[11px] text-foreground">
                {a.plain_message}
                <span className="block text-muted-foreground">
                  {fecha(a.at)}
                  {a.wake_targets.length > 0 && ` · A quién despertar: ${a.wake_targets.join(', ')}`}
                </span>
              </p>
              <button
                type="button"
                disabled={busy}
                onClick={() => setConfirm({ kind: 'ack', incidentId: a.incident_id })}
                className="px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-card hover:bg-muted disabled:opacity-50"
              >
                Confirmar aviso
              </button>
            </div>
          ))}
        </div>
      )}

      {loading && incidents === null && !error && (
        <p className="mt-3 text-[11px] text-muted-foreground">Leyendo incidentes reales del kernel…</p>
      )}

      {incidents !== null && incidents.length === 0 && (
        <p className="mt-3 text-[11px] text-muted-foreground border border-border rounded-md px-2.5 py-2">
          Sin incidentes registrados. La lechuza vigila y no ha visto nada que te despierte.
        </p>
      )}

      {incidents !== null && incidents.length > 0 && (
        <ul className="mt-3 space-y-2">
          {incidents.map((inc) => {
            const activo = ['open', 'contained', 'waiting-operator'].includes(inc.state);
            return (
              <li key={inc.id} className="border border-border rounded-md px-2.5 py-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span
                    className={cn(
                      'text-[10px] font-bold px-2 py-0.5 rounded-full border',
                      inc.severity === 'despierta-ahora'
                        ? 'border-red-500/50 bg-red-500/10'
                        : inc.severity === 'mira-hoy'
                          ? 'border-amber-500/50 bg-amber-500/10'
                          : 'border-border bg-muted/50',
                    )}
                  >
                    {llano(SEVERIDAD, inc.severity)}
                  </span>
                  <span className="text-[11px] font-bold text-foreground">{llano(ESTADO, inc.state)}</span>
                  <span className="text-[11px] text-muted-foreground">
                    {inc.id} · {fecha(inc.opened_at)}
                  </span>
                </div>
                <p className="text-[11px] text-foreground mt-1">
                  Actor <strong>{inc.actor}</strong>
                  {inc.office ? ` · oficina ${inc.office}` : ''} · confianza {llano(CONFIANZA, inc.confidence)} ·
                  detectado por {inc.source}
                </p>
                <p className="text-[11px] text-muted-foreground">
                  Sesión {inc.session_id} · reportado por {inc.reporters.join(', ') || 'nadie registrado'} ·
                  evidencias guardadas: {inc.evidence_count ?? 'la API no lo da en esta versión'}
                </p>
                {(inc.containment_detail?.length ?? 0) > 0 ? (
                  <ul className="text-[11px] text-foreground mt-1 list-disc pl-4">
                    {inc.containment_detail!.map((m) => (
                      <li key={m.kind}>
                        {llano(MEDIDA, m.kind)} — expira sola el {fecha(m.expires_at)}
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="text-[11px] text-muted-foreground mt-1">Sin medidas de contención activas.</p>
                )}
                {(inc.tasks?.length ?? 0) > 0 && (
                  <p className="text-[11px] text-muted-foreground mt-1">
                    Equipo: {inc.tasks!.map((t) => `${llano(ROL, t.role)} ${llano(TAREA, t.state)}${t.assignee ? ` (${t.assignee})` : ''}`).join(' · ')}
                  </p>
                )}
                {activo && (
                  <div className="flex flex-wrap gap-2 mt-2">
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirm({ kind: 'release', incidentId: inc.id, falsoPositivo: false })}
                      className="px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-muted/50 hover:bg-muted disabled:opacity-50 flex items-center gap-1.5"
                    >
                      <Unlock className="w-3.5 h-3.5" aria-hidden="true" />
                      Liberar
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirm({ kind: 'release', incidentId: inc.id, falsoPositivo: true })}
                      className="px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-muted/50 hover:bg-muted disabled:opacity-50"
                    >
                      Es un falso positivo
                    </button>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <div className="mt-3 border border-border rounded-md px-2.5 py-2">
        <h4 className="text-[11px] font-bold text-foreground flex items-center gap-1.5">
          <BellRing className="w-3.5 h-3.5" aria-hidden="true" />
          Aviso externo al operador (webhook)
        </h4>
        {webhookError && <p className="text-[11px] text-muted-foreground mt-1">{webhookError}</p>}
        {webhook && (
          <>
            <p className="text-[11px] text-foreground mt-1">
              {webhook.activo
                ? `Encendido · destino ${webhook.destino_tipo === 'esta-maquina-loopback' ? 'en esta misma máquina (loopback)' : webhook.destino_tipo === 'externo-https' ? 'externo por https' : 'inválido o denegado por la guardia'} · ${webhook.firmado ? 'avisos firmados (HMAC)' : 'sin firma: no pusiste secreto'}`
                : 'Apagado. Nadie fuera de esta máquina recibe avisos.'}
            </p>
            <p className="text-[11px] text-muted-foreground mt-1">
              {webhook.ultimo_envio
                ? `Último envío: ${webhook.ultimo_envio.ok ? 'entregado' : 'no entregado'} — ${webhook.ultimo_envio.detalle} (${fecha(webhook.ultimo_envio.at)}, ${webhook.ultimo_envio.intentos} intento(s)).`
                : 'Todavía no se ha enviado ningún aviso externo.'}
            </p>
            <p className="text-[11px] text-muted-foreground mt-1">{webhook.nota}</p>
            <button
              type="button"
              disabled={busy || !webhook.activo}
              onClick={() => void testWebhook()}
              className="mt-2 px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-muted/50 hover:bg-muted disabled:opacity-50"
            >
              Probar aviso externo
            </button>
            {!webhook.activo && (
              <span className="text-[11px] text-muted-foreground ml-2">
                Para probarlo, enciéndelo en tylluan.toml [defense] y reinicia.
              </span>
            )}
          </>
        )}
      </div>

      {confirm && (
        <div
          role="alertdialog"
          aria-modal="true"
          aria-label="Confirmar acción sobre el incidente"
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
          onKeyDown={(e) => {
            if (e.key === 'Escape' && !busy) setConfirm(null);
          }}
        >
          <div className="border border-border bg-card rounded-lg p-4 max-w-sm w-full shadow-lg">
            <p className="text-xs font-bold text-foreground">
              {confirm.kind === 'ack'
                ? '¿Confirmas que has visto este aviso?'
                : confirm.falsoPositivo
                  ? '¿Marcar como falso positivo y liberar?'
                  : '¿Liberar este incidente?'}
            </p>
            <p className="text-[11px] text-muted-foreground mt-1">
              {confirm.kind === 'ack'
                ? `El aviso del incidente ${confirm.incidentId} dejará de aparecer como pendiente. El incidente sigue como está.`
                : confirm.falsoPositivo
                  ? `Se levanta la contención del incidente ${confirm.incidentId} y el canario que lo disparó queda en cuarentena (levantable luego). Hazlo solo si era tu gente.`
                  : `Se levanta la contención del incidente ${confirm.incidentId} al momento. La sesión liberada tendrá que reautenticarse con credencial nueva, salvo tu agente local.`}
            </p>
            <div className="flex gap-2 mt-3 justify-end">
              <button
                type="button"
                ref={cancelRef}
                disabled={busy}
                onClick={() => setConfirm(null)}
                className="px-3 py-1.5 text-[11px] font-bold border border-border rounded-md bg-muted/50 hover:bg-muted disabled:opacity-50"
              >
                Cancelar
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => void runConfirm()}
                className="px-3 py-1.5 text-[11px] font-bold border border-primary/40 rounded-md bg-primary/10 text-primary hover:bg-primary/20 disabled:opacity-50"
              >
                {busy ? 'Aplicando…' : 'Sí, aplicar'}
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
