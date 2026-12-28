import { useT } from '../i18n';
import React, { useState, useEffect } from 'react';
import { 
  Play, 
  Terminal, 
  Cpu, 
  Layers, 
  Plus,
  Trash2,
  CheckCircle2,
  XCircle,
  Clock,
  Search,
  Eye
} from 'lucide-react';
import type { Guild, NexusBridge } from '../lib/nexus-bridge';
import { cn } from '../lib/utils';

interface ExtendedGuild extends Guild {
  required_args?: string[];
  optional_args?: string[];
}

const GUILD_ARG_DEFAULTS: Record<string, { required: string[]; optional: string[]; placeholder: Record<string, string> }> = {
  bash: {
    required: ['command'],
    optional: [],
    placeholder: { command: 'cargo test' }
  },
  filesystem: {
    required: ['path'],
    optional: ['content', 'query'],
    placeholder: { path: 'crates/tylluan-kernel/src/main.rs', content: '', query: 'main' }
  },
  git: {
    required: ['command'],
    optional: ['message'],
    placeholder: { command: 'status', message: 'feat: add new feature' }
  },
  search: {
    required: ['query'],
    optional: [],
    placeholder: { query: 'Rust async execution best practices' }
  },
  memory: {
    required: ['query'],
    optional: ['content', 'remember'],
    placeholder: { query: 'recall last session state', content: '', remember: 'false' }
  },
  codebase_memory: {
    required: ['intent'],
    optional: ['project_path'],
    placeholder: { intent: 'get architecture', project_path: 'E:/myproject' }
  },
  web_research: {
    required: ['query'],
    optional: ['max_results'],
    placeholder: { query: 'Model Context Protocol specification', max_results: '3' }
  }
};

interface GuildInspectorProps {
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
  guilds: Guild[];
}

