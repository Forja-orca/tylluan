import { useT } from '../i18n';
import React, { useState, useEffect, useCallback } from 'react';
import { 
 Plug, 
 Plus, 
 Trash2, 
 RefreshCw, 
 Globe, 
 Terminal, 
 AlertTriangle, 
 Server,
 ChevronDown,
 Copy,
 Check,
 Download,
 Share2,
 ShieldCheck
} from 'lucide-react';
import { NexusBridge, NexusEvent } from '../lib/nexus-bridge';
import { cn } from '../lib/utils';
import { usePolling } from '../hooks/usePolling';

interface McpServerInfo {
 name: string;
 url?: string;
 command?: string;
 args?: string[];
 active?: boolean;
 running?: boolean;
 tools?: { name: string; description: string }[];
}

export interface McpRegistryPanelProps {
 bridge: NexusBridge | null;
 notify: (msg: string, type?: 'info' | 'error') => void;
 events?: NexusEvent[];
}

interface McpCallLog {
 ts?: number;
 server?: string;
 tool?: string;
 intent?: string;
 agent_id?: string;
 status?: string;
 duration_ms?: number;
}

interface SandboxGrant {
 id?: string;
 ts?: number;
 guild?: string;
 tool: string;
 approved_by?: string;
 scope?: string;
 level?: string;
 timestamp?: number;
}

function parseArgs(input: string): string[] {
 const result: string[] = [];
 let current = '';
 let inQuotes = false;
 let quoteChar = '';

 for (let i = 0; i < input.length; i++) {
 const char = input[i];
 if (inQuotes) {
 if (char === quoteChar) {
 inQuotes = false;
 } else {
 current += char;
 }
 } else {
 if (char === '"' || char === "'") {
 inQuotes = true;
 quoteChar = char;
 } else if (char === ',') {
 result.push(current.trim());
 current = '';
 } else {
 current += char;
 }
 }
 }
 result.push(current.trim());
 return result.filter(Boolean);
}

