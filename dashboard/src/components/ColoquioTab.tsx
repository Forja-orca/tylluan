import { MessageSquare, Users } from 'lucide-react';
import { useMemo, useState, useRef, useCallback, useEffect } from 'react';
import { NexusBridge } from '../lib/nexus-bridge';
import { cn } from '../lib/utils';
import { useNexus } from '../hooks/useNexus';
import { usePolling } from '../hooks/usePolling';
import { ColoquioChannel, ColoquioMessage } from './coloquio-types';
import { ColoquioChannelsPanel } from './ColoquioChannelsPanel';
import { ColoquioMessagesPanel } from './ColoquioMessagesPanel';
import { ColoquioAgentsPanel } from './ColoquioAgentsPanel';

const ERR_CHANNELS = 'No se pudieron cargar los canales de Coloquio.';
const ERR_THREAD = 'No se pudo cargar el hilo de mensajes.';
const ERR_NEW = 'No se pudieron recibir los mensajes nuevos.';
const ERR_UNREAD = 'No se pudieron cargar los mensajes no leídos.';
const ERR_POST = 'No se pudo enviar el mensaje.';
const ERR_CREATE = 'No se pudo crear el canal.';
const ERR_UPLOAD = 'No se pudo subir el archivo.';

interface ColoquioTabProps {
  bridge: NexusBridge | null;
  initialChannels?: ColoquioChannel[];
  initialMessages?: ColoquioMessage[];
}

