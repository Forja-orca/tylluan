import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertTriangle, CheckCircle2, Copy, Info, RotateCcw, ShieldAlert } from 'lucide-react';
import type { NexusBridge } from '../../lib/nexus-bridge';
import { cn } from '../../lib/utils';
import { useT } from '../../i18n';
import {
  MINOR_AGENT_NOTICE,
  OPERATOR_PRESETS,
  ROLLBACK_STORAGE_KEY,
  applicableEdits,
  applyOutcome,
  diffPreset,
  minorToolVerdict,
  nonReversibleLines,
  parseRollback,
  pendingTomlSnippet,
  plainConfigError,
  rollbackEdits,
  rollbackSandboxProfile,
  serializeRollback,
  type ConfigValue,
  type PresetDiffLine,
  type SchemaFieldMeta,
} from '../../lib/operator-modes';

export interface OperatorModesPanelProps {
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
}

type Phase = 'loading' | 'ready' | 'error';

function renderValue(v: ConfigValue | undefined): string {
  if (v === undefined) return '—';
  return String(v);
}

export function OperatorModesPanel({ bridge, notify }: OperatorModesPanelProps) {
  const { t, lang } = useT();
  const [phase, setPhase] = useState<Phase>('loading');
  const [loadError, setLoadError] = useState<string | null>(null);
  const [config, setConfig] = useState<Record<string, unknown> | null>(null);
  const [schemaFields, setSchemaFields] = useState<SchemaFieldMeta[]>([]);
  const [selectedId, setSelectedId] = useState<string>('code');
  const [confirmDangerous, setConfirmDangerous] = useState(false);
  const [busy, setBusy] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  // Vuelta atras persistente en este navegador: sobrevive a recargar y a
  // cambiar de preset hasta que se usa (correccion J).
  const [storedRollback, setStoredRollback] = useState(() => {
    try {
      return parseRollback(window.localStorage.getItem(ROLLBACK_STORAGE_KEY));
    } catch {
      return null;
    }
  });
  const appliedLines = storedRollback?.lines ?? [];
  const persistRollback = useCallback((presetId: string, lines: PresetDiffLine[]) => {
    const stored = lines.length > 0 ? parseRollback(serializeRollback(presetId, lines)) : null;
    setStoredRollback(stored);
    try {
      if (stored) {
        window.localStorage.setItem(ROLLBACK_STORAGE_KEY, serializeRollback(presetId, lines));
      } else {
        window.localStorage.removeItem(ROLLBACK_STORAGE_KEY);
      }
    } catch {
      // Sin almacenamiento (modo privado): queda en memoria de la sesion.
    }
  }, []);
  const abortRef = useRef<AbortController | null>(null);

  const load = useCallback(async () => {
    if (!bridge) {
      setPhase('error');
      setLoadError(t('modes.no_bridge'));
      return;
    }
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    setPhase('loading');
    setLoadError(null);
    try {
      const [cfg, schema] = await Promise.all([
        bridge.fetchRaw('/api/v1/config', { signal: controller.signal }) as Promise<Record<string, unknown>>,
        bridge.fetchRaw('/api/v1/config/schema', { signal: controller.signal }) as Promise<{ fields?: SchemaFieldMeta[] }>,
      ]);
      setConfig(cfg);
      setSchemaFields(schema?.fields ?? []);
      setPhase('ready');
    } catch (err: unknown) {
      if (err instanceof Error && err.name === 'AbortError') return;
      setPhase('error');
      setLoadError(err instanceof Error ? err.message : String(err));
    }
    // t cambia con el idioma; recargar por idioma no hace falta.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridge]);

  useEffect(() => {
    void load();
    return () => abortRef.current?.abort();
  }, [load]);

  const preset = useMemo(
    () => OPERATOR_PRESETS.find((p) => p.id === selectedId) ?? OPERATOR_PRESETS[0],
    [selectedId],
  );
  const diff = useMemo(
    () => (phase === 'ready' ? diffPreset(preset, config, schemaFields) : []),
    [phase, preset, config, schemaFields],
  );
  const pendingSnippet = useMemo(() => pendingTomlSnippet(diff), [diff]);
  const hasDangerous = diff.some((l) => l.dangerous && l.status !== 'already');
  const hasApplicable = diff.some((l) => l.status === 'applicable');
  const hasUnknown = diff.some((l) => l.status === 'unknown-key');

  const selectPreset = (id: string) => {
    setSelectedId(id);
    setConfirmDangerous(false);
    setStatusMsg(null);
    setErrorMsg(null);
    // Cambiar de preset NO pierde la vuelta atras guardada.
  };

  const applyConfigEdits = useCallback(
    async (edits: Array<{ key: string; value: ConfigValue }>) => {
      if (!bridge || edits.length === 0) return;
      const valRes = (await bridge.fetchRaw('/api/v1/config/validate', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ edits }),
      })) as { ok: boolean; etag?: string; errors?: string[] };
      if (!valRes?.ok || (valRes.errors && valRes.errors.length > 0)) {
        throw new Error(plainConfigError(valRes.errors?.join(', ') || 'validate failed', lang));
      }
      if (!valRes.etag) throw new Error(plainConfigError('etag missing', lang));
      const editRes = (await bridge.fetchRaw('/api/v1/config/edit', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ edits, etag: valRes.etag }),
      })) as { ok: boolean; error?: string; reason?: string };
      if (!editRes?.ok) {
        throw new Error(plainConfigError(editRes?.reason || editRes?.error || 'edit failed', lang));
      }
    },
    [bridge, lang],
  );

  const handleApply = async () => {
    if (!bridge || busy) return;
    if (hasDangerous && !confirmDangerous) return;
    if (!hasApplicable) {
      setStatusMsg(t('modes.nothing_applicable'));
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    setStatusMsg(null);
    const applied: PresetDiffLine[] = [];
    try {
      const edits = applicableEdits(diff);
      if (edits.length > 0) {
        await applyConfigEdits(edits);
        applied.push(...diff.filter((l) => l.status === 'applicable' && l.via === 'config-edit'));
      }
      const sandboxLine = diff.find((l) => l.status === 'applicable' && l.via === 'sandbox-profile');
      if (sandboxLine) {
        const res = (await bridge.fetchRaw('/api/v1/config/sandbox-profile', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ profile: String(sandboxLine.desired) }),
        })) as { profile?: string; error?: string; warning?: string };
        if (res?.error) throw new Error(plainConfigError(res.error, lang));
        applied.push(sandboxLine);
        if (res?.warning) setErrorMsg(res.warning);
      }
      persistRollback(preset.id, applied);
      const outcome = applyOutcome(diff, applied);
      setStatusMsg(outcome.message[lang]);
      notify(outcome.message[lang], 'info');
      await load();
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorMsg(msg);
      notify(msg, 'error');
      if (applied.length > 0) persistRollback(preset.id, applied);
    } finally {
      setBusy(false);
    }
  };

  const handleRollback = async () => {
    if (!bridge || busy || appliedLines.length === 0) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      await applyConfigEdits(rollbackEdits(appliedLines));
      const profile = rollbackSandboxProfile(appliedLines);
      if (profile) {
        const res = (await bridge.fetchRaw('/api/v1/config/sandbox-profile', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ profile }),
        })) as { error?: string };
        if (res?.error) throw new Error(plainConfigError(res.error, lang));
      }
      const nonReversible = nonReversibleLines(appliedLines).length;
      persistRollback(preset.id, []);
      const msg =
        nonReversible > 0
          ? `${t('modes.rolled_back')} ${t('modes.rollback_partial')} (${nonReversible})`
          : t('modes.rolled_back');
      setStatusMsg(msg);
      notify(msg, 'info');
      await load();
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorMsg(msg);
      notify(msg, 'error');
    } finally {
      setBusy(false);
    }
  };

  const handleMinorNotice = async () => {
    if (!bridge || busy) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      await bridge.fetchRaw('/api/v1/coloquio/channels/general/post', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          author_id: 'operator',
          role: 'operator',
          content: MINOR_AGENT_NOTICE[lang],
          metadata: '',
        }),
      });
      setStatusMsg(t('modes.minor_notice_sent'));
      notify(t('modes.minor_notice_sent'), 'info');
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorMsg(msg);
      notify(msg, 'error');
    } finally {
      setBusy(false);
    }
  };

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(pendingSnippet);
      setStatusMsg(t('modes.copied'));
    } catch {
      setErrorMsg(t('modes.copy_failed'));
    }
  };

  const stateLabel = (line: PresetDiffLine): string => {
    if (line.status === 'already') return t('modes.state_already');
    if (line.status === 'applicable') return t('modes.state_applicable');
    if (line.status === 'unknown-key') return t('modes.state_unknown');
    return t('modes.state_pending');
  };

  return (
    <section aria-labelledby="operator-modes-heading" className="space-y-4 font-sans">
      <div className="border border-border bg-card p-4 rounded-lg shadow-sm">
        <h3 id="operator-modes-heading" className="text-base font-bold text-foreground">
          {t('modes.title')}
        </h3>
        <p className="text-sm text-muted-foreground mt-1 leading-relaxed">{t('modes.intro')}</p>
        <p className="text-xs text-muted-foreground mt-2 leading-relaxed">{t('modes.audit_note')}</p>
      </div>

      <div aria-live="polite" className="space-y-2">
        {statusMsg && (
          <p className="flex items-start gap-2 text-sm text-foreground border border-border bg-card rounded-lg p-3">
            <CheckCircle2 className="w-4 h-4 shrink-0 mt-0.5" aria-hidden="true" />
            <span>{statusMsg}</span>
          </p>
        )}
        {errorMsg && (
          <p role="alert" className="flex items-start gap-2 text-sm text-foreground border border-destructive/50 bg-card rounded-lg p-3">
            <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5" aria-hidden="true" />
            <span>{errorMsg}</span>
          </p>
        )}
      </div>

      {phase === 'loading' && <p className="text-sm text-muted-foreground">{t('modes.loading')}</p>}
      {phase === 'error' && (
        <div role="alert" className="border border-destructive/50 bg-card rounded-lg p-4 space-y-2">
          <p className="text-sm font-semibold text-foreground">{t('modes.load_error')}</p>
          {loadError && <p className="text-sm text-muted-foreground">{loadError}</p>}
          <button
            type="button"
            onClick={() => void load()}
            className="px-3 py-1.5 rounded-md text-sm font-semibold border border-border bg-muted/50 text-foreground cursor-pointer focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
          >
            {t('common.actions.retry')}
          </button>
        </div>
      )}

      {phase === 'ready' && (
        <>
          <fieldset className="border border-border bg-card rounded-lg p-4 shadow-sm">
            <legend className="text-sm font-bold text-foreground px-1">{t('modes.choose')}</legend>
            <div className="flex flex-wrap gap-2 mt-1">
              {OPERATOR_PRESETS.map((p) => (
                <button
                  key={p.id}
                  type="button"
                  aria-pressed={p.id === selectedId}
                  onClick={() => selectPreset(p.id)}
                  className={cn(
                    'px-3 py-2 rounded-md text-sm font-semibold border cursor-pointer focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none',
                    p.id === selectedId
                      ? 'bg-primary text-primary-foreground border-primary'
                      : 'bg-muted/50 border-border text-foreground hover:bg-muted',
                  )}
                >
                  {p.name[lang]}
                </button>
              ))}
            </div>
            <p className="text-sm text-foreground mt-3 leading-relaxed">{preset.summary[lang]}</p>
            <p className="text-sm text-muted-foreground mt-2 leading-relaxed">
              <strong className="text-foreground">{t('modes.limits')}:</strong> {preset.limits[lang]}
            </p>
          </fieldset>

          <div className="border border-border bg-card rounded-lg p-4 shadow-sm overflow-x-auto">
            <h4 className="text-sm font-bold text-foreground">{t('modes.diff_title')}</h4>
            <table className="w-full text-sm mt-3 border-collapse">
              <thead>
                <tr className="text-left text-muted-foreground">
                  <th scope="col" className="py-2 pr-3 font-semibold">{t('modes.col_switch')}</th>
                  <th scope="col" className="py-2 pr-3 font-semibold">{t('modes.col_now')}</th>
                  <th scope="col" className="py-2 pr-3 font-semibold">{t('modes.col_after')}</th>
                  <th scope="col" className="py-2 font-semibold">{t('modes.col_state')}</th>
                </tr>
              </thead>
              <tbody>
                {diff.map((line) => (
                  <tr key={line.key} className="border-t border-border align-top">
                    <td className="py-2 pr-3">
                      <span className="font-mono text-xs text-foreground">{line.key}</span>
                      <span className="block text-muted-foreground leading-relaxed">{line.plain[lang]}</span>
                      {line.reason && line.status !== 'already' && (
                        <span className="block text-muted-foreground leading-relaxed">{line.reason[lang]}</span>
                      )}
                    </td>
                    <td className="py-2 pr-3 font-mono text-xs text-foreground">{renderValue(line.current)}</td>
                    <td className="py-2 pr-3 font-mono text-xs text-foreground">{renderValue(line.desired)}</td>
                    <td className="py-2">
                      <span className="inline-block px-2 py-0.5 rounded border border-border bg-muted/50 text-foreground text-xs font-semibold">
                        {stateLabel(line)}
                      </span>
                      {line.requiresRestart && line.status !== 'already' && (
                        <span className="block text-xs text-muted-foreground mt-1">{t('modes.restart')}</span>
                      )}
                      {line.dangerous && line.status !== 'already' && (
                        <span className="flex items-center gap-1 text-xs font-semibold text-foreground mt-1">
                          <ShieldAlert className="w-3.5 h-3.5" aria-hidden="true" />
                          {t('modes.dangerous')}
                        </span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          {pendingSnippet && (
            <div className="border border-border bg-card rounded-lg p-4 shadow-sm">
              <h4 className="text-sm font-bold text-foreground">{t('modes.pending_toml')}</h4>
              <pre className="mt-2 p-3 rounded-md bg-muted/50 border border-border text-xs font-mono text-foreground overflow-x-auto" tabIndex={0}>
                {pendingSnippet}
              </pre>
              <button
                type="button"
                onClick={() => void handleCopy()}
                className="mt-2 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-semibold border border-border bg-muted/50 text-foreground cursor-pointer focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
              >
                <Copy className="w-4 h-4" aria-hidden="true" />
                {t('modes.copy_toml')}
              </button>
            </div>
          )}

          {preset.unavailable.length > 0 && (
            <div className="border border-border bg-card rounded-lg p-4 shadow-sm">
              <h4 className="text-sm font-bold text-foreground flex items-center gap-2">
                <Info className="w-4 h-4" aria-hidden="true" />
                {t('modes.unavailable_title')}
              </h4>
              <ul className="mt-2 space-y-2 text-sm leading-relaxed">
                {preset.unavailable.map((u) => (
                  <li key={u.id} data-testid={`unavailable-${u.id}`}>
                    <span className="text-foreground">{u.plain[lang]}</span>{' '}
                    <span className="text-muted-foreground">{u.resolution[lang]}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}

          {preset.id === 'minor' && (
            <div className="border border-border bg-card rounded-lg p-4 shadow-sm space-y-3">
              <h4 className="text-sm font-bold text-foreground">{t('modes.minor_examples')}</h4>
              <ul className="text-sm space-y-1 leading-relaxed">
                {['image.generate (dibujo / drawing)', 'bash.execute'].map((tool) => {
                  const v = minorToolVerdict(tool);
                  return (
                    <li key={tool}>
                      <span className="font-mono text-xs text-foreground">{tool}</span>
                      {' — '}
                      <span className="text-muted-foreground">{v.plain[lang]}</span>
                    </li>
                  );
                })}
              </ul>
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleMinorNotice()}
                className="px-3 py-2 rounded-md text-sm font-semibold border border-border bg-muted/50 text-foreground cursor-pointer disabled:opacity-60 focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
              >
                {t('modes.minor_notice')}
              </button>
            </div>
          )}

          {hasDangerous && (
            <label className="flex items-start gap-2 border border-border bg-card rounded-lg p-4 text-sm text-foreground cursor-pointer">
              <input
                type="checkbox"
                checked={confirmDangerous}
                onChange={(e) => setConfirmDangerous(e.target.checked)}
                className="mt-0.5 w-4 h-4 focus-visible:ring-2 focus-visible:ring-primary"
              />
              <span>{t('modes.confirm_dangerous')}</span>
            </label>
          )}

          {hasUnknown && (
            <p className="text-sm text-muted-foreground leading-relaxed">{t('modes.unknown_note')}</p>
          )}
          {appliedLines.length > 0 && (
            <p className="text-sm text-muted-foreground leading-relaxed">
              {t('modes.rollback_stored')}
              {storedRollback?.presetId ? ` (${storedRollback.presetId})` : ''}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              disabled={busy || (hasDangerous && !confirmDangerous)}
              onClick={() => void handleApply()}
              className="px-4 py-2 rounded-md text-sm font-bold bg-primary text-primary-foreground cursor-pointer disabled:opacity-60 disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
            >
              {busy ? t('modes.applying') : t('modes.apply')}
            </button>
            {appliedLines.length > 0 && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleRollback()}
                className="inline-flex items-center gap-1.5 px-4 py-2 rounded-md text-sm font-semibold border border-border bg-muted/50 text-foreground cursor-pointer disabled:opacity-60 focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
              >
                <RotateCcw className="w-4 h-4" aria-hidden="true" />
                {t('modes.rollback')}
              </button>
            )}
          </div>
        </>
      )}
    </section>
  );
}
