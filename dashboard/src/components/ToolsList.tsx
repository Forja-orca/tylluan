import { useState } from 'react';
import type { Guild, NexusBridge } from '../lib/nexus-bridge';
import { useT } from '../i18n';

interface ToolsListProps {
  guilds: Guild[];
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
  refresh: () => Promise<void> | void;
}

const BUTTON = 'min-h-9 min-w-24 px-3.5 rounded-lg border border-border text-xs font-semibold text-foreground hover:bg-muted cursor-pointer disabled:opacity-50 disabled:cursor-wait focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none';

export function ToolsList({ guilds, bridge, notify, refresh }: ToolsListProps) {
  const { t } = useT();
  const [query, setQuery] = useState('');
  const [busy, setBusy] = useState<string | null>(null);
  const running = guilds.filter((g) => g.running).length;
  const shown = guilds
    .filter((g) => g.name.toLowerCase().includes(query.trim().toLowerCase()))
    .sort((a, b) => Number(b.running) - Number(a.running) || a.name.localeCompare(b.name));

  const toggle = async (g: Guild) => {
    if (!bridge) return;
    const failed = g.running ? 'mytools.stop_fail' : 'mytools.start_fail';
    setBusy(g.name);
    try {
      await (g.running ? bridge.stopGuild(g.name) : bridge.startGuild(g.name));
      await refresh();
    } catch (e) {
      notify(t(failed).replace('{0}', g.name).replace('{1}', e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="space-y-3.5 max-w-5xl font-sans">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-xl font-bold text-foreground">
            {guilds.length === 0 ? t('mytools.empty_title') : t('mytools.title').replace('{0}', String(running)).replace('{1}', String(guilds.length))}
          </h1>
          <p className="text-xs text-muted-foreground">{t('mytools.help')}</p>
        </div>
        <input
          type="search"
          aria-label={t('mytools.search')}
          placeholder={t('mytools.search')}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className="min-h-9 w-full sm:w-64 px-3 rounded-lg border border-border bg-card text-sm text-foreground focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
        />
      </div>

      {shown.length === 0 ? (
        <p className="bg-card border border-border rounded-xl p-4 text-sm text-muted-foreground">
          {t(guilds.length === 0 ? 'mytools.none_loaded' : 'mytools.no_match')}
        </p>
      ) : (
        <ul className="bg-card border border-border rounded-xl px-4 divide-y divide-border">
          {shown.map((g) => (
            <li key={g.name} className="flex items-center gap-3 py-2.5">
              <span aria-hidden="true" className={`w-2 h-2 rounded-full shrink-0 ${g.running ? 'bg-emerald-600' : 'bg-border'}`} />
              <div className="flex-1 min-w-0">
                <p className="text-sm font-mono text-foreground truncate">{g.name}</p>
                <p className="text-xs text-muted-foreground">
                  {g.running ? t('mytools.on').replace('{0}', String(g.tools_count)).replace('{1}', String(g.total_calls ?? 0)) : t('mytools.off')}
                </p>
              </div>
              {g.always_on ? (
                <span className="text-xs text-muted-foreground">{t('mytools.always')}</span>
              ) : (
                <button
                  type="button"
                  aria-label={`${t(g.running ? 'mytools.stop' : 'mytools.start')} ${g.name}`}
                  disabled={busy === g.name || !bridge}
                  onClick={() => void toggle(g)}
                  className={BUTTON}
                >
                  {t(g.running ? 'mytools.stop' : 'mytools.start')}
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