export function ColoquioTab({ bridge, initialChannels, initialMessages }: ColoquioTabProps) {
  // Test-harness seeding only: when initial data is passed, an empty server answer must not wipe it.
  const seeded = useRef(initialChannels !== undefined || initialMessages !== undefined);
  const { events } = useNexus();
  const [channels, setChannels] = useState<ColoquioChannel[]>(() => initialChannels ?? []);
  const [selectedId, setSelectedId] = useState<string | null>(() => {
    if (typeof window !== 'undefined') {
      return new URLSearchParams(window.location.search).get('channel') || initialChannels?.[0]?.channel_id || null;
    }
    return initialChannels?.[0]?.channel_id || null;
  });
  const [messages, setMessages] = useState<ColoquioMessage[]>(() => initialMessages ?? []);
  const [hasMoreOlder, setHasMoreOlder] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const messagesRef = useRef<ColoquioMessage[]>([]);
  messagesRef.current = messages;
  
  // Real-time multi-agent streaming buffer mapping msg_id -> ColoquioMessage
  const [activeStreams, setActiveStreams] = useState<Record<string, ColoquioMessage>>({});

  const [draft, setDraft] = useState('');
  const [authorId, setAuthorId] = useState('jose');
  const [posting, setPosting] = useState(false);
  const [creating, setCreating] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [msgSearch, setMsgSearch] = useState('');
  const [unreadData, setUnreadData] = useState<{ channel_id: string; unread_count: number }[]>([]);
  const [attachments, setAttachments] = useState<{ file: string; name: string }[]>([]);
  const [uploading, setUploading] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [showNewChannel, setShowNewChannel] = useState(false);
  const [newChannelId, setNewChannelId] = useState('');
  const [newChannelName, setNewChannelName] = useState('');
  const [needsScrollToBottom, setNeedsScrollToBottom] = useState(false);
  const [showAgentPanel, setShowAgentPanel] = useState(true);
    const [showTemplates, setShowTemplates] = useState(false);
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [typingStatuses, setTypingStatuses] = useState<Record<string, { ts: number; status: string }>>({});
    const [compactMode, setCompactMode] = useState(false);

  const [dataError, setDataError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const hasSelectedInitial = useRef(false);
  const isAtBottom = useRef(true);
  const lastChRef = useRef<string | null>(null);
  const lastCntRef = useRef(0);
    const splitContainerRef = useRef<HTMLDivElement>(null);

  
  
  


  const unreadMap = useMemo(() => new Map(unreadData.map(c => [c.channel_id, c.unread_count])), [unreadData]);
  const totalUnread = useMemo(() => unreadData.reduce((s, c) => s + c.unread_count, 0), [unreadData]);
  
  const agentPresence = useMemo(() => {
    const map = new Map<string, number>();
    messages.forEach(m => {
      if ((map.get(m.author_id) ?? 0) < m.created_at) {
        map.set(m.author_id, m.created_at);
      }
    });
    
    // Default online status calculation
    const nowSecs = Date.now() / 1000;
    return Array.from(map.entries())
      .sort((a, b) => b[1] - a[1])
      .map(([id, lastSeen]) => {
        const d = nowSecs - lastSeen;
        const status: 'online' | 'idle' | 'offline' = d < 300 ? 'online' : d < 1800 ? 'idle' : 'offline';
        return { id, lastSeen, status };
      });
  }, [messages]);

  const selectedChannel = useMemo(() => channels.find(c => c.channel_id === selectedId), [channels, selectedId]);

  const fetchChannels = useCallback(async () => {
    if (!bridge) return;
    try {
      const d = await bridge.getColoquioChannels() as { channels?: ColoquioChannel[] };
      const chs = d.channels ?? [];
      setDataError(prev => (prev === ERR_CHANNELS ? null : prev));
      if (chs.length > 0 || !seeded.current) {
        setChannels(chs);
      }
      // Auto-select first channel only on initial desktop mount if user hasn't selected/deselected
      if (!hasSelectedInitial.current && chs.length > 0) {
        hasSelectedInitial.current = true;
        const isDesktop = typeof window !== 'undefined' && window.innerWidth >= 768;
        if (isDesktop && !selectedId) {
          setSelectedId(chs[0].channel_id);
        }
      }
    } catch {
      setDataError(ERR_CHANNELS);
    }
  }, [bridge, selectedId]);

  const fetchThread = useCallback(async () => {
    if (!bridge || !selectedId) return;
    try {
      const d = await bridge.getColoquioThread(selectedId, { limit: 50 }) as { messages?: ColoquioMessage[] };
      const nm = d.messages ?? [];
      setDataError(prev => (prev === ERR_THREAD ? null : prev));
      if (nm.length > 0 || !seeded.current) {
        setMessages(nm);
        setHasMoreOlder(nm.length >= 50);
      }
    } catch {
      setDataError(ERR_THREAD);
    }
  }, [bridge, selectedId]);

  const fetchOlderMessages = useCallback(async () => {
    if (!bridge || !selectedId || loadingOlder || !hasMoreOlder) return;
    const currentMsgs = messagesRef.current;
    if (currentMsgs.length === 0) return;
    const oldestTurn = currentMsgs[0].turn;
    setLoadingOlder(true);
    try {
      const d = await bridge.getColoquioThread(selectedId, { before_turn: oldestTurn, limit: 50 }) as { messages?: ColoquioMessage[] };
      const older = d.messages ?? [];
      if (older.length === 0) {
        setHasMoreOlder(false);
      } else {
        setMessages(prev => {
          const existingIds = new Set(prev.map(m => m.msg_id));
          const filteredOlder = older.filter(m => !existingIds.has(m.msg_id));
          return [...filteredOlder, ...prev];
        });
        setHasMoreOlder(older.length >= 50);
      }
    } catch (err) {
      console.error('Failed to fetch older messages:', err);
    } finally {
      setLoadingOlder(false);
    }
  }, [bridge, selectedId, loadingOlder, hasMoreOlder]);

  const fetchNewMessages = useCallback(async () => {
    if (!bridge || !selectedId) return;
    const currentMsgs = messagesRef.current;
    if (currentMsgs.length === 0) {
      return fetchThread();
    }
    const latestTurn = currentMsgs[currentMsgs.length - 1].turn;
    try {
      const d = await bridge.getColoquioThread(selectedId, { since_turn: latestTurn }) as { messages?: ColoquioMessage[] };
      const incoming = d.messages ?? [];
      if (incoming.length > 0) {
        setMessages(prev => {
          const existingIds = new Set(prev.map(m => m.msg_id));
          const fresh = incoming.filter(m => !existingIds.has(m.msg_id));
          if (fresh.length === 0) return prev;
          return [...prev, ...fresh];
        });
        if (isAtBottom.current) {
          setNeedsScrollToBottom(true);
        }
      }
      setDataError(prev => (prev === ERR_NEW ? null : prev));
    } catch {
      setDataError(ERR_NEW);
    }
  }, [bridge, selectedId, fetchThread]);

  const fetchUnread = useCallback(async () => {
    if (!bridge) return;
    try {
      const d = await bridge.getColoquioUnread('jose');
      setUnreadData(d.channels ?? []);
      setDataError(prev => (prev === ERR_UNREAD ? null : prev));
    } catch {
      setDataError(ERR_UNREAD);
    }
  }, [bridge]);

  useEffect(() => {
    fetchChannels();
  }, [fetchChannels]);

  useEffect(() => {
    fetchThread();
  }, [fetchThread, selectedId]);

  // Keep mutable references of polling functions to prevent stale closure bugs inside useEffect intervals
  const fetchThreadRef = useRef(fetchThread);
  const fetchChannelsRef = useRef(fetchChannels);
  const fetchUnreadRef = useRef(fetchUnread);
  const fetchNewMessagesRef = useRef(fetchNewMessages);

  useEffect(() => {
    fetchThreadRef.current = fetchThread;
  }, [fetchThread]);

  useEffect(() => {
    fetchChannelsRef.current = fetchChannels;
  }, [fetchChannels]);

  useEffect(() => {
    fetchUnreadRef.current = fetchUnread;
  }, [fetchUnread]);

  useEffect(() => {
    fetchNewMessagesRef.current = fetchNewMessages;
  }, [fetchNewMessages]);

  // Polling via centralized coordinator (replaces 3 scattered setInterval calls)
  usePolling('coloquio-unread', fetchUnread, { interval: 'quick', enabled: !!bridge });
  usePolling('coloquio-thread', () => { fetchNewMessages(); fetchChannels(); }, { interval: 'standard', enabled: !!bridge });

  // Handle SSE Real-time events
  useEffect(() => {
    if (!events.length) return;
    const ev = events[0];

    if (ev.type === 'coloquio:new_turn') {
      const d = ev.data as { channel_id?: string; author_id?: string };
      if (d.channel_id === selectedId) {
        fetchNewMessages();
        // Remove completed streaming frames if database registers new turn
        setActiveStreams(prev => {
          const next = { ...prev };
          Object.keys(next).forEach(k => {
            if (next[k].author_id === d.author_id) {
              delete next[k];
            }
          });
          return next;
        });
      }
      fetchChannels();
    }
    if (ev.type === 'coloquio:typing') {
      const d = ev.data as { author_id: string; status?: string };
      setTypingStatuses(p => ({
        ...p,
        [d.author_id]: { ts: Date.now(), status: d.status || 'escribiendo...' }
      }));
    }
    if (ev.type === 'coloquio:stream') {
      const d = ev.data as {
        channel_id?: string;
        author_id?: string;
        msg_id: string;
        delta?: string;
        state?: string;
        role?: string;
        turn?: number;
        created_at?: number;
        metadata?: string;
      };
      if (d.channel_id === selectedId) {
        setActiveStreams(prev => {
          const existing = prev[d.msg_id];
          const content = (existing?.content ?? '') + (d.delta ?? '');

          if (d.state === 'done' || d.state === 'error') {
            const next = { ...prev };
            delete next[d.msg_id];
            fetchNewMessages();
            return next;
          }

          return {
            ...prev,
            [d.msg_id]: {
              msg_id: d.msg_id,
              channel_id: d.channel_id || selectedId,
              author_id: d.author_id || 'unknown',
              role: d.role || 'agent',
              content: content,
              turn: d.turn || 0,
              created_at: d.created_at || (Date.now() / 1000),
              metadata: d.metadata || '{}'
            }
          };
        });
        setNeedsScrollToBottom(true);
      }
    }
  }, [events, selectedId, fetchNewMessages, fetchChannels]);

  // Clean up stale typing statuses (via coordinator instead of raw setInterval)
  usePolling('coloquio-typing-cleanup', () => {
    const now = Date.now();
    setTypingStatuses(p => {
      const next = { ...p };
      let changed = false;
      for (const [k, v] of Object.entries(next)) {
        if (now - v.ts > 4000) {
          delete next[k];
          changed = true;
        }
      }
      return changed ? next : p;
    });
  }, { interval: 'fast', enabled: true });

  useEffect(() => {
    if (!selectedId) return;
    if (selectedId !== lastChRef.current || (messages.length > lastCntRef.current && isAtBottom.current)) {
      setNeedsScrollToBottom(true);
    }
    lastChRef.current = selectedId;
    lastCntRef.current = messages.length;
  }, [messages, selectedId]);

  const selectChannel = (id: string) => {
    setSelectedId(id);
    setMsgSearch('');
    setHasMoreOlder(false);
    const u = unreadMap.get(id) ?? 0;
    if (u > 0 && bridge) {
      const ch = channels.find(c => c.channel_id === id);
      if (ch?.last_turn) {
        bridge.markColoquioRead(id, 'jose', ch.last_turn).then(() => fetchUnread());
      }
    }
  };

  const postMessage = async () => {
    if (!bridge || !selectedId || (!draft.trim() && !attachments.length) || posting) return;
    setPosting(true);
    try {
      const meta = attachments.length ? JSON.stringify({ attachments }) : '{}';
      await bridge.postColoquioMessage(selectedId, {
        author_id: authorId || 'jose',
        role: 'human',
        content: draft.trim() || ' ',
        metadata: meta
      });
      setDraft('');
      setAttachments([]);
      isAtBottom.current = true;
      setActionError(prev => (prev === ERR_POST ? null : prev));
      await fetchNewMessages();
    } catch {
      setActionError(ERR_POST);
    } finally {
      setPosting(false);
    }
  };

  const createChannel = async () => {
    if (!bridge || !newChannelId.trim() || creating) return;
    setCreating(true);
    try {
      await bridge.createColoquioChannel(newChannelId.trim(), newChannelName.trim() || newChannelId.trim());
      const id = newChannelId.trim();
      setNewChannelId('');
      setNewChannelName('');
      setShowNewChannel(false);
      setActionError(prev => (prev === ERR_CREATE ? null : prev));
      await fetchChannels();
      setSelectedId(id);
    } catch {
      setActionError(ERR_CREATE);
    } finally {
      setCreating(false);
    }
  };

  const deleteChannel = async (channelId: string, archive: boolean) => {
    if (!bridge) return;
    await bridge.deleteColoquioChannel(channelId, archive);
    if (selectedId === channelId) {
      setSelectedId(null);
    }
    await fetchChannels();
  };

  const markAllRead = async () => {
    if (!bridge) return;
    for (const ch of channels) {
      if (ch.last_turn > 0) {
        await bridge.markColoquioRead(ch.channel_id, 'jose', ch.last_turn);
      }
    }
    await fetchUnread();
  };

  const handleFileUpload = async (files: FileList | File[]) => {
    if (!bridge || !files.length) return;
    setUploading(true);
    try {
      const next = [...attachments];
      for (const f of Array.from(files)) {
        const r = await bridge.uploadFile(f);
        if (r.status === 'ok' || r.file) {
          next.push({ file: r.file, name: r.original_name || f.name });
        }
      }
      setAttachments(next);
      setActionError(prev => (prev === ERR_UPLOAD ? null : prev));
    } catch {
      setActionError(ERR_UPLOAD);
    } finally {
      setUploading(false);
    }
  };

  return (
    <div className="rounded-lg border border-border bg-card shadow-sm overflow-hidden flex flex-col font-sans" style={{ height: 'calc(100vh - 140px)' }}>
      {dataError && (
        <div role="alert" className="shrink-0 border-b border-rose-400/40 bg-rose-500/10 px-3.5 py-1.5 text-[11px] text-rose-700 dark:text-rose-300">
          {dataError}
        </div>
      )}
      {actionError && (
        <div role="alert" className="shrink-0 border-b border-rose-400/40 bg-rose-500/10 px-3.5 py-1.5 text-[11px] text-rose-700 dark:text-rose-300">
          {actionError}
        </div>
      )}
      {/* Top bar */}
      <div className="flex items-center justify-between px-3.5 py-2 border-b border-border bg-muted/50 shrink-0">
        <div className="flex items-center gap-2.5">
          <span className="text-xs font-bold text-primary">Coloquio</span>
          <span className="text-[11px] text-muted-foreground hidden sm:block">Canal de deliberación y coordinación agéntica</span>
          {totalUnread > 0 && (
            <span className="px-2 py-0.5 rounded border border-primary/30 bg-primary/10 text-primary text-[10px] font-mono font-semibold">
              {totalUnread} no leídos
            </span>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          {totalUnread > 0 && (
            <button
              type="button"
              onClick={markAllRead}
              className="flex items-center gap-1 text-[11px] font-semibold text-foreground px-2.5 py-0.5 rounded border border-border bg-card hover:bg-muted shadow-sm transition-colors cursor-pointer"
            >
              Marcar todo leído
            </button>
          )}
          <button
            type="button"
            onClick={() => setShowAgentPanel(v => !v)}
            aria-label={showAgentPanel ? "Ocultar panel de presencia" : "Mostrar panel de presencia"}
            title="Panel de presencia de agentes"
            className={cn(
              'px-2.5 py-0.5 rounded border text-[11px] font-semibold transition-colors cursor-pointer flex items-center gap-1 shadow-sm',
              showAgentPanel ? 'bg-primary/10 border-primary/40 text-primary' : 'bg-card border-border text-muted-foreground hover:text-foreground hover:bg-muted'
            )}
          >
            <Users className="w-3.5 h-3.5" />
            <span>Agentes</span>
          </button>
        </div>
      </div>

      {/* 3-panel body */}
      <div className="flex flex-1 overflow-hidden">
        {/* Sidebar Channels */}
        <div className={cn("shrink-0 h-full border-r border-border bg-muted/20", selectedId ? "hidden md:flex md:w-52" : "w-full md:w-52")}>
          <ColoquioChannelsPanel
            channels={channels}
            selectedId={selectedId}
            searchQuery={searchQuery}
            setSearchQuery={setSearchQuery}
            collapsedGroups={collapsedGroups}
            setCollapsedGroups={setCollapsedGroups}
            unreadMap={unreadMap}
            selectChannel={selectChannel}
            showNewChannel={showNewChannel}
            setShowNewChannel={setShowNewChannel}
            newChannelId={newChannelId}
            setNewChannelId={setNewChannelId}
            newChannelName={newChannelName}
            setNewChannelName={setNewChannelName}
            createChannel={createChannel}
            creating={creating}
            onDeleteChannel={deleteChannel}
          />
        </div>

        {/* Central Area: Chat Thread */}
        <div ref={splitContainerRef} className={cn("flex-1 flex overflow-hidden", !selectedId ? "hidden md:flex" : "flex")}>
          {/* Thread (Chat) */}
          <div
            className="flex-1 flex flex-col overflow-hidden bg-background/60 dark:bg-background/40 border-r border-border w-full"
          >
            {!selectedId ? (
              <div className="flex-1 flex flex-col items-center justify-center gap-2 p-6 text-center">
                <MessageSquare className="w-8 h-8 text-primary/30 mb-1" />
                <p className="text-xs font-bold text-foreground">Seleccione un canal</p>
                <p className="text-[11px] text-muted-foreground max-w-xs">Elija un canal del panel izquierdo para consultar el historial o participar en la deliberación.</p>
              </div>
            ) : (
              <ColoquioMessagesPanel
                selectedId={selectedId}
                selectedChannel={selectedChannel}
                messages={messages}
                activeStreams={activeStreams}
                msgSearch={msgSearch}
                setMsgSearch={setMsgSearch}
                compactMode={compactMode}
                setCompactMode={setCompactMode}
                needsScrollToBottom={needsScrollToBottom}
                setNeedsScrollToBottom={setNeedsScrollToBottom}
                isAtBottom={isAtBottom}
                typingStatuses={typingStatuses}
                authorId={authorId}
                setAuthorId={setAuthorId}
                showTemplates={showTemplates}
                setShowTemplates={setShowTemplates}
                attachments={attachments}
                setAttachments={setAttachments}
                uploading={uploading}
                isDragging={isDragging}
                setIsDragging={setIsDragging}
                draft={draft}
                setDraft={setDraft}
                posting={posting}
                postMessage={postMessage}
                handleFileUpload={handleFileUpload}
                bridge={bridge}
                fetchThread={fetchThread}
                hasMoreOlder={hasMoreOlder}
                loadingOlder={loadingOlder}
                onLoadOlder={fetchOlderMessages}
                onBackToChannels={() => setSelectedId(null)}
              />
            )}
          </div>

        </div>

        {/* Agent panel */}
        {showAgentPanel && (
          <div className="hidden lg:flex shrink-0">
            <ColoquioAgentsPanel
              agentPresence={agentPresence}
              typingStatuses={typingStatuses}
              selectedChannel={selectedChannel}
            />
          </div>
        )}
      </div>
    </div>
  );
}
