import React, { useState, useEffect, useCallback } from 'react';
import { NexusBridge } from '../../lib/nexus-bridge';
import { cn } from '../../lib/utils';
import { useT } from '../../i18n';

// U-PANEL-PERMISOS-OPERADOR (T7614 + decision TL T7657): seccion nueva dentro
// de SettingsTab. Reglas de producto del TL: los permisos peligrosos solo por
// decision del operador con aviso claro y reversible; nada activo por defecto;
// ningun secreto en el panel. Rutas verificadas: GET /api/v1/federation/peers
// y PUT /api/v1/federation/peers/{name}/permissions (api_v1/routes.rs:229,232);
// validacion espejo de validate_permissions (federation/permissions.rs:114-152);
// familias peligrosas bash/filesystem/code (permissions.rs:111). La seccion acl
// (trust_agent_id_header) esta bloqueada por API (allow-list S03, api_admin.rs:
// 769-816; config_safe.rs sin claves acl) => aqui solo se informa.

interface OperatorPermissionsPanelProps {
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
}

interface PeerPermissions {
  sync_spaces?: unknown[];
  dispatch_allow?: string[];
}

interface PeerPermRow {
  name: string;
  approved?: boolean;
  permissions?: PeerPermissions | string;
  [k: string]: unknown;
}

const DANGEROUS_FAMILIES = ['bash', 'filesystem', 'code'];

function parsePeerPermissions(p: PeerPermRow): PeerPermissions | null {
  if (!p.permissions) return null;
  if (typeof p.permissions === 'string') {
    try {
      return JSON.parse(p.permissions) as PeerPermissions;
    } catch {
      return null;
    }
  }
  return p.permissions;
}

// Reglas del kernel (validate_permissions): forma exacta guild.tool, sin
// comodines. Reflejarlas aqui da feedback antes del 400.
function validateEntry(e: string): boolean {
  const t = e.trim();
  if (!t || t.includes('*')) return false;
  const parts = t.split('.');
  return parts.length === 2 && parts[0].length > 0 && parts[1].length > 0;
}

function isDangerous(entry: string): boolean {
  const e = String(entry).trim();
  return DANGEROUS_FAMILIES.some((f) => e.startsWith(f + '.'));
}