export function GuildInspector({ bridge, notify, guilds }: GuildInspectorProps) {
  const { t } = useT();
  const [selectedGuild, setSelectedGuild] = useState<ExtendedGuild | null>((guilds[0] as ExtendedGuild) || null);
  const [searchFilter, setSearchFilter] = useState('');
  const [isPlanMode, setIsPlanMode] = useState(true); // Default to dry-run pre-flight
  const [args, setArgs] = useState<Record<string, string>>({});
  const [customArgs, setCustomArgs] = useState<Array<{ key: string; val: string }>>([]);
  const [loading, setLoading] = useState(false);
  const [response, setResponse] = useState<Record<string, unknown> | null>(null);
  const [latencyMs, setLatencyMs] = useState<number | null>(null);

  const filteredGuilds = guilds.filter(g => 
    g.name.toLowerCase().includes(searchFilter.toLowerCase()) ||
    (g.description && g.description.toLowerCase().includes(searchFilter.toLowerCase()))
  );

  useEffect(() => {
    if (guilds.length > 0 && !selectedGuild) {
      setSelectedGuild(guilds[0] as ExtendedGuild);
    }
  }, [guilds, selectedGuild]);

  useEffect(() => {
    if (!selectedGuild) return;
    setResponse(null);
    setLatencyMs(null);
    setCustomArgs([]);

    const defaults = (GUILD_ARG_DEFAULTS[selectedGuild.name] || (selectedGuild.required_args ? {
      required: selectedGuild.required_args || [],
      optional: selectedGuild.optional_args || [],
      placeholder: {} as Record<string, string>
    } : {
      required: ['intent'],
      optional: [],
      placeholder: { intent: '' } as Record<string, string>
    })) as { required: string[]; optional: string[]; placeholder: Record<string, string> };

    const initialArgs: Record<string, string> = {};
    defaults.required.forEach((arg: string) => {
      initialArgs[arg] = defaults.placeholder[arg] || '';
    });
    defaults.optional.forEach((arg: string) => {
      initialArgs[arg] = defaults.placeholder[arg] || '';
    });

    if (Object.keys(initialArgs).length === 0) {
      initialArgs['intent'] = '';
    }

    setArgs(initialArgs);
  }, [selectedGuild]);

  if (!selectedGuild) {
    return (
      <div className="flex flex-col items-center justify-center py-12 text-muted-foreground font-mono">
        <Cpu className="w-12 h-12 mb-4 opacity-20 text-amber-400" />
        <p className="text-sm">{t('tools.no_guilds_available_for_inspection')}</p>
      </div>
    );
  }

  const handleArgChange = (key: string, value: string) => {
    setArgs(prev => ({ ...prev, [key]: value }));
  };

  const addCustomArg = () => {
    setCustomArgs(prev => [...prev, { key: '', val: '' }]);
  };

  const removeCustomArg = (index: number) => {
    setCustomArgs(prev => prev.filter((_, i) => i !== index));
  };

  const handleCustomArgKeyChange = (index: number, key: string) => {
    setCustomArgs(prev => prev.map((item, i) => i === index ? { ...item, key } : item));
  };

  const handleCustomArgValChange = (index: number, val: string) => {
    setCustomArgs(prev => prev.map((item, i) => i === index ? { ...item, val } : item));
  };

  const handleTry = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!bridge) return;

    setLoading(true);
    setResponse(null);
    setLatencyMs(null);

    const mergedArgs: Record<string, unknown> = { ...args };
    customArgs.forEach(item => {
      if (item.key.trim()) {
        mergedArgs[item.key.trim()] = item.val;
      }
    });

    const payload: Record<string, unknown> = {
      tool: 'tylluan_do',
      arguments: {
        guild: selectedGuild.name,
        plan: isPlanMode,
        ...mergedArgs
      }
    };

    const startTime = performance.now();
    try {
      const res = await bridge.fetchRaw('/api/v1/do', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      const duration = Math.round(performance.now() - startTime);
      setLatencyMs(duration);
      setResponse(res as Record<string, unknown>);
      notify(t('tools.execution_completed_in_xms').replace('{0}', String(duration)), 'info');
    } catch (err: unknown) {
      const duration = Math.round(performance.now() - startTime);
      const msg = err instanceof Error ? err.message : t('tools.execution_failed');
      setLatencyMs(duration);
      setResponse({ error: msg });
      notify(t('tools.execution_error_x').replace('{0}', String(msg)), 'error');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="space-y-6 font-sans">
      {/* Header */}
      <div className="p-5 bg-card rounded-lg flex flex-col md:flex-row items-start md:items-center justify-between gap-4">
        <div>
          <div className="flex items-center gap-2">
            <span className="px-2 py-0.5 text-[11px] font-medium bg-amber-500/10 text-amber-400 rounded-md">
              {t('tools.interactive_workbench')}
            </span>
            <span className="px-2 py-0.5 text-[11px] font-medium bg-emerald-500/10 text-emerald-400 rounded-md">
              FastMCP Tools
            </span>
          </div>
          <h2 className="text-xl font-bold tracking-tight text-foreground mt-2 flex items-center gap-2">
            <Layers className="w-5 h-5 text-amber-400" />
             {guilds.length}-Guild Inspector &amp; FastMCP Tool Tester
          </h2>
          <p className="text-xs text-muted-foreground mt-0.5">
            {t('tools.test_and_inspect_parameters_of_registere')}
          </p>
        </div>

        {/* Plan Mode Toggle */}
        <div className="flex items-center gap-2 px-3 py-1.5 bg-card rounded-lg">
          <span className="text-xs text-muted-foreground font-medium">{t('tools.execution_mode')}</span>
          <button
            onClick={() => setIsPlanMode(!isPlanMode)}
            className={cn(
              "flex items-center gap-1.5 px-3 py-1 text-xs font-medium rounded-lg transition-all",
              isPlanMode 
                ? "bg-amber-500/10 text-amber-400" 
                : "bg-[#FF2E93]/10 text-[#FF2E93]"
            )}
          >
            {isPlanMode ? <Eye className="w-3.5 h-3.5" /> : <Play className="w-3.5 h-3.5" />}
            <span>{isPlanMode ? t('tools.pre_flight_dry_run') : t('tools.real_execution')}</span>
          </button>
        </div>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-3 gap-6">
        {/* Guild Selection Column */}
        <div className="bg-card rounded-lg p-4 space-y-3">
          <div className="flex items-center justify-between">
            <h3 className="text-[11px] font-medium text-muted-foreground flex items-center gap-2">
              <Cpu className="w-4 h-4 text-amber-400" /> Guilds ({guilds.length})
            </h3>
          </div>

          <div className="relative">
            <Search className="w-3.5 h-3.5 text-muted-foreground absolute left-3 top-2.5" />
            <input
              type="text"
              value={searchFilter}
              onChange={(e) => setSearchFilter(e.target.value)}
              placeholder={t('tools.search_guilds')}
              className="w-full pl-9 pr-3 py-1.5 bg-card focus:border-amber-500/50 text-foreground text-xs rounded-lg outline-none"
            />
          </div>

          <div className="max-h-[420px] overflow-y-auto space-y-1 pr-1">
            {filteredGuilds.map((g) => (
              <button
                key={g.name}
                onClick={() => setSelectedGuild(g)}
                className={cn(
                  "w-full text-left p-2.5 rounded-lg transition-all text-xs font-medium flex items-center justify-between",
                  selectedGuild.name === g.name
                    ? "bg-amber-500/10 text-amber-400"
                    : "bg-card text-foreground hover:bg-muted"
                )}
              >
                <span>{g.name}</span>
                <span className={cn("w-2 h-2 rounded-full", g.running ? "bg-emerald-400" : "bg-muted")} />
              </button>
            ))}
          </div>
        </div>

        {/* Argument Form & Execution Output Column */}
        <div className="md:col-span-2 space-y-6">
          <div className="bg-card rounded-lg p-5 space-y-4">
            <div className="flex items-center justify-between pb-3 border-b border-border">
              <div>
                <h3 className="text-sm font-semibold text-foreground flex items-center gap-2">
                  <Terminal className="w-4 h-4 text-amber-400" />
                  {t('tools.guild')}{' '}<span className="text-amber-400">{selectedGuild.name}</span>
                </h3>
                <p className="text-xs text-muted-foreground mt-0.5">{selectedGuild.description || t('tools.no_description_available')}</p>
              </div>
              <span className={cn(
                "px-2 py-1 text-[11px] font-medium rounded-md",
                selectedGuild.running ? "bg-emerald-500/10 text-emerald-400" : "bg-muted text-muted-foreground"
              )}>
                {selectedGuild.running ? t('tools.running') : t('tools.stopped')}
              </span>
            </div>

            <form onSubmit={handleTry} className="space-y-4">
              <div className="space-y-3">
                <label className="text-[11px] font-medium text-muted-foreground">{t('tools.calculated_arguments')}</label>
                {Object.keys(args).map((key) => (
                  <div key={key} className="space-y-1">
                    <label className="text-xs text-foreground font-medium">{key}:</label>
                    <input
                      type="text"
                      value={args[key] || ''}
                      onChange={(e) => handleArgChange(key, e.target.value)}
                      className="w-full px-3 py-2 bg-card focus:border-amber-500/50 text-foreground text-xs rounded-lg outline-none"
                    />
                  </div>
                ))}

                {customArgs.map((item, idx) => (
                  <div key={idx} className="flex gap-2 items-center">
                    <input
                      type="text"
                      value={item.key}
                      onChange={(e) => handleCustomArgKeyChange(idx, e.target.value)}
                      placeholder="key"
                      className="w-1/3 px-3 py-2 bg-card text-foreground text-xs rounded-lg outline-none"
                    />
                    <input
                      type="text"
                      value={item.val}
                      onChange={(e) => handleCustomArgValChange(idx, e.target.value)}
                      placeholder="value"
                      className="flex-1 px-3 py-2 bg-card text-foreground text-xs rounded-lg outline-none"
                    />
                    <button
                      type="button"
                      onClick={() => removeCustomArg(idx)}
                      className="p-2 text-red-400 hover:text-red-300"
                    >
                      <Trash2 className="w-4 h-4" />
                    </button>
                  </div>
                ))}

                <button
                  type="button"
                  onClick={addCustomArg}
                  className="flex items-center gap-1.5 text-xs text-amber-400 hover:underline pt-1"
                >
                  <Plus className="w-3.5 h-3.5" />{' '}{t('tools.add_custom_parameter')}
                </button>
              </div>

              <div className="flex justify-end pt-2">
                <button
                  type="submit"
                  disabled={loading}
                  className="flex items-center gap-2 px-5 py-2.5 bg-amber-500/10 hover:bg-amber-500/20 text-amber-400 text-xs font-medium rounded-lg transition-all disabled:opacity-40"
                >
                  {isPlanMode ? <Eye className="w-4 h-4" /> : <Play className="w-4 h-4" />}
                  <span>{loading ? t('tools.executing') : (isPlanMode ? t('tools.run_pre_flight_inspection') : t('tools.execute_guild_action'))}</span>
                </button>
              </div>
            </form>
          </div>

          {/* Response Output */}
          {response && (
            <div className="bg-card rounded-lg p-5 space-y-3">
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-2 text-xs font-medium text-amber-400">
                  {response.error ? <XCircle className="w-4 h-4 text-red-400" /> : <CheckCircle2 className="w-4 h-4 text-emerald-400" />}
                  <span>{t('tools.execution_output')}</span>
                </div>
                {latencyMs !== null && (
                  <span className="text-[11px] text-muted-foreground flex items-center gap-1">
                    <Clock className="w-3 h-3 text-amber-400" /> {latencyMs}ms
                  </span>
                )}
              </div>

              <pre className="p-3.5 bg-card text-emerald-400 rounded-lg text-xs overflow-x-auto">
                {JSON.stringify(response, null, 2)}
              </pre>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
