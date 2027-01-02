import { useCallback, useEffect, useState } from 'react';
import type { NexusBridge } from '../lib/nexus-bridge';
import { homeAttention, type HomeHealth } from '../lib/home';
import { usePolling } from '../hooks/usePolling';
import { useT } from '../i18n';
import { Bosque } from './bosque/Bosque';
import type { Seccion } from './bosque/secciones';

interface HomeTabProps {
  bridge: NexusBridge | null;
  online: boolean;
  contradictions: number | null;
  healthDetailed: Record<string, unknown> | null;
  onOpen: (tab: string, section?: string) => void;
}

interface Message {
  msg_id: string;
  author_id: string;
  content: string;
}

const fmt = (n: number | undefined, lang: string) =>
  typeof n === 'number' ? n.toLocaleString(lang === 'es' ? 'es-ES' : 'en-GB') : '—';

const BUTTON = 'min-h-9 px-3.5 rounded-lg border text-xs font-semibold cursor-pointer focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none';

export function HomeTab({ bridge, online, contradictions, healthDetailed, onOpen }: HomeTabProps) {
  const { t, lang } = useT();
  const [messages, setMessages] = useState<Message[]>([]);
  // undefined = consultando; null = la consulta falló.
  const [approvals, setApprovals] = useState<number | null | undefined>(undefined);
  const [coloquioError, setColoquioError] = useState(false);
  const health = healthDetailed as HomeHealth | null;
  const items = homeAttention({ online, approvals: approvals === undefined ? 0 : approvals, contradictions, health });
  const silva = health?.components?.silva;
  const guilds = health?.components?.guilds;

  const load = useCallback(async () => {
    if (!bridge) return;
    try {
      const pending = (await bridge.fetchRaw('/api/v1/approvals', {})) as { approvals?: unknown[] };
      setApprovals(Array.isArray(pending?.approvals) ? pending.approvals.length : null);
    } catch (e) {
      console.error('[Home] aprobaciones', e);
      setApprovals(null);
    }
    try {
      const data = (await bridge.fetchRaw('/api/v1/coloquio/channels/general/messages?limit=3', {})) as { messages?: Message[] };
      setMessages([...(data.messages ?? [])].slice(-3).reverse());
      setColoquioError(false);
    } catch (e) {
      setColoquioError(true);
      console.error('[Home] coloquio', e);
    }
  }, [bridge]);

  useEffect(() => {
    void load();
  }, [load]);
  usePolling('home-coloquio', load, { interval: 'medium', enabled: !!bridge });

  const pide = (tab: string) => items.some((a) => a.tab === tab);
  const raizDe = (tab: string, nombre: string, detalle: string): Seccion => ({ tab, nombre, detalle, aviso: pide(tab) });
  const secciones: Seccion[] = [
    raizDe('memory', t('app.tabs.memory'), t('bosque.memoria').replace('{0}', fmt(silva?.nodes, lang))),
    raizDe('coloquio', t('app.tabs.coloquio'), coloquioError ? t('bosque.sin_dato') : messages[0] ? t('bosque.ultimo').replace('{0}', messages[0].author_id) : '—'),
    raizDe('approvals', t('app.tabs.approvals'), t('bosque.pendientes').replace('{0}', fmt(approvals ?? undefined, lang))),
    raizDe('tools', t('app.tabs.tools'), guilds ? t('bosque.herramientas').replace('{0}', fmt(guilds.active, lang)).replace('{1}', fmt(guilds.total, lang)) : '—'),
    raizDe('settings', t('app.tabs.settings'), !online || !health ? t('bosque.sin_dato') : pide('settings') ? t('bosque.revisar') : t('bosque.en_orden')),
  ];

  const figures: Array<[string, string]> = [
    [fmt(silva?.nodes, lang), t('home.memories')],
    [fmt(silva?.edges, lang), t('home.links')],
    [guilds ? `${fmt(guilds.active, lang)} / ${fmt(guilds.total, lang)}` : '—', t('home.running')],
    [fmt(approvals ?? undefined, lang), t('home.approvals')],
  ];

  return (
    <div className="space-y-3.5 max-w-5xl font-sans">
      <h1 className="text-xl font-bold text-foreground">
        {items.length === 0
          ? t(online && health && approvals !== undefined ? 'home.nothing' : 'home.loading')
          : items.length === 1 ? t('home.one') : t('home.many').replace('{0}', String(items.length))}
      </h1>

      {coloquioError && (
        <div role="alert" className="rounded-md border border-amber-400/50 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
          {t('home.coloquio_error')}
        </div>
      )}

      {items.length > 0 && (
        <section aria-label={t('home.decide')} className="bg-card border border-border rounded-xl p-4">
          <h2 className="text-xs font-semibold text-muted-foreground mb-1">{t('home.decide')}</h2>
          <ul className="divide-y divide-border">
            {items.map((item, i) => (
              <li key={item.id} className="flex items-center gap-3 py-2.5">
                <div className="flex-1 min-w-0">
                  <p className="text-sm text-foreground">{t(`home.${item.id}.title`).replace('{0}', String(item.count ?? ''))}</p>
                  <p className="text-xs text-muted-foreground">{t(`home.${item.id}.why`)}</p>
                </div>
                <button
                  type="button"
                  onClick={() => onOpen(item.tab, item.section)}
                  className={`${BUTTON} ${i === 0 ? 'bg-primary border-primary text-primary-foreground' : 'border-border text-foreground hover:bg-muted'}`}
                >
                  {t(`home.${item.id}.action`)}
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}

      <Bosque etiqueta={t('bosque.titulo')} secciones={secciones} onOpen={(tab) => onOpen(tab)} />

      <dl className="grid grid-cols-2 lg:grid-cols-4 gap-3.5">
        {figures.map(([value, label]) => (
          <div key={label} className="bg-card border border-border rounded-xl px-4 py-3.5 flex flex-col-reverse">
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd className="text-2xl font-mono font-semibold text-foreground tabular-nums">{value}</dd>
          </div>
        ))}
      </dl>

      {messages.length > 0 && (
        <section aria-label={t('home.messages')} className="bg-card border border-border rounded-xl p-4">
          <h2 className="text-xs font-semibold text-muted-foreground mb-1">{t('home.messages')}</h2>
          <ul className="divide-y divide-border">
            {messages.map((m) => (
              <li key={m.msg_id} className="flex items-center gap-3 py-2.5">
                <div className="flex-1 min-w-0">
                  <p className="text-sm text-foreground">{m.author_id}</p>
                  <p className="text-xs text-muted-foreground truncate">{m.content}</p>
                </div>
                <button type="button" onClick={() => onOpen('coloquio')} className={`${BUTTON} border-border text-foreground hover:bg-muted`}>
                  {t('home.open')}
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
