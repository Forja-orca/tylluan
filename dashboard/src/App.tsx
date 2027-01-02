import { useState, useEffect, useCallback, useMemo, useRef } from 'react'
import {
  LayoutDashboard,
  MessageSquare,
  ShieldCheck,
  Database,
  Settings,
  Wifi,
  AlertTriangle,
  Zap,
  Radio,
  Wrench,
  Bell,
  Sun,
  Moon,
  Monitor,
  Key,
  RefreshCw
} from 'lucide-react'
import { useNexus } from './hooks/useNexus'
import { useNexusSSE } from './hooks/useNexusSSE'
import { usePolling } from './hooks/usePolling'
import { useThemeManager } from './hooks/useThemeManager'
import { useHitlGrants } from './hooks/useHitlGrants'
import { useColoquioMentions } from './hooks/useColoquioMentions'
import { useSSEBridgeEvents } from './hooks/useSSEBridgeEvents'
import { HomeTab } from './components/HomeTab'
import { FondoRaiz } from './components/bosque/FondoRaiz'
import { COLOR_SECCION } from './components/bosque/secciones'
import { resolveTab, setSection } from './lib/home'
import { useAppStore } from './stores/useAppStore'
import { cn } from './lib/utils'
import { useT } from './i18n'
import { ErrorBoundary } from './components/ErrorBoundary'
import { AuthModal } from './components/ui/AuthModal'
import { HeaderInstanceBadge } from './components/ui/HeaderInstanceBadge'
import { MissingTokenBanner } from './components/ui/MissingTokenBanner'
import { StandbyGracefulBanner } from './components/ui/StandbyGracefulBanner'

import React, { lazy, Suspense } from 'react'
import { OverviewConsolidated } from './components/OverviewConsolidated'
import { TylluanLogo } from './components/TylluanLogo'
import DeviceStatusBadge from './components/DeviceStatusBadge'

// Lazy-loaded Views (Sovereign Views + Optional Diagnostic)
const ColoquioTab = lazy(() => import('./components/ColoquioTab').then(m => ({ default: m.ColoquioTab })))
const ApprovalsAndSecurityTab = lazy(() => import('./components/ApprovalsAndSecurityTab').then(m => ({ default: m.ApprovalsAndSecurityTab })))
const MemoryConsolidated = lazy(() => import('./components/MemoryConsolidated'))
const SettingsTab = lazy(() => import('./components/SettingsTab').then(m => ({ default: m.SettingsTab })))
const DiagnosticTab = lazy(() => import('./components/DiagnosticTab').then(m => ({ default: m.DiagnosticTab })))
const GuildsConsolidated = lazy(() => import('./components/GuildsConsolidated'))
const VisualControlRoom = lazy(() => import('./components/VisualControlRoom').then(m => ({ default: m.VisualControlRoom })))

