import React, { useState, lazy, Suspense } from 'react';
import { Cpu, Link2, Plug, Loader2 } from 'lucide-react';
import type { Guild, NexusBridge, NexusEvent } from '../lib/nexus-bridge';
import { ToolsList } from './ToolsList';
import { useT } from '../i18n';

const GuildsTab = lazy(() => import('./GuildsTab').then(m => ({ default: m.GuildsTab })));
const ConnectorsTab = lazy(() => import('./ConnectorsTab').then(m => ({ default: m.ConnectorsTab })));
const McpRegistryPanel = lazy(() => import('./McpRegistryPanel').then(m => ({ default: m.McpRegistryPanel })));

interface GuildsConsolidatedProps {
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
  events: NexusEvent[];
  /** Sin lista (pantalla de diagnóstico) se abre directamente la vista avanzada. */
  guilds?: Guild[];
  refresh?: () => Promise<void> | void;
}

export function GuildsConsolidated(props: GuildsConsolidatedProps) {
  const { t } = useT();
  const [subTab, setSubTab] = useState(props.guilds ? 'list' : 'guilds');

  return (
    <div className="space-y-6">
      {/* Sub Navigation */}
      <div className="flex border-b border-border pb-2 gap-2 flex-wrap">
        {props.guilds && <button
          onClick={() => setSubTab('list')}
          className={`flex items-center gap-2 px-4 py-2 text-xs font-semibold rounded-lg focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none border transition-all ${
            subTab === 'list'
              ? 'bg-primary/10 border-primary/30 text-primary'
              : 'bg-muted/50 border-border text-muted-foreground hover:text-foreground'
          }`}
        >
          {t('mytools.tab')}
        </button>}
        <button
          onClick={() => setSubTab('guilds')}
          className={`flex items-center gap-2 px-4 py-2 text-xs font-semibold rounded-lg focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none border transition-all ${
            subTab === 'guilds'
              ? 'bg-primary/10 border-primary/30 text-primary'
              : 'bg-muted/50 border-border text-muted-foreground hover:text-foreground'
          }`}
        >
          <Cpu className="w-3.5 h-3.5" />
          {t('mytools.advanced')}
        </button>
        <button
          onClick={() => setSubTab('connectors')}
          className={`flex items-center gap-2 px-4 py-2 text-xs font-semibold rounded-lg focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none border transition-all ${
            subTab === 'connectors'
              ? 'bg-primary/10 border-primary/30 text-primary'
              : 'bg-muted/50 border-border text-muted-foreground hover:text-foreground'
          }`}
        >
          <Link2 className="w-3.5 h-3.5" />
          {t('mytools.connectors')}
        </button>
        <button
          onClick={() => setSubTab('mcp')}
          className={`flex items-center gap-2 px-4 py-2 text-xs font-semibold rounded-lg focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none border transition-all ${
            subTab === 'mcp'
              ? 'bg-primary/10 border-primary/30 text-primary'
              : 'bg-muted/50 border-border text-muted-foreground hover:text-foreground'
          }`}
        >
          <Plug className="w-3.5 h-3.5" />
          {t('mytools.catalog')}
        </button>
      </div>

      {/* Tab Panels */}
      <div>
        <Suspense fallback={
          <div className="flex items-center justify-center py-12 text-muted-foreground text-xs font-mono gap-2">
            <Loader2 className="w-4 h-4 animate-spin text-primary" />
            <span>Cargando...</span>
          </div>
        }>
          {subTab === 'list' && props.guilds && (
            <ToolsList guilds={props.guilds} bridge={props.bridge} notify={props.notify} refresh={props.refresh ?? (() => {})} />
          )}
          {subTab === 'guilds' && (
            <GuildsTab
              bridge={props.bridge}
              notify={props.notify}
              events={props.events}
            />
          )}
          {subTab === 'connectors' && (
            <ConnectorsTab
              notify={props.notify}
            />
          )}
          {subTab === 'mcp' && (
            <McpRegistryPanel
              bridge={props.bridge}
              notify={props.notify}
              events={props.events}
            />
          )}
        </Suspense>
      </div>
    </div>
  );
}
export default GuildsConsolidated;
