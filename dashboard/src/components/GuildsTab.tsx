import { useT } from '../i18n';
/**
 * GuildsTab V4 — Real-time guild monitoring panel.
 *
 * Features:
 * - Real guild state (Running / Degraded / Crashed / Stopped) from SSE events
 * - Latency badge per guild card
 * - Guild category badge (Builder / Scholar / Watcher / Core) from catalog
 * - Live "⚡ Running…" badge from guild_progress SSE events
 * - Crash loop detection from restarts_5m counter
 * - No Math.random() — all placeholder values are deterministic
 */
import React, { useState, useEffect, useCallback } from 'react';
import {
 Cpu,
 AlertTriangle,
 Square,
 RefreshCw,
 Play,
 Zap,
 Activity,
 Layers,
 Settings,
 ShieldCheck,
} from 'lucide-react';
import { useNexus } from '../hooks/useNexus';
import { usePolling } from '../hooks/usePolling';
import type { Guild, NexusBridge, NexusEvent } from '../lib/nexus-bridge';
import { cn } from '../lib/utils';
import { GuildInspector } from './GuildInspector';
import { CATEGORY_STYLE, DEPRECATED_GUILDS, getGuildCategory } from '../lib/guild-meta';
import type { GuildCategory } from '../lib/guild-meta';

interface GuildWithMetrics extends Guild {
 cpu_percent?: number;
 memory_mb?: number;
 capabilities?: {
 process_execution?: boolean;
 filesystem_scope?: string[];
 network_hosts?: string[];
 };
}

// ─── Guild Status Helpers ──────────────────────────────────────────────────────

type GuildStatus = 'running' | 'degraded' | 'crashed' | 'down' | 'lazy';

function resolveStatus(guild: Guild): GuildStatus {
 if ((guild.restarts_5m ?? 0) >= 3) return 'crashed';
 if (guild.running && (guild.last_latency_ms ?? 0) > 5000) return 'degraded';
 if (guild.running) return 'running';
 if (guild.always_on) return 'down';
 return 'lazy';
}

const STATUS_STYLE: Record<GuildStatus, { label: string; dot: string; badge: string; tooltip?: string }> = {
 running: { label: 'tools.state_running', dot: 'bg-emerald-500 shadow-[0_0_8px_rgba(16,185,129,0.5)]', badge: 'bg-emerald-500/20 text-emerald-400 border-emerald-500/20' },
 degraded: { label: 'tools.state_degraded', dot: 'bg-amber-500 animate-pulse', badge: 'bg-amber-500/20 text-amber-400 border-amber-500/20' },
 crashed: { label: 'tools.state_crashed', dot: 'bg-red-500 animate-pulse', badge: 'bg-red-500/20 text-red-400 border-red-500/20' },
 down: { label: 'tools.state_down', dot: 'bg-red-500 shadow-[0_0_8px_rgba(239,68,68,0.5)] animate-pulse', badge: 'bg-red-500/20 text-red-400 border-red-500/20' },
 lazy: { label: 'tools.state_lazy', dot: 'bg-blue-500/60', badge: 'bg-blue-500/10 text-blue-400 border-blue-500/20', tooltip: 'tools.state_lazy_hint' },
};

// ─── Props ─────────────────────────────────────────────────────────────────────

interface Props {
 bridge: NexusBridge | null;
 notify: (msg: string, type?: 'info' | 'error') => void;
 events?: NexusEvent[];
}

// ─── Component ─────────────────────────────────────────────────────────────────