export function McpRegistryPanel({ bridge, notify, events }: McpRegistryPanelProps) {
  const { t } = useT();
 const [servers, setServers] = useState<McpServerInfo[]>([]);
 const [loading, setLoading] = useState(true);
 const [error, setError] = useState<string | null>(null);
 
 // Real-time external MCP call log history
 const [calls, setCalls] = useState<McpCallLog[]>([]);
 const lastProcessedEventTs = React.useRef<number>(0);

 // Sandbox grants: managed via MCP tool calls (approve_action), not HTTP.
 // No /api/v1/grants endpoint exists in the kernel. The dashboard reads from
 // localStorage because it cannot invoke MCP tools directly. This is the only
 // viable path until the kernel exposes a grants HTTP endpoint or the dashboard
 // gets an MCP client. The 'tylluan_grant_updated' CustomEvent is dispatched
 // by PlanModePanel when a grant is approved/rejected via the bridge.
 const [grants, setGrants] = useState<SandboxGrant[]>([]);

 const fetchGrants = () => {
 const data = JSON.parse(localStorage.getItem('tylluan_sandbox_grants') || '[]') as SandboxGrant[];
 setGrants(data);
 };

 useEffect(() => {
 fetchGrants();
 window.addEventListener('tylluan_grant_updated', fetchGrants);
 return () => window.removeEventListener('tylluan_grant_updated', fetchGrants);
 }, []);

 // Listen to external_mcp_call SSE events
 React.useEffect(() => {
 if (!events?.length) return;
 
 // Check if there are events to process
 const newCalls = events
 .filter((ev) => ev.type === 'external_mcp_call' && ev.ts > lastProcessedEventTs.current)
 .map((ev) => (ev.data || ev) as McpCallLog);

 if (newCalls.length > 0) {
 const maxTs = Math.max(...newCalls.map((c) => c.ts || 0));
 if (maxTs > lastProcessedEventTs.current) {
 lastProcessedEventTs.current = maxTs;
 }

 setCalls(prev => {
 const merged = [...newCalls, ...prev];
 merged.sort((a, b) => (b.ts || 0) - (a.ts || 0));
 return merged.slice(0, 10);
 });
 }
 }, [events]);

 // Modal states
 const [isModalOpen, setIsModalOpen] = useState(false);
 const [newName, setNewName] = useState('');
 const [serverType, setServerType] = useState<'url' | 'command'>('url');
 const [newUrl, setNewUrl] = useState('');
 const [newCommand, setNewCommand] = useState('');
 const [newArgs, setNewArgs] = useState('');
 const [approvalNonce, setApprovalNonce] = useState('');
 const [approvalCode, setApprovalCode] = useState('');
 const [submitting, setSubmitting] = useState(false);
 
 // Integration setup hint modal
 const [isIntegrationModalOpen, setIsIntegrationModalOpen] = useState(false);
 const [setupHint, setSetupHint] = useState<{ kernel_url?: string; claude_desktop?: unknown; claude_code?: string; cursor?: unknown; [key: string]: unknown } | null>(null);
 const [copiedType, setCopiedType] = useState<string | null>(null);
 
 // Delete confirm state
 const [confirmDeleteName, setConfirmDeleteName] = useState<string | null>(null);

 // Active toggle & expand states
 const [togglingName, setTogglingName] = useState<string | null>(null);
 const [expandedServers, setExpandedServers] = useState<Record<string, boolean>>({});

 const fetchSetupHint = async () => {
 if (!bridge) return;
 try {
 const hint = await bridge.fetchRaw('/api/v1/setup-hint');
 setSetupHint(hint);
 } catch (err: unknown) {
 const msg = err instanceof Error ? err.message : t('tools.failed_to_fetch_integration_setup_hint');
 notify(msg, 'error');
 }
 };

 const copyToClipboard = (text: string, type: string) => {
 navigator.clipboard.writeText(text);
 setCopiedType(type);
 setTimeout(() => setCopiedType(null), 2000);
 notify(t('tools.x_config_snippet_copied_to_clipboard').replace('{0}', String(type)), 'info');
 };

 const downloadMcpJson = (content: string) => {
 const blob = new Blob([content], { type: 'application/json' });
 const url = URL.createObjectURL(blob);
 const a = document.createElement('a');
 a.href = url;
 a.download = 'mcp.json';
 document.body.appendChild(a);
 a.click();
 document.body.removeChild(a);
 URL.revokeObjectURL(url);
 notify(t('tools.successfully_downloaded_mcp_json'), 'info');
 };

 const fetchServers = useCallback(async (silent = false) => {
 if (!bridge) return;
 if (!silent) setLoading(true);
 try {
 const data = await bridge.listMcpExternal();
 setServers(Array.isArray(data) ? data : []);
 setError(null);
 } catch (err: unknown) {
 setError(err instanceof Error ? err.message : t('tools.failed_to_retrieve_mcp_registry'));
 } finally {
 if (!silent) setLoading(false);
 }
 }, [bridge, t]);

 // Live status synchronization on guild/mcp process changes
 React.useEffect(() => {
 if (!events?.length) return;
 const last = events[0];
 if (last.type === 'guild_spawned' || last.type === 'guild_killed') {
 setTimeout(() => fetchServers(true), 300);
 }
 }, [events, fetchServers]);

 const handleToggleActive = async (name: string, active: boolean) => {
 if (!bridge) return;
 setTogglingName(name);
 try {
 await bridge.toggleMcpExternal(name, active);
 notify(`Successfully ${active ? 'activated' : 'deactivated'} MCP server: ${name}`, 'info');
 fetchServers(true);
 } catch (err: unknown) {
 notify(err instanceof Error ? err.message : t('tools.failed_to_update_mcp_server_status'), 'error');
 } finally {
 setTogglingName(null);
 }
 };

 const toggleExpand = (name: string) => {
 setExpandedServers(prev => ({ ...prev, [name]: !prev[name] }));
 };

 useEffect(() => {
 fetchServers();
 }, [fetchServers]);

 // Polling via centralized coordinator (replaces 1 scattered setInterval)
 usePolling('mcp-servers', () => fetchServers(true), { interval: 'slow', enabled: !!bridge });

 const handleAddServer = async (e: React.FormEvent) => {
 e.preventDefault();
 if (!bridge) return;
 if (!newName.trim()) {
 notify(t('tools.server_name_is_required'), 'error');
 return;
 }

 setSubmitting(true);
 try {
 const payload: {
   name: string;
   url?: string;
   command?: string;
   args?: string[];
   approval_nonce?: string;
   approval_code?: string;
 } = { name: newName.trim() };
 if (approvalNonce.trim() && approvalCode.trim()) {
   payload.approval_nonce = approvalNonce.trim();
   payload.approval_code = approvalCode.trim();
 }
 if (serverType === 'url') {
 if (!newUrl.trim()) {
 notify(t('tools.server_url_is_required'), 'error');
 setSubmitting(false);
 return;
 }
 payload.url = newUrl.trim();
 } else {
 if (!newCommand.trim()) {
 notify(t('tools.command_is_required'), 'error');
 setSubmitting(false);
 return;
 }
 payload.command = newCommand.trim();
 if (newArgs.trim()) {
 payload.args = parseArgs(newArgs);
 }
 }

 await bridge.addMcpExternal(payload);
 notify(t('tools.successfully_added_mcp_server_x').replace('{0}', String(newName)), 'info');
 
 // Reset form and close
 setNewName('');
 setNewUrl('');
 setNewCommand('');
 setNewArgs('');
 setApprovalNonce('');
 setApprovalCode('');
 setIsModalOpen(false);
 
 // Refresh list
 fetchServers();
 } catch (err: unknown) {
 notify(err instanceof Error ? err.message : t('tools.failed_to_add_mcp_server'), 'error');
 } finally {
 setSubmitting(false);
 }
 };

 const handleDeleteServer = async (name: string) => {
 if (!bridge) return;
 try {
 await bridge.removeMcpExternal(name);
 notify(t('tools.removed_mcp_server_x').replace('{0}', String(name)), 'info');
 setConfirmDeleteName(null);
 fetchServers();
 } catch (err: unknown) {
 notify(err instanceof Error ? err.message : t('tools.failed_to_remove_mcp_server'), 'error');
 }
 };

 return (
 // WCAG pre-flight 2026-08-12 (dark theme, Obsidian Nocturne canvas #0A0D14 / #10141E):
 // All combos reuse tokens verified in phases 1-2 (slate-400/100 on slate-900,
 // emerald-400 on emerald-500/10, amber-400 on amber-500/10, slate-950 on emerald-500).
 // New in this batch: slate-950 on emerald-500 (#10B981) → 7.50:1 PASS;
 // slate-950 on emerald-600 → 5.03:1 PASS; slate-50 on slate-900 → 17.16:1 PASS.
 // violet-400 kept as text accent (violet-500 token FAILS AA at 3.43:1 — see batchA report).
 <div className="space-y-6">
 {/* Top Banner / Actions */}
 <div className="flex items-center justify-between gap-4 flex-wrap">
 <div className="flex items-center gap-3">
 <div className="w-10 h-10 bg-emerald-500/10 border border-emerald-500/20 rounded flex items-center justify-center">
 <Plug className="w-5 h-5 text-emerald-400" />
 </div>
 <div>
 <h2 className="text-lg font-bold font-sans text-foreground tracking-tight uppercase">{t('tools.mcp_external_registry')}</h2>
 <p className="text-xs text-muted-foreground font-mono">{t('tools.configure_external_model_context_protoco')}</p>
 </div>
 </div>

 <div className="flex items-center gap-3">
 <button
 onClick={() => fetchServers()}
 disabled={loading}
 className="p-2.5 rounded border border-border hover:border-border bg-card hover:bg-card text-muted-foreground hover:text-foreground transition-colors disabled:opacity-50"
 title={t('tools.refresh_list')}
 >
 <RefreshCw className={cn("w-4 h-4", loading && "animate-spin")} />
 </button>

 <button
 onClick={() => {
 fetchSetupHint();
 setIsIntegrationModalOpen(true);
 }}
 className="flex items-center gap-2 px-4 py-2 bg-card hover:bg-muted border border-border hover:border-border text-foreground rounded text-xs font-bold transition-all active:scale-95"
 >
 <Share2 className="w-4 h-4 text-emerald-400" />{' '}{t('tools.integrate_with_ide')}
 </button>

 <button
 onClick={() => setIsModalOpen(true)}
 className="flex items-center gap-2 px-4 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded text-xs font-bold transition-all active:scale-95"
 >
 <Plus className="w-4 h-4" />{' '}{t('tools.add_server')}
 </button>
 </div>
 </div>

 {/* Main Content Grid */}
 {error && (
 <div className="p-4 bg-red-500/10 border border-red-500/20 rounded flex items-start gap-3">
 <AlertTriangle className="w-5 h-5 text-red-500 shrink-0 mt-0.5" />
 <div>
 <h4 className="text-sm font-bold text-red-400">{t('tools.registry_connection_error')}</h4>
 <p className="text-xs text-red-500/80 mt-1">{error}</p>
 </div>
 </div>
 )}

 {loading && servers.length === 0 ? (
 <div className="flex flex-col items-center justify-center py-20 text-muted-foreground">
 <RefreshCw className="w-8 h-8 animate-spin text-emerald-500/50 mb-3" />
 <p className="text-xs font-mono">{t('tools.scanning_external_mcp_registry')}</p>
 </div>
 ) : servers.length === 0 ? (
 <div className="border border-dashed border-border rounded flex flex-col items-center justify-center py-16 px-4 bg-card text-center">
 <div className="w-12 h-12 bg-card border border-border rounded flex items-center justify-center text-muted-foreground mb-3">
 <Server className="w-6 h-6" />
 </div>
 <h3 className="text-sm font-bold font-sans text-foreground uppercase">{t('tools.no_external_mcp_servers')}</h3>
 <p className="text-xs text-muted-foreground max-w-sm mt-1">
 {t('tools.connect_public_http_endpoints_or_local_c')}
 </p>
 <button
 onClick={() => setIsModalOpen(true)}
 className="mt-4 flex items-center gap-2 px-4 py-2 bg-card hover:bg-muted text-foreground rounded text-xs border border-border transition-colors"
 >
 <Plus className="w-3.5 h-3.5" />{' '}{t('tools.register_first_server')}
 </button>
 </div>
 ) : (
 <div className="border border-border bg-card rounded overflow-hidden ">
 <div className="overflow-x-auto">
 <table className="w-full text-left border-collapse">
 <thead>
 <tr className="border-b border-border text-[11px] uppercase text-muted-foreground font-mono font-bold bg-card">
 <th className="py-3 px-5">{t('tools.name')}</th>
 <th className="py-3 px-5">{t('tools.type_location')}</th>
 <th className="py-3 px-5">{t('tools.status')}</th>
 <th className="py-3 px-5">{t('tools.active')}</th>
 <th className="py-3 px-5 text-right">{t('tools.actions')}</th>
 </tr>
 </thead>
 <tbody className="divide-y divide-border text-sm">
 {servers.map((server) => {
 const isUrl = !!server.url;
 const hasTools = server.tools && server.tools.length > 0;
 const isExpanded = !!expandedServers[server.name];
 
 return (
 <React.Fragment key={server.name}>
 <tr className="hover:bg-card transition-colors">
 <td className="py-4 px-5 font-mono font-bold text-foreground">
 <div className="flex items-center gap-2">
 {hasTools && (
 <button
 type="button"
 onClick={() => toggleExpand(server.name)}
 className="p-1 rounded hover:bg-muted text-muted-foreground hover:text-foreground transition-colors"
 >
 <ChevronDown className={cn("w-3.5 h-3.5 transition-transform duration-200", isExpanded && "rotate-180")} />
 </button>
 )}
 <span>{server.name}</span>
 </div>
 </td>
 <td className="py-4 px-5">
 {isUrl ? (
 <div className="flex items-center gap-2">
 <Globe className="w-3.5 h-3.5 text-blue-400 flex-shrink-0" />
 <span className="text-xs text-muted-foreground font-mono truncate max-w-[280px]" title={server.url}>
 {server.url}
 </span>
 </div>
 ) : (
 <div className="space-y-1">
 <div className="flex items-center gap-2">
 <Terminal className="w-3.5 h-3.5 text-violet-400 flex-shrink-0" />
 <span className="text-xs text-foreground font-mono truncate max-w-[200px]" title={server.command}>
 {server.command}
 </span>
 </div>
 {server.args && server.args.length > 0 && (
 <div className="flex items-center gap-1 flex-wrap pl-5">
 {server.args.map((arg, idx) => (
 <span key={idx} className="px-1.5 py-0.5 rounded bg-muted text-[11px] text-muted-foreground font-mono border border-border">
 {arg}
 </span>
 ))}
 </div>
 )}
 </div>
 )}
 </td>
 <td className="py-4 px-5">
 {server.active === false ? (
 <span className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded text-[11px] font-black border tracking-tight uppercase bg-muted text-muted-foreground border-border">
 <span className="w-1.5 h-1.5 rounded-full bg-muted" />
 {t('tools.inactive_2')}
 </span>
 ) : server.running ? (
 <span className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded text-[11px] font-black border tracking-tight uppercase bg-emerald-500/10 text-emerald-400 border-emerald-500/20 ">
 <span className="w-1.5 h-1.5 rounded-full bg-emerald-400 animate-pulse" />
 {t('tools.running')}
 </span>
 ) : (
 <span className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded text-[11px] font-black border tracking-tight uppercase bg-amber-500/10 text-amber-400 border-amber-500/20">
 <span className="w-1.5 h-1.5 rounded-full bg-amber-400 animate-pulse" />
 {t('tools.offline_2')}
 </span>
 )}
 </td>
 <td className="py-4 px-5">
 <button
 type="button"
 onClick={() => handleToggleActive(server.name, server.active === false)}
 disabled={togglingName === server.name}
 className={cn(
 "relative inline-flex h-5 w-9 shrink-0 cursor-pointer rounded-full border-2 border-transparent transition-colors duration-200 ease-in-out focus:outline-none disabled:opacity-50",
 server.active !== false ? "bg-emerald-500" : "bg-muted"
 )}
 >
 <span
 className={cn(
 "pointer-events-none inline-block h-3.5 w-3.5 transform rounded-full bg-card shadow ring-0 transition duration-200 ease-in-out",
 server.active !== false ? "translate-x-4" : "translate-x-0"
 )}
 />
 </button>
 </td>
 <td className="py-4 px-5 text-right">
 {confirmDeleteName === server.name ? (
 <div className="flex items-center justify-end gap-1.5">
 <button
 type="button"
 onClick={() => handleDeleteServer(server.name)}
 className="px-2 py-1 bg-red-600 hover:bg-red-700 text-white font-bold rounded text-[11px] uppercase transition-colors"
 >
 {t('tools.confirm')}
 </button>
 <button
 type="button"
 onClick={() => setConfirmDeleteName(null)}
 className="px-2 py-1 bg-muted hover:bg-muted text-muted-foreground rounded text-[11px] uppercase border border-border transition-colors"
 >
 {t('tools.cancel')}
 </button>
 </div>
 ) : (
 <button
 type="button"
 onClick={() => setConfirmDeleteName(server.name)}
 className="p-2 bg-muted hover:bg-red-500/15 text-muted-foreground hover:text-red-400 border border-border rounded transition-all active:scale-95"
 title={t('tools.delete_server_link')}
 >
 <Trash2 className="w-3.5 h-3.5" />
 </button>
 )}
 </td>
 </tr>
 {isExpanded && hasTools && (
 <tr className="bg-card border-b border-border">
 <td colSpan={5} className="py-3 px-8">
 <div className="space-y-2">
 <h4 className="text-[11px] font-bold uppercase text-muted-foreground font-mono">{t('tools.exposed_tools')} ({server.tools!.length})</h4>
 <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
 {server.tools!.map((tool) => (
 <div key={tool.name} className="p-2.5 rounded bg-card border border-border font-mono">
 <div className="text-xs font-bold text-emerald-400">{tool.name}</div>
 {tool.description && (
 <div className="text-[11px] text-muted-foreground mt-1 leading-relaxed">{tool.description}</div>
 )}
 </div>
 ))}
 </div>
 </div>
 </td>
 </tr>
 )}
 </React.Fragment>
 );
 })}
 </tbody>
 </table>
 </div>
 </div>
 )}

 {/* Live External MCP Call Log */}
 <div className="border border-border bg-card rounded overflow-hidden p-5 space-y-4">
 <div className="flex items-center justify-between border-b border-border pb-3">
 <div className="flex items-center gap-2">
 <RefreshCw className={cn("w-4 h-4 text-emerald-400", calls.length > 0 && "animate-pulse")} />
 <h3 className="text-sm font-bold text-foreground uppercase tracking-tight font-mono">{t('tools.live_external_mcp_call_log')}</h3>
 </div>
 {calls.length > 0 && (
 <button
 onClick={() => setCalls([])}
 className="text-[11px] text-muted-foreground hover:text-foreground font-mono font-bold uppercase transition-colors"
 >
 {t('tools.clear_log')}
 </button>
 )}
 </div>

 {calls.length === 0 ? (
 <div className="flex flex-col items-center justify-center py-10 text-muted-foreground">
 <p className="text-xs font-mono">{t('tools.waiting_for_external_mcp_server_calls')}</p>
 </div>
 ) : (
 <div className="overflow-x-auto">
 <table className="w-full text-left border-collapse">
 <thead>
 <tr className="border-b border-border text-[11px] uppercase text-muted-foreground font-mono font-bold">
 <th className="py-2 px-3">{t('tools.timestamp')}</th>
 <th className="py-2 px-3">{t('tools.server')}</th>
 <th className="py-2 px-3">{t('tools.tool_called')}</th>
 <th className="py-2 px-3">{t('tools.intent_query')}</th>
 <th className="py-2 px-3">{t('tools.client')}</th>
 <th className="py-2 px-3 text-right">{t('tools.status')}</th>
 </tr>
 </thead>
 <tbody className="divide-y divide-border text-xs font-mono">
 {calls.map((call, idx) => (
 <tr key={idx} className="hover:bg-card transition-colors">
 <td className="py-2.5 px-3 text-[11px] text-muted-foreground">
 {new Date(call.ts || Date.now()).toLocaleTimeString()}
 </td>
 <td className="py-2.5 px-3 font-bold text-foreground">
 {call.server}
 </td>
 <td className="py-2.5 px-3 text-emerald-400">
 {call.tool}
 </td>
 <td className="py-2.5 px-3 text-muted-foreground truncate max-w-[200px]" title={call.intent}>
 {call.intent}
 </td>
 <td className="py-2.5 px-3 text-muted-foreground">
 {call.agent_id}
 </td>
 <td className="py-2.5 px-3 text-right">
 {call.status === 'ok' ? (
 <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-emerald-500/10 text-emerald-400 text-[11px] font-bold uppercase">
 OK
 </span>
 ) : (
 <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-red-500/10 text-red-400 text-[11px] font-bold uppercase">
 ERROR
 </span>
 )}
 </td>
 </tr>
 ))}
 </tbody>
 </table>
 </div>
 )}
 </div>

 {/* Sandbox Capability Grants History Log */}
 <div className="border border-border bg-card rounded overflow-hidden p-5 space-y-4">
 <div className="flex items-center justify-between border-b border-border pb-3">
 <div className="flex items-center gap-2">
 <ShieldCheck className="w-4 h-4 text-amber-500 animate-pulse" />
 <h3 className="text-sm font-bold text-foreground uppercase tracking-tight font-mono">{t('tools.sandbox_capability_grants_log')}</h3>
 </div>
 {grants.length > 0 && (
 <button
 onClick={() => {
 localStorage.removeItem('tylluan_sandbox_grants');
 setGrants([]);
 }}
 className="text-[11px] text-muted-foreground hover:text-foreground font-mono font-bold uppercase transition-colors"
 >
 {t('tools.clear_log')}
 </button>
 )}
 </div>

 {grants.length === 0 ? (
 <div className="flex flex-col items-center justify-center py-10 text-muted-foreground">
 <p className="text-xs font-mono">{t('tools.no_grants_approved_in_this_session_yet')}</p>
 </div>
 ) : (
 <div className="overflow-x-auto">
 <table className="w-full text-left border-collapse">
 <thead>
 <tr className="border-b border-border text-[11px] uppercase text-muted-foreground font-mono font-bold">
 <th className="py-2 px-3">{t('tools.timestamp')}</th>
 <th className="py-2 px-3">{t('tools.request_id')}</th>
 <th className="py-2 px-3">{t('tools.guild_2')}</th>
 <th className="py-2 px-3">{t('tools.tool')}</th>
 <th className="py-2 px-3">{t('tools.approved_by')}</th>
 <th className="py-2 px-3 text-right">{t('tools.scope')}</th>
 </tr>
 </thead>
 <tbody className="divide-y divide-border text-xs font-mono">
 {grants.map((g, idx) => (
 <tr key={idx} className="hover:bg-card transition-colors">
 <td className="py-2.5 px-3 text-[11px] text-muted-foreground">
 {new Date(g.ts || Date.now()).toLocaleTimeString()}
 </td>
 <td className="py-2.5 px-3 text-muted-foreground">
 {g.id}
 </td>
 <td className="py-2.5 px-3 font-bold text-foreground">
 {g.guild}
 </td>
 <td className="py-2.5 px-3 text-amber-400">
 {g.tool}
 </td>
 <td className="py-2.5 px-3 text-muted-foreground">
 {g.approved_by}
 </td>
 <td className="py-2.5 px-3 text-right">
 <span className={cn(
 "inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] font-bold uppercase",
 g.scope === 'once' ? 'bg-amber-500/10 text-amber-400 border border-amber-500/20' :
 g.scope === 'session' ? 'bg-blue-500/10 text-blue-400 border border-blue-500/20' :
 'bg-emerald-500/10 text-emerald-400 border border-emerald-500/20'
 )}>
 {g.scope}
 </span>
 </td>
 </tr>
 ))}
 </tbody>
 </table>
 </div>
 )}
 </div>

 {/* Add Server Modal Dialog */}
 {isModalOpen && (
 <div className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 animate-in fade-in duration-200">
 <div 
 className="w-full max-w-lg bg-card border border-border rounded p-6 relative flex flex-col space-y-4 animate-in zoom-in-95 duration-200"
 onClick={(e) => e.stopPropagation()}
 >
 {/* Modal Header */}
 <div className="flex items-center justify-between">
 <div className="flex items-center gap-2">
 <Plug className="w-5 h-5 text-emerald-400" />
 <h3 className="text-md font-bold font-sans text-foreground uppercase tracking-tight">{t('tools.register_mcp_server')}</h3>
 </div>
 <button
 onClick={() => setIsModalOpen(false)}
 className="text-muted-foreground hover:text-foreground font-mono text-sm px-2 py-1 rounded hover:bg-muted"
 >
 ✕
 </button>
 </div>

 {/* Modal Form */}
 <form onSubmit={handleAddServer} className="space-y-4">
 {/* Server Name */}
 <div className="space-y-1.5">
 <label className="block text-[11px] font-bold text-muted-foreground uppercase font-mono">{t('tools.server_alias')}</label>
 <input
 type="text"
 required
 placeholder={t('tools.e_g_memory_service')}
 value={newName}
 onChange={(e) => setNewName(e.target.value)}
 className="w-full px-3.5 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-sm text-foreground font-mono"
 />
 </div>

 {/* Server Type selector */}
 <div className="space-y-1.5">
 <label className="block text-[11px] font-bold text-muted-foreground uppercase font-mono">{t('tools.connection_protocol')}</label>
 <div className="grid grid-cols-2 gap-3">
 <button
 type="button"
 onClick={() => setServerType('url')}
 className={cn(
 "flex items-center justify-center gap-2 p-3 rounded border font-bold text-xs uppercase transition-all",
 serverType === 'url'
 ? "bg-emerald-500/10 text-emerald-400 border-emerald-500/30"
 : "bg-card text-muted-foreground border-border hover:border-border"
 )}
 >
 <Globe className="w-4 h-4" /> HTTP/SSE URL
 </button>
 <button
 type="button"
 onClick={() => setServerType('command')}
 className={cn(
 "flex items-center justify-center gap-2 p-3 rounded border font-bold text-xs uppercase transition-all",
 serverType === 'command'
 ? "bg-violet-500/10 text-violet-400 border-violet-500/30"
 : "bg-card text-muted-foreground border-border hover:border-border"
 )}
 >
 <Terminal className="w-4 h-4" />{' '}{t('tools.stdio_command')}
 </button>
 </div>
 </div>

 {/* Conditional Inputs */}
 {serverType === 'url' ? (
 <div className="space-y-1.5 animate-in slide-in-from-top-2 duration-150">
 <label className="block text-[11px] font-bold text-muted-foreground uppercase font-mono">{t('tools.http_server_endpoint_url')}</label>
 <input
 type="url"
 required={serverType === 'url'}
 placeholder="http://localhost:5678/mcp-server/http"
 value={newUrl}
 onChange={(e) => setNewUrl(e.target.value)}
 className="w-full px-3.5 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-sm text-foreground font-mono"
 />
 </div>
 ) : (
 <div className="space-y-3 animate-in slide-in-from-top-2 duration-150">
 <div className="space-y-1.5">
 <label className="block text-[11px] font-bold text-muted-foreground uppercase font-mono">{t('tools.shell_executable_command')}</label>
 <input
 type="text"
 required={serverType === 'command'}
 placeholder={t('tools.e_g_node')}
 value={newCommand}
 onChange={(e) => setNewCommand(e.target.value)}
 className="w-full px-3.5 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-sm text-foreground font-mono"
 />
 </div>
 <div className="space-y-1.5">
 <div className="flex justify-between items-center">
 <label className="block text-[11px] font-bold text-muted-foreground uppercase font-mono">{t('tools.arguments_comma_separated')}</label>
 <span className="text-[11px] text-muted-foreground font-mono">{t('tools.optional')}</span>
 </div>
 <input
 type="text"
 placeholder={t('tools.e_g_path_to_server_js_db_tylluan')}
 value={newArgs}
 onChange={(e) => setNewArgs(e.target.value)}
 className="w-full px-3.5 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-sm text-foreground font-mono"
 />
 </div>
 </div>
 )}

 <div className="space-y-2 border-t border-border pt-3">
 <p className="text-[11px] text-muted-foreground font-mono leading-relaxed">
 {t('tools.first_attempt_returns')}{' '}<span className="text-amber-400">approval_required</span>{' '}{t('tools.with_a_nonce_read_the_one_time_code_in_t')}
 </p>
 <div className="grid grid-cols-2 gap-2">
 <input
 type="text"
 placeholder={t('tools.approval_nonce')}
 value={approvalNonce}
 onChange={(e) => setApprovalNonce(e.target.value)}
 className="w-full px-3 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-xs text-foreground font-mono"
 />
 <input
 type="text"
 placeholder={t('tools.one_time_code')}
 value={approvalCode}
 onChange={(e) => setApprovalCode(e.target.value)}
 className="w-full px-3 py-2 rounded bg-card border border-border focus:border-emerald-500 focus:outline-none text-xs text-foreground font-mono"
 />
 </div>
 </div>

 {/* Action Buttons */}
 <div className="flex gap-3 justify-end pt-4 border-t border-border">
 <button
 type="button"
 onClick={() => setIsModalOpen(false)}
 className="px-4 py-2 border border-border hover:border-border bg-card hover:bg-card text-muted-foreground hover:text-foreground rounded text-xs font-bold transition-colors"
 >
 {t('tools.cancel')}
 </button>
 <button
 type="submit"
 disabled={submitting}
 className="px-5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded text-xs font-bold transition-all disabled:opacity-50 flex items-center gap-2"
 >
 {submitting && <RefreshCw className="w-3 h-3 animate-spin" />}
 {t('tools.register_server')}
 </button>
 </div>
 </form>
 </div>
 </div>
 )}

 {/* MCP Integration Modal */}
 {isIntegrationModalOpen && (
 <div className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 animate-in fade-in duration-200">
 <div 
 className="w-full max-w-2xl bg-card border border-border rounded p-6 relative flex flex-col space-y-4 animate-in zoom-in-95 duration-200 max-h-[90vh] overflow-y-auto text-left"
 onClick={(e) => e.stopPropagation()}
 >
 {/* Header */}
 <div className="flex items-center justify-between border-b border-border pb-3">
 <div className="flex items-center gap-3">
 <div className="w-10 h-10 bg-emerald-500/10 border border-emerald-500/20 rounded flex items-center justify-center">
 <Share2 className="w-5 h-5 text-emerald-400" />
 </div>
 <div>
 <h3 className="text-md font-bold font-sans text-foreground uppercase tracking-tight">{t('tools.integrate_tylluan_with_your_ide_client')}</h3>
 <p className="text-xs text-muted-foreground font-mono">{t('tools.set_up_tylluan_as_a_model_context_protoc')}</p>
 </div>
 </div>
 <button
 onClick={() => setIsIntegrationModalOpen(false)}
 className="text-muted-foreground hover:text-foreground font-mono text-sm px-2.5 py-1 rounded hover:bg-muted transition-colors"
 >
 ✕
 </button>
 </div>

 {/* Token Info Banner */}
 <div className="p-3 bg-card border border-border rounded space-y-1">
 <div className="text-[11px] uppercase font-bold text-muted-foreground font-mono ">{t('tools.active_connection_properties')}</div>
 <div className="grid grid-cols-2 gap-4 text-xs font-mono">
 <div>
 <span className="text-muted-foreground">{t('tools.base_url')}</span>{' '}
 <span className="text-emerald-400 font-bold">{bridge?.getBaseUrl() || window.location.origin}</span>
 </div>
 <div>
 <span className="text-muted-foreground">{t('tools.token')}</span>{' '}
 <span className="text-amber-400 font-bold">
 {bridge?.hasPanelSession() ? 'Sesión HttpOnly activa' : 'Sin sesión (dev_mode o login pendiente)'}
 </span>
 </div>
 </div>
 </div>

 {/* Content Tab Box */}
 {(() => {
 const activeBaseUrl = bridge?.getBaseUrl() || window.location.origin;
 const activeToken = bridge?.hasPanelSession() ? 'panel-session' : '';
 const mcpUrl = `${activeBaseUrl}/mcp`;
 const authHeader = activeToken ? { Authorization: 'Bearer <token from .tylluan-token>' } : undefined;

 const claudeDesktopSnippet = JSON.stringify({
 mcpServers: {
 tylluan: {
 type: "http",
 url: mcpUrl,
 ...(authHeader ? { headers: authHeader } : {})
 }
 }
 }, null, 2);

 const vsCodeSnippet = JSON.stringify({
 mcpServers: {
 tylluan: {
 type: "http",
 url: mcpUrl,
 ...(authHeader ? { headers: authHeader } : {})
 }
 }
 }, null, 2);

 const claudeCodeCommand = activeToken
 ? `claude mcp add --transport http tylluan ${mcpUrl} --header "Authorization: Bearer <token from .tylluan-token>"`
 : `claude mcp add --transport http tylluan ${mcpUrl}`;

 return (
 <div className="space-y-4">
 {/* Download button row */}
 <div className="flex items-center justify-between bg-emerald-500/5 border border-emerald-500/10 p-3.5 rounded">
 <div>
 <h4 className="text-xs font-bold text-emerald-400 uppercase">{t('tools.one_click_configuration')}</h4>
 <p className="text-[11px] text-muted-foreground mt-0.5 leading-relaxed">
 {t('tools.download_pre_filled_configuration_file_c')}
 </p>
 </div>
 <button
 onClick={() => downloadMcpJson(claudeDesktopSnippet)}
 className="flex items-center gap-2 px-3.5 py-2 bg-primary hover:bg-primary/90 text-primary-foreground rounded text-xs font-bold transition-all active:scale-95 shrink-0"
 >
 <Download className="w-3.5 h-3.5" />{' '}{t('tools.download_mcp_json')}
 </button>
 </div>

 {/* Tabs Area */}
 <div className="grid grid-cols-2 md:grid-cols-4 gap-2 border-b border-border pb-3">
 {[
 { id: 'desktop', label: 'Claude Desktop' },
 { id: 'cursor', label: 'Cursor IDE' },
 { id: 'vscode', label: 'VS Code (Cline/Roo)' },
 { id: 'cli', label: 'Claude Code / CLI' }
 ].map(tab => (
 <button
 key={tab.id}
 type="button"
 onClick={() => setSetupHint((prev) => (prev ? { ...prev, active_tab: tab.id } : null))}
 className={cn(
 "py-2 px-3 text-xs font-bold uppercase rounded border font-mono transition-all text-center",
 (setupHint?.active_tab || 'desktop') === tab.id
 ? "bg-emerald-500/15 border-emerald-500/30 text-emerald-400 "
 : "bg-card text-muted-foreground border-border hover:border-border hover:text-foreground"
 )}
 >
 {tab.label}
 </button>
 ))}
 </div>

 {/* Tab Details */}
 <div className="space-y-3 font-sans">
 {((setupHint?.active_tab || 'desktop') === 'desktop') && (
 <div className="space-y-2 animate-in fade-in duration-150">
 <div className="text-xs text-muted-foreground leading-relaxed">
 {t('tools.append_this_block_to_your_claude_desktop')}
 </div>
 <div className="text-[11px] text-muted-foreground font-mono">
 {t('tools.location')}{' '}<span className="text-foreground">~/.claude/claude_desktop_config.json</span>
 </div>
 <div className="relative group">
 <pre className="p-3 bg-card border border-border rounded font-mono text-[11px] overflow-x-auto text-emerald-400/90 max-h-40">
 {claudeDesktopSnippet}
 </pre>
 <button
 type="button"
 onClick={() => copyToClipboard(claudeDesktopSnippet, 'Claude Desktop')}
 className="absolute top-2 right-2 p-1.5 bg-card border border-border hover:border-border text-muted-foreground hover:text-foreground rounded transition-all"
 title={t('tools.copy_config_snippet')}
 >
 {copiedType === 'Claude Desktop' ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
 </button>
 </div>
 </div>
 )}

 {((setupHint?.active_tab || 'desktop') === 'cursor') && (
 <div className="space-y-2 animate-in fade-in duration-150">
 <div className="text-xs text-muted-foreground leading-relaxed">
 {t('tools.add_a_new_mcp_server_in_cursor_under')}{' '}<span className="text-foreground font-bold">Settings → Features → MCP</span>:
 </div>
 <div className="p-3 bg-card border border-border rounded space-y-2 text-xs">
 <div>
 <span className="text-muted-foreground block font-mono text-[11px]">NAME</span>
 <span className="text-foreground font-mono font-bold">Tylluan</span>
 </div>
 <div>
 <span className="text-muted-foreground block font-mono text-[11px]">TYPE</span>
 <span className="text-foreground font-mono font-bold">HTTP</span>
 </div>
 <div className="relative group pr-8">
 <span className="text-muted-foreground block font-mono text-[11px]">URL</span>
 <span className="text-emerald-400 font-mono font-bold break-all">{mcpUrl}</span>
 <button
 type="button"
 onClick={() => copyToClipboard(mcpUrl, 'Cursor URL')}
 className="absolute top-1 right-0 p-1.5 bg-card border border-border hover:border-border text-muted-foreground hover:text-foreground rounded transition-all"
 title={t('tools.copy_url')}
 >
 {copiedType === 'Cursor URL' ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
 </button>
 </div>
 </div>
 </div>
 )}

 {((setupHint?.active_tab || 'desktop') === 'vscode') && (
 <div className="space-y-2 animate-in fade-in duration-150">
 <div className="text-xs text-muted-foreground leading-relaxed">
 {t('tools.add_the_server_config_into_cline_or_roo_')}
 </div>
 <div className="relative group">
 <pre className="p-3 bg-card border border-border rounded font-mono text-[11px] overflow-x-auto text-emerald-400/90 max-h-40">
 {vsCodeSnippet}
 </pre>
 <button
 type="button"
 onClick={() => copyToClipboard(vsCodeSnippet, 'VS Code')}
 className="absolute top-2 right-2 p-1.5 bg-card border border-border hover:border-border text-muted-foreground hover:text-foreground rounded transition-all"
 title={t('tools.copy_config_snippet')}
 >
 {copiedType === 'VS Code' ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
 </button>
 </div>
 </div>
 )}

 {((setupHint?.active_tab || 'desktop') === 'cli') && (
 <div className="space-y-3 animate-in fade-in duration-150">
 <div>
 <div className="text-xs text-muted-foreground leading-relaxed mb-1.5">
 {t('tools.run_this_command_in_your_terminal_to_int')}{' '}<span className="text-foreground font-bold">Claude Code</span>:
 </div>
 <div className="relative group">
 <pre className="p-3 bg-card border border-border rounded font-mono text-[11px] overflow-x-auto text-emerald-400/90 break-all pr-10">
 {claudeCodeCommand}
 </pre>
 <button
 type="button"
 onClick={() => copyToClipboard(claudeCodeCommand, 'Claude Code Command')}
 className="absolute top-2.5 right-2 p-1.5 bg-card border border-border hover:border-border text-muted-foreground hover:text-foreground rounded transition-all"
 title={t('tools.copy_command')}
 >
 {copiedType === 'Claude Code Command' ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
 </button>
 </div>
 </div>

 <div>
 <div className="text-xs text-muted-foreground leading-relaxed mb-1.5">
 {t('tools.for')}{' '}<span className="text-foreground font-bold">LM Studio</span>{' '}{t('tools.client_setup')}
 </div>
 <div className="p-3 bg-card border border-border rounded font-mono text-[11px] text-foreground break-all relative pr-10">
 <span className="text-muted-foreground block text-[11px] uppercase font-mono mb-0.5">{t('tools.lm_studio_endpoint')}</span>
 {mcpUrl}
 <button
 type="button"
 onClick={() => copyToClipboard(mcpUrl, 'LM Studio URL')}
 className="absolute top-2.5 right-2 p-1.5 bg-card border border-border hover:border-border text-muted-foreground hover:text-foreground rounded transition-all"
 title={t('tools.copy_endpoint')}
 >
 {copiedType === 'LM Studio URL' ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
 </button>
 </div>
 </div>
 </div>
 )}
 </div>
 </div>
 );
 })()}

 {/* Footer */}
 <div className="flex justify-end pt-3 border-t border-border">
 <button
 type="button"
 onClick={() => setIsIntegrationModalOpen(false)}
 className="px-5 py-2.5 bg-muted hover:bg-muted text-foreground rounded text-xs font-bold transition-all border border-border active:scale-95"
 >
 {t('tools.close_panel')}
 </button>
 </div>
 </div>
 </div>
 )}
 </div>
 );
}