export function OperatorPermissionsPanel({ bridge, notify }: OperatorPermissionsPanelProps) {
  const { t } = useT();
  const [peers, setPeers] = useState<PeerPermRow[] | null>(null);
  // U-PANEL-PERMISOS-OPE: forma tipada de las claves de seguridad que el panel
  // lee (SCHEMA de config_safe.rs: security.acl.trust_agent_id_header y
  // security.bash.allow_interpreters); el resto via index signature.
  const [config, setConfig] = useState<{
    security?: {
      acl?: { trust_agent_id_header?: boolean };
      bash?: { allow_interpreters?: boolean };
      [k: string]: unknown;
    };
  } | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Nada activo por defecto: los controles de edicion solo existen con el
  // modo operador encendido a mano (interruptor reversible, con aviso).
  const [operatorMode, setOperatorMode] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [draft, setDraft] = useState<string>('');

  const load = useCallback(async () => {
    if (!bridge) return;
    try {
      const [peersData, configData] = await Promise.all([
        bridge.fetchRaw('/api/v1/federation/peers'),
        bridge.getConfig(),
      ]);
      setPeers(Array.isArray(peersData) ? peersData : (peersData?.peers ?? []));
      setConfig(configData);
      setError(null);
    } catch (e) {
      setError(String(e));
      setPeers([]);
      setConfig(null);
    }
  }, [bridge]);

  useEffect(() => {
    load();
  }, [load]);

  const save = async (name: string) => {
    if (!bridge) return;
    let parsed: PeerPermissions;
    try {
      parsed = JSON.parse(draft) as PeerPermissions;
    } catch {
      notify(t('settings.permissions.invalid_json'), 'error');
      return;
    }
    for (const entry of parsed.dispatch_allow ?? []) {
      if (!validateEntry(String(entry))) {
        notify(t('settings.permissions.invalid_entry'), 'error');
        return;
      }
    }
    try {
      await bridge.fetchRaw('/api/v1/federation/peers/' + encodeURIComponent(name) + '/permissions', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(parsed),
      });
      notify(t('settings.permissions.saved'), 'info');
      setEditing(null);
      load();
    } catch (e) {
      notify(String(e), 'error');
    }
  };

  return (
    <div className="space-y-6 p-4" data-testid="operator-permissions-panel">
      <section>
        <h2 className="text-lg font-semibold">{t('settings.permissions.dispatch_title')}</h2>
        <p className="text-sm text-muted-foreground">{t('settings.permissions.dispatch_help')}</p>

        <div className="mt-2 rounded border border-amber-300 bg-amber-50 p-3 dark:border-amber-700 dark:bg-amber-950">
          <label className="flex items-center gap-2 text-sm font-medium">
            <input
              type="checkbox"
              role="switch"
              aria-label={t('settings.permissions.operator_mode')}
              checked={operatorMode}
              onChange={(ev) => setOperatorMode(ev.target.checked)}
              data-testid="operator-mode-switch"
            />
            {t('settings.permissions.operator_mode')}
          </label>
          {operatorMode && (
            <p className="mt-1 text-xs text-amber-800 dark:text-amber-200" role="alert">
              {t('settings.permissions.operator_warning')}
            </p>
          )}
        </div>

        {error && <p className="text-sm text-red-500" role="alert">{error}</p>}
        {peers === null ? (
          <p className="text-sm">{t('settings.permissions.loading')}</p>
        ) : peers.length === 0 ? (
          <p className="text-sm">{t('settings.permissions.no_peers')}</p>
        ) : (
          <ul className="space-y-2">
            {peers.map((p) => {
              const perms = parsePeerPermissions(p);
              const dangerous = (perms?.dispatch_allow ?? []).filter(isDangerous);
              return (
                <li key={String(p.name)} className="rounded border p-3" data-testid={'peer-' + p.name}>
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-sm">{String(p.name)}</span>
                    {operatorMode && (
                      <button
                        type="button"
                        className="rounded border px-2 py-1 text-xs"
                        onClick={() => {
                          setEditing(String(p.name));
                          setDraft(JSON.stringify(perms ?? { sync_spaces: [], dispatch_allow: [] }, null, 2));
                        }}
                      >
                        {t('settings.permissions.edit')}
                      </button>
                    )}
                  </div>
                  {perms === null ? (
                    <p className="text-xs text-muted-foreground">{t('settings.permissions.no_perms')}</p>
                  ) : (
                    <div className="mt-1 flex flex-wrap items-center gap-1">
                      {(perms.dispatch_allow ?? []).map((e) => (
                        <span
                          key={String(e)}
                          className={cn(
                            'rounded px-1.5 py-0.5 text-xs',
                            isDangerous(String(e))
                              ? 'bg-red-100 text-red-800 dark:bg-red-900 dark:text-red-200'
                              : 'bg-muted'
                          )}
                        >
                          {String(e)}
                        </span>
                      ))}
                      {dangerous.length > 0 && (
                        <span className="text-xs text-red-600" role="status">
                          {t('settings.permissions.danger_warning')}
                        </span>
                      )}
                    </div>
                  )}
                  {operatorMode && editing === String(p.name) && (
                    <div className="mt-2 space-y-2">
                      <textarea
                        className="w-full rounded border p-2 font-mono text-xs"
                        rows={8}
                        value={draft}
                        onChange={(ev) => setDraft(ev.target.value)}
                        aria-label={'permisos de ' + p.name}
                      />
                      <div className="flex gap-2">
                        <button
                          type="button"
                          className="rounded bg-primary px-3 py-1 text-xs text-primary-foreground"
                          onClick={() => save(String(p.name))}
                        >
                          {t('settings.permissions.save')}
                        </button>
                        <button
                          type="button"
                          className="rounded border px-3 py-1 text-xs"
                          onClick={() => setEditing(null)}
                        >
                          {t('settings.permissions.cancel')}
                        </button>
                      </div>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section>
        <h2 className="text-lg font-semibold">{t('settings.permissions.xagent_title')}</h2>
        <p className="text-sm text-muted-foreground">{t('settings.permissions.xagent_help')}</p>
      </section>

      <section>
        <h2 className="text-lg font-semibold">{t('settings.permissions.sandbox_title')}</h2>
        <p className="text-sm text-muted-foreground">{t('settings.permissions.sandbox_help')}</p>
      </section>

      {operatorMode && (
        <>)
          <section>
            <h2 className="text-lg font-semibold">{t('settings.permissions.trust_agent_id_title')}</h2>
            <p className="text-sm text-muted-foreground">{t('settings.permissions.trust_agent_id_help')}</p>
            <div className="mt-2 rounded border border-amber-300 bg-amber-50 p-3 dark:border-amber-700 dark:bg-amber-950">
              <label className="flex items-center gap-2 text-sm font-medium">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={t('settings.permissions.trust_agent_id_label')}
                  checked={config?.security?.acl?.trust_agent_id_header === true}
                  onChange={async (ev) => {
                    if (!bridge) return;
                    try {
                      await bridge.setConfig('security.acl.trust_agent_id_header', ev.target.checked);
                      notify(t('settings.permissions.saved'), 'info');
                      load();
                    } catch (e) {
                      notify(String(e), 'error');
                    }
                  }}
                  data-testid="trust-agent-id-toggle"
                  disabled={!bridge}
                />
                {t('settings.permissions.trust_agent_id_label')}
              </label>
              <p className="mt-1 text-xs text-amber-800 dark:text-amber-200" role="alert">
                {t('settings.permissions.trust_agent_id_warning')}
              </p>
            </div>
          </section>

          <section>
            <h2 className="text-lg font-semibold">{t('settings.permissions.bash_interpreters_title')}</h2>
            <p className="text-sm text-muted-foreground">{t('settings.permissions.bash_interpreters_help')}</p>
            <div className="mt-2 rounded border border-amber-300 bg-amber-50 p-3 dark:border-amber-700 dark:bg-amber-950">
              <label className="flex items-center gap-2 text-sm font-medium">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={t('settings.permissions.bash_interpreters_label')}
                  checked={config?.security?.bash?.allow_interpreters === true}
                  onChange={async (ev) => {
                    if (!bridge) return;
                    try {
                      await bridge.setConfig('security.bash.allow_interpreters', ev.target.checked);
                      notify(t('settings.permissions.saved'), 'info');
                      load();
                    } catch (e) {
                      notify(String(e), 'error');
                    }
                  }}
                  data-testid="bash-interpreters-toggle"
                  disabled={!bridge}
                />
                {t('settings.permissions.bash_interpreters_label')}
              </label>
              <p className="mt-1 text-xs text-amber-800 dark:text-amber-200" role="alert">
                {t('settings.permissions.bash_interpreters_warning')}
              </p>
            </div>
          </section>
        </>
      )}
    </div>
  );
}

export default OperatorPermissionsPanel;