export function GuildsTab({ bridge, notify, events }: Props) {
  const { t } = useT();
 // Guilds actively executing right now (from SSE guild_progress events, last 5s)
 const activeGuilds = events
 ?.filter(e => e.type === 'guild_progress' && Date.now() - e.ts < 5000)
 .map(e => (e as { guild?: string }).guild)
 .filter((g): g is string => typeof g === 'string') || [];

 const { guilds: globalGuilds, refreshData } = useNexus();
 const [guilds, setGuilds] = useState<Guild[]>(globalGuilds);
 const [loading, setLoading] = useState<string | null>(null);
 const [dockerStatus, setDockerStatus] = useState<{ status: string; error?: string; version?: string } | null>(null);
 const [lastRestart, setLastRestart] = useState<Record<string, number>>({});
 const [subTab, setSubTab] = useState<'overview' | 'inspector'>('overview');

 // Category filter state
 const [activeCategory, setActiveCategory] = useState<GuildCategory | 'all'>('all');
 const [hideInactive, setHideInactive] = useState(true);
 const [sandboxEnabled, setSandboxEnabled] = useState(false);
 const [sandboxProfile, setSandboxProfile] = useState<'strict' | 'balanced' | 'permissive'>('balanced');
 const [_fullConfig, setFullConfig] = useState<Record<string, unknown> | null>(null);
 const [guildOverrides, setGuildOverrides] = useState<Record<string, 'inherited' | 'strict' | 'balanced' | 'permissive'>>({});

 const getEffectiveProfile = (guildName: string) => {
 const override = guildOverrides[guildName] || 'inherited';
 if (override !== 'inherited') {
 return { profile: override, source: 'guild override' };
 }
 return { profile: sandboxProfile, source: 'global' };
 };

 useEffect(() => {
 setGuilds(globalGuilds);
 }, [globalGuilds]);

 useEffect(() => {
 if (!bridge) return;
 bridge.getConfig()
 .then(cfg => {
 setFullConfig(cfg);
 
 // Detect if backend natively supports sandbox_profile in any configuration struct
 const guildsCfg = (cfg?.guilds ?? {}) as Record<string, unknown>;
 const secCfg = (cfg?.security ?? {}) as Record<string, unknown>;
 const sandbox = secCfg.sandbox as Record<string, unknown> | undefined;
 if (guildsCfg.sandbox_profile !== undefined) {
 setSandboxProfile(guildsCfg.sandbox_profile as 'strict' | 'balanced' | 'permissive');
 } else if (sandbox?.profile !== undefined) {
 setSandboxProfile(sandbox.profile as 'strict' | 'balanced' | 'permissive');
 }

 if (sandbox) {
 setSandboxEnabled(!!sandbox.enabled);
 }
 })
 .catch(err => {
 console.error("Failed to load config for sandbox status:", err);
 });
 }, [bridge]);

 const handleProfileChange = async (newProfile: 'strict' | 'balanced' | 'permissive') => {
 const previous = sandboxProfile;
 setSandboxProfile(newProfile);
 if (!bridge) {
 setSandboxProfile(previous);
 notify(t('tools.cannot_set_sandbox_profile_no_bridge_con'), 'error');
 return;
 }
 try {
 const result = await bridge.setSandboxProfile(newProfile);
 notify(
 result.restart_required
 ? t('tools.sandbox_profile_set_to_x_restart_require').replace('{0}', String(newProfile))
 : t('tools.sandbox_profile_set_to_x').replace('{0}', String(newProfile)),
 'info'
 );
 } catch (err: unknown) {
 const msg = err instanceof Error ? err.message : String(err);
 setSandboxProfile(previous);
 notify(t('tools.failed_to_update_sandbox_profile_x').replace('{0}', String(msg)), 'error');
 }
 };

 // React to live SSE events for instant status updates (no polling lag)
 useEffect(() => {
 if (!events?.length) return;
 const last = events[0];
 if (last.type === 'guild_spawned' || last.type === 'guild_killed') {
 // Brief delay for kernel to settle, then refresh
 setTimeout(() => refreshData(), 300);
 }
 }, [events, refreshData]);

 const fetchDockerStatus = useCallback(() => {
 if (!bridge) return;
 bridge.fetchRaw('/api/v1/docker/containers', {})
 .then(res => setDockerStatus(res))
 .catch(() => setDockerStatus({ status: 'error', error: t('tools.service_unreachable') }));
 }, [bridge, t]);

 useEffect(() => {
 fetchDockerStatus();
 }, [fetchDockerStatus]);

 // Polling via centralized coordinator (replaces 1 scattered setInterval)
 usePolling('guilds-docker', fetchDockerStatus, { interval: 'slow', enabled: !!bridge });

 const handleGuildAction = async (
 name: string,
 action: 'start' | 'stop' | 'reset_start' | 'restart'
 ) => {
 if (!bridge) return;

 if (action === 'restart') {
 const now = Date.now();
 if (lastRestart[name] && now - lastRestart[name] < 3000) {
 notify(t('tools.please_wait_before_restarting_x_again').replace('{0}', String(name)), 'error');
 return;
 }
 setLastRestart(prev => ({ ...prev, [name]: now }));
 }

 setLoading(name);
 try {
 if (action === 'reset_start') {
 await bridge.fetchRaw(`/api/v1/guilds/${name}/reset-backoff`, { method: 'POST' });
 await bridge.startGuild(name);
 notify(t('tools.reset_started_guild_x').replace('{0}', String(name)), 'info');
 } else if (action === 'start' || action === 'restart') {
 await bridge.startGuild(name);
 notify(t(action === 'restart' ? 'tools.restarted_x' : 'tools.started_x').replace('{0}', name), 'info');
 } else {
 await bridge.stopGuild(name);
 notify(t('tools.stopped_guild_x').replace('{0}', String(name)), 'info');
 }
 const data = await bridge.getGuildHealth();
 if (Array.isArray(data)) setGuilds(data);
 } catch (e) {
 notify(`Failed: ${name} — ${e instanceof Error ? e.message : t('tools.unknown_error')}`, 'error');
 }
 setLoading(null);
 };

 // Filter guilds by category and deprecated status
 const filteredGuilds = guilds
 .filter(g => {
 // Apply deprecated/inactive filter first
 if (hideInactive && DEPRECATED_GUILDS.has(g.name) && !g.running && g.restarts_5m === 0 && g.total_calls === 0) {
 return false;
 }
 // Apply category filter
 if (activeCategory === 'all') return true;
 return getGuildCategory(g.name) === activeCategory;
 });

 // Aggregate counts by category for filter badges
 const categoryCounts = guilds.reduce<Record<string, number>>((acc, g) => {
 const cat = getGuildCategory(g.name);
 acc[cat] = (acc[cat] || 0) + 1;
 return acc;
 }, {});

 const CATEGORIES: (GuildCategory | 'all')[] = ['all', 'Builder', 'Scholar', 'Watcher', 'Core', 'Tool'];

 const renderGuildCard = (guild: Guild) => {
 const status = resolveStatus(guild);
 const statusStyle = STATUS_STYLE[status];
 const category = getGuildCategory(guild.name);
 const catStyle = CATEGORY_STYLE[category];
 const isActive = activeGuilds.includes(guild.name);

 return (
 <div key={guild.name} className={cn(
 'p-4 rounded border bg-card transition-all duration-200',
 status === 'running' ? 'border-emerald-500/30' :
 status === 'degraded' ? 'border-emerald-500/30' :
 status === 'crashed' ? 'border-red-500/30 bg-red-500/10' :
 status === 'down' ? 'border-red-500/30 bg-red-500/5' :
 'border-border'
 )}>
 {/* Card Header */}
 <div className="flex items-center justify-between mb-3">
 <div className="flex items-center gap-2 min-w-0">
 <div className={cn('w-2 h-2 flex-shrink-0 rounded-full', statusStyle.dot)} />
 <span className="text-sm font-mono font-semibold truncate">{guild.name}</span>
 {/* Live execution badge */}
 {isActive && (
 <span className="text-[11px] bg-blue-500/20 text-blue-400 border border-blue-500/30 px-1 rounded font-bold animate-pulse flex-shrink-0">
 {t('tools.live')}
 </span>
 )}
 </div>
 <div className="flex items-center gap-1.5 flex-shrink-0">
 {/* Category badge (V2 Gremio) */}
 <span className={cn(
 'text-[11px] px-1.5 py-0.5 rounded font-bold border uppercase tracking-tighter',
 catStyle.cls
 )}>
 {catStyle.label}
 </span>
 {/* Status badge */}
 <span 
 role="status"
 title={statusStyle.tooltip ? t(statusStyle.tooltip) : undefined}
 className={cn(
 'text-[11px] px-2 py-0.5 rounded font-bold border tracking-tighter cursor-help',
 statusStyle.badge
 )}
 >
 {t(statusStyle.label)}
 </span>
 </div>
 </div>

 {/* Metrics Row — CPU/RAM from kernel (0/unset → N/A badge) */}
 <div className="grid grid-cols-2 gap-2 mb-3 bg-card p-2 rounded border border-border">
 {(() => {
 const gMetrics = guild as GuildWithMetrics;
 const cpu = gMetrics.cpu_percent;
 const mem = gMetrics.memory_mb;
 const hasCpu = cpu !== undefined && cpu !== null && cpu > 0;
 const hasMem = mem !== undefined && mem !== null && mem > 0;

 if (!hasCpu && !hasMem) {
 return (
 <div className="col-span-2 flex items-center justify-center gap-2 py-2">
 <Cpu className="w-3 h-3 text-muted-foreground" aria-hidden="true" />
 <span className="text-[11px] text-muted-foreground font-mono bg-muted px-2 py-0.5 rounded">{t('tools.n_a_no_medido')}</span>
 </div>
 );
 }

 return (
 <>
 {hasCpu && (
 <div className="space-y-1">
 <div className="flex justify-between items-center text-[11px] font-bold text-muted-foreground uppercase tracking-tighter">
 <span>CPU</span>
 <span className="text-foreground">{cpu}%</span>
 </div>
 <div className="h-1 bg-muted rounded overflow-hidden">
 <div className="h-full bg-blue-500 transition-all duration-1000"
 style={{ width: `${Math.min(cpu, 100)}%` }} />
 </div>
 </div>
 )}
 {hasMem && (
 <div className="space-y-1">
 <div className="flex justify-between items-center text-[11px] font-bold text-muted-foreground uppercase tracking-tighter">
 <span>RAM</span>
 <span className="text-foreground">{mem}MB</span>
 </div>
 <div className="h-1 bg-muted rounded overflow-hidden">
 <div className="h-full bg-violet-500 transition-all duration-1000"
 style={{ width: `${Math.min(mem / 1024 * 100, 100)}%` }} />
 </div>
 </div>
 )}
 </>
 );
 })()}
 </div>

 {/* Details */}
 <div className="space-y-1 text-[11px] text-muted-foreground mb-4 font-mono">
 <div className="flex justify-between">
 <span>{t('tools.always_on')}</span>
 <span className={guild.always_on ? 'text-amber-400' : 'text-muted-foreground'}>
 {guild.always_on ? t('tools.yes') : t('tools.no')}
 </span>
 </div>
 <div className="flex justify-between">
 <span>{t('tools.type')}</span>
 <span className="text-foreground uppercase">{guild.launcher_type || 'Python'}</span>
 </div>
 <div className="flex justify-between">
 <span>{t('tools.calls_latency')}</span>
 <span className={cn(
 guild.last_latency_ms && guild.last_latency_ms > 5000
 ? 'text-amber-400'
 : 'text-foreground'
 )}>
 {guild.total_calls || 0} / {guild.last_latency_ms ? `${guild.last_latency_ms}ms` : '—'}
 </span>
 </div>
 <div className="flex justify-between">
 <span className="uppercase font-bold tracking-tighter text-[11px]">{t('tools.tools')}</span>
 <span className={!guild.running && !guild.tools_count ? 'text-muted-foreground italic' : 'text-foreground'}>
 {guild.tools_count || (guild.running ? '0' : t('tools.offline'))}
 </span>
 </div>
 {/* Restarts warning */}
 {(guild.restarts_5m ?? 0) > 0 && (
 <div className="flex justify-between text-red-400">
 <span className="flex items-center gap-1">
 <Activity className="w-2.5 h-2.5" aria-hidden="true" />
 {t('tools.restarts_5m')}
 </span>
 <span className="font-bold">{guild.restarts_5m}</span>
 </div>
 )}
 </div>

 {/* Capabilities & Sandbox Badges */}
 {(() => {
 const caps = (guild as GuildWithMetrics).capabilities;
 const isSandboxActive = sandboxEnabled && (guild.name === 'bash' || guild.name === 'code');
 const hasCaps = caps !== undefined && caps !== null;

 if (!hasCaps && !isSandboxActive) return null;

 return (
 <div className="flex flex-wrap gap-1 mb-4 mt-2">
 {isSandboxActive && (
 <span 
 title={t('tools.enforced_docker_sandbox_active')}
 className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-blue-500/10 text-blue-400 border border-blue-500/20 text-[11px] font-mono font-bold uppercase tracking-tight"
 >
 <ShieldCheck className="w-2.5 h-2.5 text-blue-400" aria-hidden="true" />
 Sandbox
 </span>
 )}
 {hasCaps && (
 <>
 {/* Process Execution */}
 {caps.process_execution !== false && (
 <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-rose-500/10 text-rose-400 border border-rose-500/20 text-[11px] font-mono uppercase tracking-tight">
 <span className="w-1 h-1 rounded-full bg-rose-400" />
 ProcExec
 </span>
 )}
 {/* Filesystem Scope */}
 {Array.isArray(caps.filesystem_scope) && caps.filesystem_scope.length > 0 && (
 <span 
 title={`FileSystem Scope: ${caps.filesystem_scope.join(', ')}`}
 className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-amber-500/10 text-amber-400 border border-amber-500/20 text-[11px] font-mono uppercase tracking-tight cursor-help"
 >
 <span className="w-1 h-1 rounded-full bg-amber-400" />
 FS ({caps.filesystem_scope.length})
 </span>
 )}
 {/* Network Hosts */}
 {Array.isArray(caps.network_hosts) && caps.network_hosts.length > 0 && (
 <span 
 title={`Allowed Network Hosts: ${caps.network_hosts.join(', ')}`}
 className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-blue-500/10 text-blue-400 border border-blue-500/20 text-[11px] font-mono uppercase tracking-tight cursor-help"
 >
 <span className="w-1 h-1 rounded-full bg-blue-400" />
 NET ({caps.network_hosts.length})
 </span>
 )}
 </>
 )}
 </div>
 );
 })()}

 {/* Sandbox Override Selector */}
 <div className={cn(
 "mt-2 mb-3 pt-2 border-t border-border space-y-1.5 font-mono text-[11px]",
 !sandboxEnabled && "opacity-60"
 )}>
 <div className="flex justify-between items-center">
 <span className="text-muted-foreground">{t('tools.effective_sandbox')}</span>
 <div className="flex items-center gap-1">
 <span className={cn(
 "px-1 py-0.5 rounded text-[11px] font-bold uppercase",
 !sandboxEnabled ? 'bg-muted text-muted-foreground border border-border' :
 getEffectiveProfile(guild.name).profile === 'strict' ? 'bg-red-500/10 text-red-400 border border-red-500/20' :
 getEffectiveProfile(guild.name).profile === 'balanced' ? 'bg-blue-500/10 text-blue-400 border border-blue-500/20' :
 'bg-emerald-500/10 text-emerald-400 border border-emerald-500/20'
 )}>
 {sandboxEnabled ? getEffectiveProfile(guild.name).profile : t('tools.inactive')}
 </span>
 <span className="text-[11px] text-muted-foreground">
 ({sandboxEnabled ? getEffectiveProfile(guild.name).source : t('tools.global_off')})
 </span>
 </div>
 </div>
 <div className="flex items-center justify-between gap-2">
 <span className="text-muted-foreground">{t('tools.sandbox_override')}</span>
 <select
 aria-label={t('tools.sandbox_override_for_x').replace('{0}', String(guild.name))}
 value={guildOverrides[guild.name] || 'inherited'}
 disabled={!sandboxEnabled}
 onChange={async (e) => {
 const val = e.target.value as 'inherited' | 'strict' | 'balanced' | 'permissive';
 const previous = guildOverrides[guild.name] || 'inherited';
 if (!bridge) {
 notify(t('tools.cannot_update_guild_override_no_bridge_c'), 'error');
 return;
 }
 setGuildOverrides(prev => {
 const copy = { ...prev };
 if (val === 'inherited') {
 delete copy[guild.name];
 } else {
 copy[guild.name] = val;
 }
 return copy;
 });
 
 try {
 if (val === 'inherited') {
 const result = await bridge.clearGuildSandboxOverride(guild.name);
 notify(
 result.restart_required
 ? t('tools.x_sandbox_override_cleared_restart_requi').replace('{0}', String(guild.name))
 : t('tools.x_sandbox_override_cleared_to_default').replace('{0}', String(guild.name)),
 'info'
 );
 } else {
 const result = await bridge.setGuildSandboxOverride(guild.name, val);
 notify(
 result.restart_required
 ? t('tools.x_sandbox_override_set_to_x_restart_requ').replace('{0}', String(guild.name)).replace('{1}', String(val))
 : t('tools.x_sandbox_override_set_to_x').replace('{0}', String(guild.name)).replace('{1}', String(val)),
 'info'
 );
 }
 } catch (err: unknown) {
 const msg = err instanceof Error ? err.message : String(err);
 // Revert the optimistic update — the backend call above failed
 // (e.g. the DELETE endpoint doesn't exist on this build yet),
 // so the UI must not claim a state it never actually applied.
 setGuildOverrides(prev => {
 const copy = { ...prev };
 if (previous === 'inherited') delete copy[guild.name];
 else copy[guild.name] = previous;
 return copy;
 });
 notify(t('tools.failed_to_update_override_for_x_x').replace('{0}', String(guild.name)).replace('{1}', String(msg)), 'error');
 }
 }}
 title={!sandboxEnabled ? t('tools.enable_global_sandbox_to_configure_overr') : undefined}
 className={cn(
 "bg-card border border-border rounded px-1.5 py-0.5 text-[11px] text-foreground font-mono focus:border-emerald-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-400",
 !sandboxEnabled && "cursor-not-allowed bg-card text-muted-foreground"
 )}
 >
 <option value="inherited">{t('tools.inherited')}</option>
 <option value="strict">{t('tools.strict')}</option>
 <option value="balanced">{t('tools.balanced')}</option>
 <option value="permissive">{t('tools.permissive')}</option>
 </select>
 </div>
 </div>

 {/* Action Buttons */}
 <div className="flex gap-2">
 {(guild.running || (guild.restarts_5m ?? 0) > 0) ? (
 <>
 <button type="button"
 aria-label={t('tools.stop_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'stop')}
 disabled={loading === guild.name}
 className="flex-1 flex items-center justify-center gap-1 px-2 py-1.5 bg-red-500/10 hover:bg-red-500/20 text-red-400 rounded text-xs transition-colors cursor-pointer disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-red-400 focus-visible:outline-none">
 <Square className="w-3 h-3" aria-hidden="true" />{' '}{t('tools.stop')}
 </button>
 <button type="button"
 aria-label={t('tools.force_restart_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'restart')}
 disabled={loading === guild.name}
 title={t('tools.force_restart')}
 className={cn(
 'px-2 py-1.5 rounded text-xs transition-colors cursor-pointer disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none',
 guild.running
 ? 'bg-blue-500/10 hover:bg-blue-500/20 text-blue-400'
 : 'bg-red-500/20 hover:bg-red-500/30 text-red-400'
 )}>
 <RefreshCw className={cn('w-3 h-3', loading === guild.name && 'animate-spin')} aria-hidden="true" />
 </button>
 </>
 ) : status === 'lazy' ? (
 <>
 <button type="button"
 aria-label={t('tools.wake_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'start')}
 disabled={loading === guild.name}
 className="flex-1 flex items-center justify-center gap-1 px-2 py-1.5 bg-blue-500/15 hover:bg-blue-500/25 text-blue-400 border border-blue-500/20 rounded text-xs font-bold transition-all disabled:opacity-50 cursor-pointer focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none">
 {loading === guild.name ? (
 <RefreshCw className="w-3 h-3 animate-spin animate-spin-fast" aria-hidden="true" />
 ) : (
 <Zap className="w-3 h-3 text-blue-400" aria-hidden="true" />
 )}
 {t('tools.wake')}
 </button>
 <button type="button"
 aria-label={t('tools.reset_crash_backoff_and_start_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'reset_start')}
 disabled={loading === guild.name}
 title={t('tools.reset_crash_backoff_and_start')}
 className="px-2 py-1.5 bg-muted hover:bg-muted text-muted-foreground rounded text-xs transition-colors cursor-pointer disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-amber-400 focus-visible:outline-none">
 <Zap className="w-3 h-3" aria-hidden="true" />
 </button>
 </>
 ) : (
 <>
 <button type="button"
 aria-label={t('tools.start_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'start')}
 disabled={loading === guild.name}
 className="flex-1 flex items-center justify-center gap-1 px-2 py-1.5 bg-emerald-500/10 hover:bg-emerald-500/20 text-emerald-400 rounded text-xs transition-colors cursor-pointer disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-emerald-400 focus-visible:outline-none">
 <Play className="w-3 h-3" aria-hidden="true" />{' '}{t('tools.start')}
 </button>
 <button type="button"
 aria-label={t('tools.reset_crash_backoff_and_start_x').replace('{0}', String(guild.name))}
 onClick={() => handleGuildAction(guild.name, 'reset_start')}
 disabled={loading === guild.name}
 title={t('tools.reset_crash_backoff_and_start')}
 className="px-2 py-1.5 bg-muted hover:bg-muted text-muted-foreground rounded text-xs transition-colors cursor-pointer disabled:cursor-not-allowed focus-visible:ring-2 focus-visible:ring-amber-400 focus-visible:outline-none">
 <Zap className="w-3 h-3" aria-hidden="true" />
 </button>
 </>
 )}
 </div>
 </div>
 );
 };

 const alwaysOnGuilds = filteredGuilds.filter(g => g.always_on);
 const onDemandGuilds = filteredGuilds.filter(g => !g.always_on);

 // WCAG-A pre-flight 2026-08-12 (dark theme, exact token vars):
 // blue-400 (sky->blue map) on slate-950 7.72:1 · on blue-500/10 6.99:1 · /15 6.54:1 · /20 6.09:1 · /25 5.60:1
 // red-400 on red-500/10 6.50:1 · slate-300 on red-500/10 card 12.14:1 · rose-400 on rose-500/10 6.60:1 (kept, token)
 return (
 <div className="space-y-4">
 {/* Docker offline warning */}
 {dockerStatus?.status === 'offline' && (
 <div role="alert" className="flex items-center gap-3 p-3 bg-amber-500/10 border border-amber-500/20 rounded text-amber-500 text-xs">
 <AlertTriangle className="w-4 h-4 flex-shrink-0" aria-hidden="true" />
 <div className="flex-1">
 <p className="font-bold">{t('tools.sandbox_isolation_degraded')}</p>
 <p className="opacity-80">{t('tools.docker_desktop_is_not_running_sandbox_gu')}</p>
 </div>
 <button type="button" onClick={() => window.location.reload()}
 className="px-3 py-1 bg-amber-500/20 hover:bg-amber-500/30 rounded font-bold uppercase text-[11px] focus-visible:ring-2 focus-visible:ring-amber-400 focus-visible:outline-none">
 {t('tools.retry')}
 </button>
 </div>
 )}

 {/* Sub-tab Navigation */}
 <div role="group" aria-label={t('tools.guilds_view_modes')} className="flex border-b border-border pb-px">
 <button
 type="button"
 aria-pressed={subTab === 'overview'}
 onClick={() => setSubTab('overview')}
 className={cn(
 'flex items-center gap-2 px-4 py-2 border-b-2 text-xs font-mono font-bold uppercase transition-all focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none',
 subTab === 'overview'
 ? 'border-blue-500 text-blue-400 bg-blue-500/5'
 : 'border-transparent text-muted-foreground hover:text-foreground'
 )}
 >
 <Layers className="w-3.5 h-3.5" aria-hidden="true" />
 {t('tools.overview')}
 </button>
 <button
 type="button"
 aria-pressed={subTab === 'inspector'}
 onClick={() => setSubTab('inspector')}
 className={cn(
 'flex items-center gap-2 px-4 py-2 border-b-2 text-xs font-mono font-bold uppercase transition-all focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none',
 subTab === 'inspector'
 ? 'border-blue-500 text-blue-400 bg-blue-500/5'
 : 'border-transparent text-muted-foreground hover:text-foreground'
 )}
 >
 <Settings className="w-3.5 h-3.5" aria-hidden="true" />
 {t('tools.inspector_playground')}
 </button>
 </div>

 {subTab === 'overview' ? (
 <>
 {/* Header + Category Filters */}
 <div className="flex items-center justify-between gap-3 flex-wrap">
 <div className="flex items-center gap-2">
 <Cpu className="w-4 h-4 text-muted-foreground" aria-hidden="true" />
 <span className="text-xs text-muted-foreground font-mono">{guilds?.length || 0}{' '}{t('tools.guilds_registered')}</span>
 <span className="text-muted-foreground">·</span>
 <span className="text-xs text-emerald-500 font-mono">
 {guilds?.filter(g => g.running).length || 0} {t('tools.running_count')}
 </span>
 </div>
 {/* Docker status badge */}
 <div className="flex items-center gap-2">
 {dockerStatus === null ? (
 <span role="status" className="px-2 py-0.5 rounded text-[11px] font-bold bg-muted text-muted-foreground border border-border">
 {t('tools.docker')}
 </span>
 ) : dockerStatus.status === 'online' ? (
 <span role="status" className="px-2 py-0.5 rounded text-[11px] font-bold bg-emerald-500/20 text-emerald-400 border border-emerald-500/20">
 Docker {dockerStatus.version ? `v${dockerStatus.version}` : ''}
 </span>
 ) : dockerStatus.status === 'error' ? (
 <span role="status" className="px-2 py-0.5 rounded text-[11px] font-bold bg-red-500/20 text-red-400 border border-red-500/20">
 {t('tools.docker_unreachable')}
 </span>
 ) : (
 <span role="status" className="px-2 py-0.5 rounded text-[11px] font-bold bg-red-500/20 text-red-400 border border-red-500/20">
 {t('tools.docker_offline')}
 </span>
 )}
 {/* Hide inactive toggle */}
 <button
 type="button"
 aria-pressed={!hideInactive}
 onClick={() => setHideInactive(h => !h)}
 className="text-xs text-muted-foreground hover:text-foreground transition-colors px-2 py-1 rounded border border-border hover:border-border focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none"
 >
 {hideInactive ? t('tools.show_all_x').replace('{0}', String(guilds.length)) : t('tools.hide_inactive')}
 </button>
 </div>
 {/* Category filter pills */}
 <div role="group" aria-label={t('tools.guild_categories')} className="flex gap-1.5 flex-wrap">
 {CATEGORIES.map(cat => (
 <button
 key={cat}
 type="button"
 aria-pressed={activeCategory === cat}
 onClick={() => setActiveCategory(cat)}
 className={cn(
 'px-2.5 py-0.5 rounded text-[11px] font-bold border transition-colors uppercase focus-visible:ring-2 focus-visible:ring-blue-400 focus-visible:outline-none',
 activeCategory === cat
 ? cat === 'all'
 ? 'bg-muted text-foreground border-border'
 : CATEGORY_STYLE[cat as GuildCategory].cls + ' opacity-100'
 : 'bg-card text-muted-foreground border-border hover:border-border'
 )}
 >
 {cat === 'all' ? t('tools.all_x').replace('{0}', String(guilds.length)) : `${cat} (${categoryCounts[cat] || 0})`}
 </button>
 ))}
 </div>
 </div>

 {/* Sandbox Configuration Panel */}
 <div className="p-4 rounded border border-border bg-card space-y-4">
 <div className="flex items-center justify-between border-b border-border pb-3 flex-wrap gap-2">
 <div className="flex items-center gap-2">
 <ShieldCheck className="w-5 h-5 text-emerald-400" />
 <div>
 <h3 className="text-xs font-bold text-foreground uppercase font-mono">{t('tools.sandbox_security_profile')}</h3>
 <p className="text-[11px] text-muted-foreground font-mono">{t('tools.configure_execution_isolation_constraint')}</p>
 </div>
 </div>
 <div className="flex items-center gap-2">
 <span className={cn(
 "px-2 py-0.5 rounded text-[11px] font-mono font-bold uppercase border",
 sandboxEnabled 
 ? "bg-emerald-500/10 text-emerald-400 border-emerald-500/25"
 : "bg-muted text-muted-foreground border-border"
 )}>
 Sandbox: {sandboxEnabled ? t('tools.enabled') : t('tools.disabled')}
 </span>
 </div>
 </div>

 {/* Profile Options Grid */}
 <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
 {[
 {
 id: 'strict' as const,
 label: t('tools.strict'),
 desc: t('tools.full_isolation_docker_for_all_guilds_pro'),
 color: 'hover:border-red-500/30 active:border-red-500/50',
 activeColor: 'border-red-500 bg-red-500/10 text-red-400 shadow-[0_0_12px_rgba(239,68,68,0.05)]'
 },
 {
 id: 'balanced' as const,
 label: t('tools.balanced'),
 desc: t('tools.moderate_isolation_docker_for_bash_code_'),
 color: 'hover:border-blue-500/30 active:border-blue-500/50',
 activeColor: 'border-blue-500 bg-blue-500/10 text-blue-400 shadow-[0_0_12px_rgba(59,130,246,0.05)]'
 },
 {
 id: 'permissive' as const,
 label: t('tools.permissive'),
 desc: t('tools.no_isolation_no_docker_process_execution'),
 color: 'hover:border-emerald-500/30 active:border-emerald-500/50',
 activeColor: 'border-emerald-500 bg-emerald-500/10 text-emerald-400 shadow-[0_0_12px_rgba(16,185,129,0.05)]'
 }
 ].map((p) => {
 const isActive = sandboxProfile === p.id;
 return (
 <button
 key={p.id}
 type="button"
 onClick={() => handleProfileChange(p.id)}
 className={cn(
 "p-3 rounded border text-left transition-all duration-200 cursor-pointer flex flex-col space-y-1.5",
 isActive 
 ? p.activeColor 
 : "border-border bg-card text-muted-foreground " + p.color
 )}
 >
 <span className="text-xs font-bold font-mono uppercase ">{p.label}</span>
 <span className="text-[11px] text-muted-foreground leading-normal font-mono">{p.desc}</span>
 </button>
 );
 })}
 </div>
 </div>

 {/* Main Guild Cards Sections */}
 {filteredGuilds.length === 0 ? (
 <div className="flex flex-col items-center justify-center py-16 text-muted-foreground gap-3">
 <Cpu className="w-10 h-10 opacity-30" />
 <p className="text-sm font-mono text-muted-foreground">
 {activeCategory === 'all'
 ? t('tools.no_guilds_registered_yet')
 : t('tools.no_x_guilds_found').replace('{0}', String(activeCategory))}
 </p>
 <button
 type="button"
 onClick={() => refreshData()}
 className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded bg-muted hover:bg-muted text-foreground text-xs font-medium cursor-pointer transition-colors focus-visible:ring-2 focus-visible:ring-emerald-400 focus-visible:outline-none"
 >
 <RefreshCw className="w-3.5 h-3.5 text-muted-foreground" />
 <span>{t('tools.refresh_guilds')}</span>
 </button>
 </div>
 ) : (
 <div className="space-y-8">
 {/* Section 1: Always-On Systems */}
 <div className="space-y-3">
 <div className="border-b border-border pb-2">
 <h3 className="text-sm font-bold text-foreground uppercase font-mono flex items-center gap-2">
 <Cpu className="w-4 h-4 text-emerald-400" />
 {t('tools.always_on_systems')}
 </h3>
 </div>
 {alwaysOnGuilds.length === 0 ? (
 <p className="text-xs text-muted-foreground font-mono italic pl-2">{t('tools.no_always_on_guilds_fit_the_active_filte')}</p>
 ) : (
 <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3">
 {alwaysOnGuilds.map(renderGuildCard)}
 </div>
 )}
 </div>

 {/* Section 2: On-Demand (Lazy) Guilds */}
 <div className="space-y-3 pt-2">
 <div className="border-b border-border pb-2">
 <div className="flex items-baseline justify-between gap-4 flex-wrap">
 <h3 className="text-sm font-bold text-foreground uppercase font-mono flex items-center gap-2">
 <Zap className="w-4 h-4 text-blue-400" />
 {t('tools.on_demand_guilds')}
 </h3>
 <span className="text-[11px] text-muted-foreground font-mono">{t('tools.start_automatically_when_needed')}</span>
 </div>
 </div>
 {onDemandGuilds.length === 0 ? (
 <p className="text-xs text-muted-foreground font-mono italic pl-2">{t('tools.no_on_demand_guilds_fit_the_active_filte')}</p>
 ) : (
 <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-3">
 {onDemandGuilds.map(renderGuildCard)}
 </div>
 )}
 </div>
 </div>
 )}
 </>
 ) : (
 <GuildInspector bridge={bridge} notify={notify} guilds={guilds} />
 )}
 </div>
 );
}