function App() {
  const { activeTab, setActiveTab: setTab, toasts, addToast, kernelUptime, incrementUptime, coloquioUnread, setColoquioUnread, activeMentions, showMentionsDropdown, setShowMentionsDropdown } = useAppStore()
  const setActiveTab = useCallback((id: string) => {
    setTab(id)
  }, [setTab])

  const { theme, setTheme } = useThemeManager()

  const { t, lang, setLang } = useT()

  const {
    online, events, guilds, stats, memoryStats, approvals, approvalsUnknown,
    error,
    goldenSignals, guildsUtilization, memoryRetention, sloSummary,
    healthDetailed, sysStatus, interoception,
    bridge, loginWithMasterToken, pairWithCode, refreshData, clearLogs
  } = useNexus();

  const [retrying, setRetrying] = useState(false);
  const [devMode, setDevMode] = useState<boolean>(false);

  // 5b.1-a: dev_mode vive en config.nexus.dev_mode (/api/v1/config; NexusConfig
  // del kernel, config.rs:915/960). sysStatus NO trae dev_mode, asi que antes
  // se leia sysStatus.dev_mode (siempre undefined) y DiagnosticTab no se montaba.
  useEffect(() => {
    if (!bridge) return;
    const controller = new AbortController();
    const loadDevMode = async () => {
      try {
        const config = (await bridge.fetchRaw('/api/v1/config', { signal: controller.signal })) as Record<string, unknown> | null;
        const nexus = config?.nexus as Record<string, unknown> | undefined;
        setDevMode(Boolean(nexus?.dev_mode));
      } catch {
        // sin config accesible (offline/login/bridge mudo): dev_mode desconocido
        // y DiagnosticTab queda oculto (estado honesto, no inventado).
      }
    };
    void loadDevMode();
    return () => controller.abort();
  }, [bridge]);
  
  const handleTabChange = useCallback((id: string) => {
    // Los nombres antiguos de las pantallas técnicas abren su subsección
    if (id === 'control-room' || id === 'diagnostic' || id === 'lab') setSection('technical');
    setActiveTab(resolveTab(id));
  }, [setActiveTab]);

  // Una pestaña guardada que ya no existe no deja la pantalla en blanco
  useEffect(() => {
    if (resolveTab(activeTab) !== activeTab) setActiveTab(resolveTab(activeTab));
  }, [activeTab, setActiveTab]);

  useEffect(() => {
    const onSwitchTab = (event: Event) => {
      const id = (event as CustomEvent<string>).detail;
      if (id) handleTabChange(id);
    };
    window.addEventListener('nexus_switch_tab', onSwitchTab);

    // Support URL ?tab= query param for direct view access & headless audits
    const urlParams = new URLSearchParams(window.location.search);
    const queryTab = urlParams.get('tab');
    if (queryTab) handleTabChange(queryTab);

    return () => window.removeEventListener('nexus_switch_tab', onSwitchTab);
  }, [handleTabChange]);

  const [authModalOpen, setAuthModalOpen] = useState(false);
  const bellButtonRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!showMentionsDropdown) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setShowMentionsDropdown(false);
        bellButtonRef.current?.focus();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [showMentionsDropdown, setShowMentionsDropdown]);

  useEffect(() => {
    const onUnauthorized = () => {
      setAuthModalOpen(true);
    };
    window.addEventListener('nexus_unauthorized', onUnauthorized);
    return () => window.removeEventListener('nexus_unauthorized', onUnauthorized);
  }, []);

  const notify = useCallback((msg: string, type: 'info' | 'error' = 'info', guild?: string) => {
    addToast(msg, type, guild);
  }, [addToast]);

  const handleSaveToken = useCallback(async (token: string) => {
    // Oleada 2 bloque 1: login una vez, cookie HttpOnly; el token
    // maestro no se guarda en el navegador.
    // El bridge del contexto es null en el primer render sin sesion: se usa
    // la funcion del hook, que lee la referencia viva.
    const ok = await loginWithMasterToken(token);
    if (!ok) {
      notify('Token rechazado: revisa tu .tylluan-token e inténtalo otra vez', 'error');
      return;
    }
    setAuthModalOpen(false);
    notify('Sesión del panel abierta (cookie HttpOnly)', 'info');
    refreshData();
  }, [loginWithMasterToken, notify, refreshData]);

  const handlePair = useCallback(async (code: string) => {
    const ok = await pairWithCode(code);
    if (!ok) {
      notify('Código rechazado o caducado: mira el código actual en la consola del kernel', 'error');
      return;
    }
    setAuthModalOpen(false);
    notify('Sesión del panel abierta con el código de la consola', 'info');
    refreshData();
  }, [pairWithCode, notify, refreshData]);

  const { pendingGrant, setPendingGrant, handleApproveGrant } = useHitlGrants({ bridge, notify })
  useColoquioMentions({ notify })
  useSSEBridgeEvents({ notify })

  // SSE layer — resilient, with error_result -> toast routing
  const {
    connectionStatus,
    reconnectAttempts,
    standbyCountdownSecs,
    currentStepSecs,
    isProbing,
    triggerImmediateReconnect,
  } = useNexusSSE(bridge, {
    onError: useCallback((msg: string, guild?: string) => {
      notify(msg, 'error', guild);
    }, [notify]),
    maxEvents: 200,
  });

  const handleRetry = useCallback(async () => {
    setRetrying(true);
    try {
      triggerImmediateReconnect();
      await refreshData();
    } finally {
      setRetrying(false);
    }
  }, [refreshData, triggerImmediateReconnect]);

  const [lastRefresh, setLastRefresh] = useState(new Date());

  const formatUptime = (secs: number) => {
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    const s = secs % 60;
    return `${h}h ${m}m ${s}s`;
  };

  useEffect(() => {
    if (online) {
      setLastRefresh(new Date());
    }
  }, [online, stats, memoryStats]);

  // Page visibility listener — pauses CSS animations and sets low-power state when minimized/hidden
  useEffect(() => {
    const handleVisibility = () => {
      if (document.hidden) {
        document.documentElement.classList.add('page-hidden');
      } else {
        document.documentElement.classList.remove('page-hidden');
      }
    };
    document.addEventListener('visibilitychange', handleVisibility);
    handleVisibility();
    return () => document.removeEventListener('visibilitychange', handleVisibility);
  }, []);

  // Polling via centralized coordinator
  usePolling('app-uptime', incrementUptime, { interval: 'fast', enabled: online });
  usePolling('app-coloquio-unread', async () => {
    if (!bridge) return;
    try {
      const data = await bridge.getColoquioUnread('jose');
      setColoquioUnread(data.total_unread ?? 0);
    } catch {}
  }, { interval: 'quick', enabled: !!bridge && online });

  const [activeAgents, setActiveAgents] = useState<string[]>([]);

  usePolling('app-active-agents', async () => {
    if (!bridge) return;
    try {
      const data = await bridge.getColoquioThread("mision-activa") as { messages?: Array<Record<string, unknown>> };
      const msgs = (data.messages ?? []) as Array<{ created_at: number; author_id: string }>;
      const nowSecs = Math.floor(Date.now() / 1000);
      const active = Array.from(new Set(
        msgs
          .filter((m) => (nowSecs - m.created_at) < 1800)
          .map((m) => m.author_id)
      ));
      setActiveAgents(active);
    } catch {}
  }, { interval: 'medium', enabled: !!bridge && online });

  const getAgentDotColor = (agentId: string): string => {
    const cleanId = agentId.toLowerCase();
    if (cleanId.includes('claude')) return 'bg-orange-500';
    if (cleanId.includes('qwen')) return 'bg-blue-400';
    if (cleanId.includes('antigravity')) return 'bg-purple-500';
    if (cleanId.includes('buffy')) return 'bg-rose-500';
    if (cleanId.includes('opencode') || cleanId.includes('deepseek')) return 'bg-cyan-500';
    if (cleanId.includes('jose') || cleanId.includes('human')) return 'bg-amber-500';
    return 'bg-emerald-500';
  };

  // The 6 Sovereign Official Views (AG-12)
  const tabs = useMemo(() => {
    const baseTabs: Array<{
      id: string;
      name: string;
      icon: React.ComponentType<{ className?: string }>;
      badge?: number | '?' | null;
    }> = [
      { id: 'overview', name: t('app.tabs.overview'), icon: LayoutDashboard },
      { id: 'memory', name: t('app.tabs.memory'), icon: Database },
      { id: 'coloquio', name: t('app.tabs.coloquio'), icon: MessageSquare, badge: coloquioUnread > 0 ? coloquioUnread : null },
      { id: 'approvals', name: t('app.tabs.approvals'), icon: ShieldCheck, badge: approvalsUnknown ? '?' : approvals.length > 0 ? approvals.length : null },
      { id: 'tools', name: t('app.tabs.tools'), icon: Wrench },
      { id: 'settings', name: t('app.tabs.settings'), icon: Settings },
    ];

    return baseTabs;
  }, [coloquioUnread, approvals.length, approvalsUnknown, t]);

  return (
    <div className="min-h-screen bg-background text-foreground font-sans selection:bg-primary/20 overflow-x-hidden">
      {/* Top Navbar */}
      <header className="h-16 border-b border-border bg-card sticky top-0 z-50 px-3 sm:px-6 flex items-center justify-between overflow-x-hidden">
        <div className="flex items-center gap-4">
          <button
            type="button"
            aria-label={`Ir a ${t('app.tabs.overview')}`}
            className="flex items-center gap-2 group cursor-pointer rounded focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none"
            onClick={() => handleTabChange('overview')}
          >
            <TylluanLogo size="md" showText={true} animated={false} />
          </button>
        </div>

        <div className="flex min-w-0 items-center gap-1.5 sm:gap-2 md:gap-3">
          <div className="hidden 2xl:flex items-center gap-4 text-[11px] font-mono text-muted-foreground">
             <div className="flex flex-col items-end">
               <span className="opacity-70 text-[11px]">Activo</span>
               <span className="text-foreground">{online ? formatUptime(((sysStatus as unknown as { uptime_secs?: number } | null)?.uptime_secs) ?? kernelUptime) : '—'}</span>
             </div>
             <div className="h-6 w-px bg-border" />
             <div className="flex flex-col items-end">
               <span className="opacity-70 text-[11px]">Última Actualización</span>
               <span className="text-foreground">{lastRefresh.toLocaleTimeString()}</span>
             </div>
          </div>
          
          {activeAgents.length > 0 && (
            <div className="hidden sm:flex items-center gap-2 px-3 py-1.5 rounded bg-card border border-border text-[11px] font-mono text-muted-foreground">
              <span className="text-foreground font-semibold">{activeAgents.length} {activeAgents.length === 1 ? 'agente' : 'agentes'}</span>
              <div className="flex gap-1">
                {activeAgents.map(agent => (
                  <span
                    key={agent}
                    className={`w-1.5 h-1.5 rounded-full ${getAgentDotColor(agent)}`}
                    title={`@${agent} activo`}
                  />
                ))}
              </div>
            </div>
          )}

          <div className="hidden md:block">
            <DeviceStatusBadge bridge={bridge} online={online} />
          </div>

          <div
            role="status"
            aria-live="polite"
            className={cn(
              'hidden md:flex items-center gap-2 px-3 py-1.5 rounded border transition-colors',
              connectionStatus === 'connected'
                ? 'bg-card border-border text-foreground'
                : 'bg-amber-500/10 border-amber-500/30 text-amber-600 dark:text-amber-400'
            )}
          >
            {connectionStatus === 'connected'
              ? <Wifi className="w-3 h-3 text-emerald-400" aria-hidden="true" />
              : <Radio className="w-3 h-3 text-amber-400 animate-pulse" aria-hidden="true" />}
            <span className="text-[11px] font-semibold">
              {connectionStatus === 'connected'
                ? '● Conectado'
                : `▲ En espera (${standbyCountdownSecs}s)`}
            </span>
          </div>
          
          {/* Mobile Theme Toggle Button (< sm) */}
          <button
            type="button"
            aria-label={`Cambiar tema (actual: ${theme})`}
            onClick={() => {
              const nextTheme = theme === 'dark' ? 'light' : theme === 'light' ? 'system' : 'dark';
              setTheme(nextTheme);
            }}
            className="sm:hidden p-2 rounded border bg-card border-border text-muted-foreground hover:text-foreground transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none"
            title={`Tema: ${theme}. Clic para alternar.`}
            data-testid="mobile-theme-toggle-btn"
          >
            {theme === 'light' ? (
              <Sun className="w-4 h-4 text-amber-500" aria-hidden="true" />
            ) : theme === 'dark' ? (
              <Moon className="w-4 h-4 text-primary" aria-hidden="true" />
            ) : (
              <Monitor className="w-4 h-4 text-foreground" aria-hidden="true" />
            )}
          </button>

          {/* Desktop Theme Selector Toggle (>= sm) */}
          <div role="group" aria-label="Selector de Tema" className="flex items-center gap-1 bg-muted/60 border border-border rounded p-0.5">
            <button
              type="button"
              aria-label="Tema Claro"
              aria-pressed={theme === 'light'}
              onClick={() => setTheme('light')}
              className={cn(
                "p-1.5 rounded transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none",
                theme === 'light' ? "bg-card text-primary border border-border" : "text-muted-foreground hover:text-foreground"
              )}
              title="Tema Claro"
            >
              <Sun className="w-3.5 h-3.5" aria-hidden="true" />
            </button>
            <button
              type="button"
              aria-label="Tema Oscuro"
              aria-pressed={theme === 'dark'}
              onClick={() => setTheme('dark')}
              className={cn(
                "p-1.5 rounded transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none",
                theme === 'dark' ? "bg-card text-primary border border-border" : "text-muted-foreground hover:text-foreground"
              )}
              title="Tema Oscuro"
            >
              <Moon className="w-3.5 h-3.5" aria-hidden="true" />
            </button>
            <button
              type="button"
              aria-label="Tema del Sistema"
              aria-pressed={theme === 'system'}
              onClick={() => setTheme('system')}
              className={cn(
                "p-1.5 rounded transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none",
                theme === 'system' ? "bg-card text-primary border border-border" : "text-muted-foreground hover:text-foreground"
              )}
              title="Tema del Sistema"
            >
              <Monitor className="w-3.5 h-3.5" aria-hidden="true" />
            </button>
          </div>

          {/* Notifications Bell */}
          <div className="relative">
            <button
              ref={bellButtonRef}
              type="button"
              aria-label="Menciones Recientes"
              aria-expanded={showMentionsDropdown}
              aria-haspopup="dialog"
              aria-controls="mentions-dropdown-dialog"
              onClick={() => setShowMentionsDropdown(!showMentionsDropdown)}
              className={cn(
                "p-2 rounded border transition-colors relative cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none",
                activeMentions.length > 0 
                  ? "bg-primary/10 border-primary/30 text-primary" 
                  : "bg-card border-border text-muted-foreground hover:text-foreground"
              )}
              title="Menciones Recientes"
            >
              <Bell className="w-4 h-4" aria-hidden="true" />
              {activeMentions.length > 0 && (
                <span className="absolute -top-1 -right-1 w-2 h-2 bg-primary rounded-full ring-2 ring-card" />
              )}
            </button>

            {showMentionsDropdown && (
              <div
                id="mentions-dropdown-dialog"
                role="dialog"
                aria-label="Menciones recientes"
                aria-modal="false"
                tabIndex={-1}
                className="absolute right-0 mt-2 w-80 bg-card border border-border rounded shadow-none z-50 overflow-hidden focus:outline-none"
              >
                <div className="px-4 py-3 bg-muted/40 border-b border-border flex items-center justify-between">
                  <span className="text-xs font-semibold text-foreground">Menciones (@yo)</span>
                  {activeMentions.length > 0 && (
                    <button 
                      type="button"
                      aria-label="Limpiar Menciones"
                      onClick={() => {
                        useAppStore.getState().clearMentions();
                        setShowMentionsDropdown(false);
                      }}
                      className="text-[11px] text-primary hover:underline font-semibold cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none rounded"
                    >
                      Limpiar
                    </button>
                  )}
                </div>
                <div className="max-h-64 overflow-y-auto divide-y divide-border/60">
                  {activeMentions.length === 0 ? (
                    <div className="px-4 py-6 text-center text-xs text-muted-foreground">
                      Sin menciones recientes
                    </div>
                  ) : (
                    activeMentions.map((m) => (
                      <div key={m.id} className="p-3 hover:bg-muted/30 transition-colors">
                        <div className="flex items-center justify-between mb-1">
                          <span className="text-xs font-semibold text-primary">@{m.sender}</span>
                          <span className="text-[11px] font-mono text-muted-foreground">#{m.channel}</span>
                        </div>
                        <p className="text-xs text-foreground line-clamp-2">{m.message}</p>
                        <span className="text-[11px] font-mono text-muted-foreground block mt-1">
                          {m.ts.toLocaleTimeString()}
                        </span>
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>

          {/* Bearer Token Config Button */}
          <button
            type="button"
            aria-label="Configurar o copiar Bearer Token"
            onClick={() => setAuthModalOpen(true)}
            className="px-2.5 py-1.5 rounded border bg-card border-border text-muted-foreground hover:text-primary hover:border-primary/40 transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none inline-flex items-center gap-1.5 text-xs font-medium"
            title="Configurar o copiar Bearer Token"
          >
            <Key className="w-4 h-4 shrink-0" aria-hidden="true" />
            <span className="hidden sm:inline">{t('app.header.token')}</span>
          </button>

          {/* Language Selector */}

          <div role="group" aria-label={t('app.language.label')} className="flex items-center gap-1 bg-muted/60 border border-border rounded p-0.5">
            <button
              type="button"
              aria-pressed={lang === 'es'}
              onClick={() => setLang('es')}
              className={cn("p-1.5 rounded transition-colors cursor-pointer", lang === 'es' ? "bg-card text-primary border border-border" : "text-muted-foreground hover:text-foreground")}
              title={t('app.language.es')}
            >{t('app.language.es')}</button>
            <button
              type="button"
              aria-pressed={lang === 'en'}
              onClick={() => setLang('en')}
              className={cn("p-1.5 rounded transition-colors cursor-pointer", lang === 'en' ? "bg-card text-primary border border-border" : "text-muted-foreground hover:text-foreground")}
              title={t('app.language.en')}
            >{t('app.language.en')}</button>
          </div>

          {/* Integrated Reload / Sync Button (Replaces legacy #tylluan-desktop-reload-btn JS injection) */}
          <button
            type="button"
            aria-label="Sincronizar y recargar estado"
            disabled={retrying}
            onClick={handleRetry}
            className="p-2 rounded border bg-card border-border text-muted-foreground hover:text-primary hover:border-primary/40 disabled:opacity-50 transition-colors cursor-pointer focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none"
            title="Sincronizar con el kernel (Sustituye botón flotante de escritorio)"
          >
            <RefreshCw className={cn("w-4 h-4", retrying && "animate-spin text-primary")} aria-hidden="true" />
          </button>

          <HeaderInstanceBadge bridge={bridge} />

          {online && healthDetailed ? (
            <div 
              role="status"
              aria-live="polite"
              data-testid="header-health-status"
              className={cn(
                "flex items-center gap-1.5 px-2 py-1 sm:px-3 sm:py-1.5 rounded bg-card border cursor-help group relative shrink-0",
                healthDetailed.score >= 80 
                  ? "border-border text-foreground" 
                  : healthDetailed.score >= 50 
                  ? "border-amber-500/30 bg-amber-500/10 text-amber-500 font-medium" 
                  : "border-red-500/30 bg-red-500/10 text-red-500 font-bold"
              )}
              title={`Embeddings: ${healthDetailed.components?.embeddings?.ok ? '✓' : '✗'} | Reranker: ${healthDetailed.components?.reranker?.ok ? '✓' : '✗'} | Guilds: ${healthDetailed.components?.guilds?.active}/${healthDetailed.components?.guilds?.total} | Silva: ${healthDetailed.components?.silva?.nodes}n/${healthDetailed.components?.silva?.edges}e`}
            >
              <div className={cn(
                "w-2 h-2 rounded-full shrink-0",
                healthDetailed.score >= 80 ? "bg-emerald-500" :
                healthDetailed.score >= 50 ? "bg-amber-500 motion-safe:animate-pulse" : "bg-red-500 motion-safe:animate-pulse"
              )} />
              <span className="text-[11px] font-semibold tracking-tight uppercase">
                {healthDetailed.status}
              </span>
            </div>
          ) : !online ? (
            <div 
              role="status"
              data-testid="header-standby-status"
              className="flex items-center gap-1.5 px-2 py-1 sm:px-3 sm:py-1.5 rounded bg-amber-500/10 border border-amber-500/30 text-amber-400 shrink-0"
            >
              <div className="w-2 h-2 rounded-full bg-amber-400 motion-safe:animate-pulse shrink-0" />
              <span className="text-[10px] sm:text-[11px] font-semibold font-mono whitespace-nowrap">
                ▲ STANDBY ({standbyCountdownSecs}s)
              </span>
            </div>
          ) : null}
        </div>
      </header>

      <div className="flex h-[calc(100vh-64px)] overflow-hidden">
        {/* Sidebar Navigation (232px Fixed according to DISENO_UI_2026-10-28.md) */}
        <aside aria-label="Navegación Principal" className="w-16 md:w-[232px] border-r border-border bg-card flex flex-col shrink-0 overflow-y-auto transition-all duration-300">
          <div className="p-2 md:p-3 space-y-1">
            {tabs.map((tab) => {
              const Icon = tab.icon;
              const active = activeTab === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  aria-label={tab.name}
                  aria-current={active ? 'page' : undefined}
                  onClick={() => handleTabChange(tab.id)}
                  className={cn(
                    "w-full flex items-center justify-between p-2 md:px-3 md:py-2.5 rounded text-sm font-medium transition-colors group focus-visible:ring-1 focus-visible:ring-primary focus-visible:outline-none cursor-pointer",
                    active 
                      ? "bg-primary/10 text-primary font-semibold" 
                      : "text-muted-foreground hover:text-foreground hover:bg-muted/50"
                  )}
                >
                  <div className="flex items-center gap-3">
                    <span className="flex shrink-0" style={active ? { filter: `drop-shadow(0 0 6px rgba(${COLOR_SECCION[tab.id]},.8))` } : undefined}><Icon className={cn("w-4 h-4 transition-colors shrink-0", active ? "text-primary" : "text-muted-foreground group-hover:text-foreground")} aria-hidden="true" /></span>
                    <span className="hidden md:inline">{tab.name}</span>
                  </div>
                  {tab.badge && (
                    <span className="hidden md:inline-block px-1.5 py-0.5 rounded bg-primary/15 text-primary border-primary/30 text-[11px] font-semibold min-w-[1.2rem] text-center border">
                      {tab.badge}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          {/* Footer: Version and commit without ports */}
          <div className="mt-auto p-2 md:p-3 border-t border-slate-800 bg-slate-900/20 flex flex-col items-center md:items-stretch">
             <div className="flex items-center gap-2 mb-2">
               <div className="w-6 h-6 rounded bg-slate-800 flex items-center justify-center text-[10px] font-mono font-bold text-slate-400 border border-slate-700 shrink-0">TY</div>
               <div className="overflow-hidden hidden md:block">
                 <p className="text-[11px] font-bold text-slate-300 truncate">Tylluan Sovereign</p>
                 <p className="text-[10px] text-slate-400 font-mono truncate">{sysStatus?.version ? `v${sysStatus.version}` : '—'}</p>
               </div>
             </div>
             <div className="h-1 bg-slate-800 rounded overflow-hidden w-full hidden md:block">
                <div className={cn("h-full w-full", online ? "bg-emerald-500" : "bg-amber-500")} />
             </div>
          </div>
        </aside>

        {/* Main Content Area */}
        <main className="relative flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden bg-slate-950">
          <div className="absolute inset-0 z-0 pointer-events-none"><FondoRaiz tab={activeTab} /></div>
          {error && (error.toLowerCase().includes('unauthorized') || error.toLowerCase().includes('token')) ? (
            <MissingTokenBanner onOpenAuthModal={() => setAuthModalOpen(true)} />
          ) : (!online || error) ? (
            <StandbyGracefulBanner
              countdownSecs={standbyCountdownSecs}
              totalStepSecs={currentStepSecs}
              reconnectAttempts={reconnectAttempts}
              retrying={retrying || isProbing}
              onRetryNow={handleRetry}
              lastKnownDetail={sysStatus?.version ? `v${sysStatus.version}${sysStatus?.git_commit ? ` (${sysStatus.git_commit})` : ''}` : null}
            />
          ) : null}

          {/* Consolidated View Panels */}
          <Suspense fallback={<div className="flex-1 flex items-center justify-center font-mono text-xs text-slate-400">Cargando vista...</div>}>
            <div className={cn("relative flex-1 min-h-0 flex flex-col", (activeTab === 'overview' || activeTab === 'tools' || activeTab === 'approvals' || activeTab === 'audit' || activeTab === 'settings') ? "overflow-y-auto p-3 sm:p-6" : "p-3 sm:p-6")}>
              {/* 1. Inicio */}
              {activeTab === 'overview' && (
                <ErrorBoundary>
                  <HomeTab
                    bridge={bridge}
                    online={online}
                    contradictions={(memoryStats as { contradicted_count?: number; conflicted_count?: number } | null)?.contradicted_count ?? (memoryStats as { conflicted_count?: number } | null)?.conflicted_count ?? null}
                    healthDetailed={healthDetailed}
                    onOpen={(tab, section) => {
                      setSection(section);
                      handleTabChange(tab);
                    }}
                  />
                </ErrorBoundary>
              )}

              {/* 1b. Herramientas */}
              {activeTab === 'tools' && (
                <ErrorBoundary>
                  <GuildsConsolidated bridge={bridge} notify={notify} events={events} guilds={guilds} refresh={refreshData} />
                </ErrorBoundary>
              )}

              {/* 2. Coloquio (First-class citizen) */}
              {activeTab === 'coloquio' && (
                <ErrorBoundary>
                  <ColoquioTab bridge={bridge} />
                </ErrorBoundary>
              )}

              {/* 3. Aprobaciones y Seguridad */}
              {activeTab === 'approvals' && (
                <ErrorBoundary>
                  <ApprovalsAndSecurityTab
                    bridge={bridge}
                    approvals={approvals}
                    onOpenAuthModal={() => setAuthModalOpen(true)}
                  />
                </ErrorBoundary>
              )}


              {/* 4. Memoria SilvaDB */}
              {activeTab === 'memory' && (
                <ErrorBoundary>
                  <MemoryConsolidated
                    bridge={bridge}
                    notify={notify}
                    memoryStats={memoryStats}
                  />
                </ErrorBoundary>
              )}


              {/* 6. Ajustes y Conexión */}
              {activeTab === 'settings' && (
                <ErrorBoundary>
                  <SettingsTab
                    bridge={bridge}
                    notify={notify}
                    onOpenAuthModal={() => setAuthModalOpen(true)}
                    technical={
                      <div className="space-y-4">
                        <OverviewConsolidated
                          approvalsUnknown={approvalsUnknown}
                          online={online}
                          bridge={bridge}
                          goldenSignals={goldenSignals}
                          guildsUtilization={guildsUtilization}
                          memoryRetention={memoryRetention}
                          sloSummary={sloSummary}
                          guilds={guilds}
                          approvals={approvals}
                          memoryStats={memoryStats}
                          healthDetailed={healthDetailed}
                          sysStatus={sysStatus}
                          events={events}
                          interoception={interoception}
                          notify={notify}
                          onClearLogs={clearLogs}
                          refreshData={refreshData}
                        />
                        <VisualControlRoom bridge={bridge} online={online} healthDetailed={healthDetailed} sysStatus={sysStatus} />
                        {devMode && (
                          <DiagnosticTab
                    bridge={bridge}
                    notify={notify}
                    events={events}
                    onClearLogs={clearLogs}
                  />
                        )}
                      </div>
                    }
                  />
                </ErrorBoundary>
              )}

            </div>
          </Suspense>
        </main>
      </div>

      {/* Immersive HITL Capability Grant Modal */}
      {pendingGrant && (
        <div className="fixed inset-0 bg-slate-950/80 z-[200] flex items-center justify-center p-4">
          <div className="bg-slate-900 border border-slate-800 rounded max-w-md w-full overflow-hidden shadow-none animate-in zoom-in-95">
            <div className="px-6 py-4 border-b border-slate-800 bg-amber-500/5 flex items-center gap-3">
              <ShieldCheck className="w-6 h-6 text-amber-500 animate-pulse" />
              <div>
                <h3 className="text-sm font-bold text-slate-100 font-mono">Autorización Requerida</h3>
                <p className="text-[11px] text-amber-500 font-mono font-bold">HITL Sandbox Gateway Clearance</p>
              </div>
            </div>

            <div className="p-6 space-y-4 font-mono text-[11px]">
              <div className="space-y-1.5 p-3 rounded bg-slate-950 border border-slate-800">
                <div className="flex justify-between">
                  <span className="text-slate-500">Guild Solicitado:</span>
                  <span className="text-slate-200 font-bold">{pendingGrant.guild}</span>
                </div>
                <div className="flex justify-between">
                  <span className="text-slate-500">Herramienta:</span>
                  <span className="text-slate-200 font-bold text-amber-400">{pendingGrant.tool}</span>
                </div>
                <div className="flex justify-between">
                  <span className="text-slate-500">Solicitado por:</span>
                  <span className="text-slate-300">{pendingGrant.agentId}</span>
                </div>
              </div>

              <div className="space-y-1">
                <span className="text-slate-500 font-semibold text-[11px]">Motivo de Bloqueo:</span>
                <p className="p-3 bg-red-950/15 border border-red-500/20 text-red-400 rounded leading-normal">
                  {pendingGrant.blockedReason}
                </p>
              </div>

              <div className="space-y-2 pt-2">
                <span className="text-slate-500 font-semibold text-[11px] block">Alcance de Autorización:</span>
                <div className="grid grid-cols-1 gap-2">
                  <button
                    onClick={() => handleApproveGrant('once')}
                    className="w-full py-2 bg-amber-500/15 hover:bg-amber-500/25 text-amber-400 border border-amber-500/25 rounded text-xs font-bold font-mono transition-colors text-left px-4 flex items-center justify-between cursor-pointer"
                  >
                    <span>Autorizar solo esta vez</span>
                    <span className="text-[11px] opacity-60">scope: once</span>
                  </button>
                  <button
                    onClick={() => handleApproveGrant('session')}
                    className="w-full py-2 bg-blue-500/15 hover:bg-blue-500/25 text-blue-400 border border-blue-500/25 rounded text-xs font-bold font-mono transition-colors text-left px-4 flex items-center justify-between cursor-pointer"
                  >
                    <span>Autorizar durante esta sesión</span>
                    <span className="text-[11px] opacity-60">scope: session</span>
                  </button>
                  <button
                    onClick={() => handleApproveGrant('always')}
                    className="w-full py-2 bg-emerald-500/15 hover:bg-emerald-500/25 text-emerald-400 border border-emerald-500/25 rounded text-xs font-bold font-mono transition-colors text-left px-4 flex items-center justify-between cursor-pointer"
                  >
                    <span>Autorizar siempre este guild</span>
                    <span className="text-[11px] opacity-60">scope: always</span>
                  </button>
                </div>
              </div>
            </div>
            <div className="px-6 py-4 bg-slate-950/50 border-t border-slate-800 flex justify-end">
              <button
                onClick={() => setPendingGrant(null)}
                className="px-4 py-1.5 bg-slate-800 hover:bg-slate-700 text-slate-400 rounded text-xs font-bold transition-colors font-mono cursor-pointer"
              >
                Denegar Ejecución
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Sovereign Auth Modal for Bearer Token input on 401 */}
      <AuthModal
        isOpen={authModalOpen}
        onClose={() => setAuthModalOpen(false)}
        onSave={handleSaveToken}
        onPair={handlePair}
      />

      {/* Notifications Layer */}
      <div className="fixed bottom-6 right-6 z-[100] flex flex-col gap-3">
        {toasts.map((t) => (
          <div key={t.id} className={cn(
            "p-4 rounded border shadow-none flex items-center gap-3 animate-in slide-in-from-right min-w-[300px]",
            t.type === 'error' ? "bg-red-950 border-red-500/30 text-red-200" : "bg-slate-900 border-slate-800 text-slate-100"
          )}>
            {t.type === 'error' ? <AlertTriangle className="w-5 h-5 text-red-500" /> : <Zap className="w-5 h-5 text-emerald-400" />}
            <div>
              {t.guild && <span className="block text-[11px] font-bold text-slate-500 mb-0.5">{t.guild}</span>}
              <p className="text-sm">{t.msg}</p>
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}

export default App
