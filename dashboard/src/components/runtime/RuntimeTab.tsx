// U-UI-RUNTIME (ronin-2, TL T7234): pestana Runtime — tabla de puestos + carrusel de cards + nodos.
// Reasignada a ronin-2 tras el silencio de ronin-1 (su v1 servia de borrador; aqui interpolacion
// manual porque t() no interpola, y sin tocar i18n.ts). La pestana es duena de la red (bridge.fetchRaw);
// el carrusel y el NodeSideCard son presentacionales (contratos de ronin-2, ya en main 8fe2b0e7).
// Contrato — PLAN_RUNTIME_CARDS.md — GET /api/v1/runtime/posts, GET /api/v1/agent-cards,
// PUT /api/v1/runtime/posts/{id} con {card_id|null}, GET /api/v1/agent-cards/{id}/nodes,
// GET /api/v1/silva/node/{id}. i18n — claves runtime.* de qwen (T7147/T7169) ya en main; solo
// app.tabs.runtime es clave nueva. INTOCABLES graph/** intactos (este fichero NO vive ahi).
import React, { useEffect, useState } from 'react';
import { useT } from '../../i18n';
import { AgentCardsCarousel, type AgentCard } from './AgentCardsCarousel';
import { NodeSideCard, type NodeSilva, type NodeSideCardEstado } from './NodeSideCard';

export type RuntimePost = {
  post_id: string;
  kind: 'TL' | 'operario' | 'worker' | 'barredor' | 'revisor';
  label: string;
  card_id: string | null;
};

export type AgentCardData = {
  card_id: string;
  harness: string;
  name: string;
  born_at: string;
  last_seen: string;
  sessions_count: number;
  post_id: string | null;
  birth_node_id: string | null;
};

export type RuntimeNode = {
  id: string;
  kind: string;
  label: string;
  weight: number;
};

export type HerdrPanel = {
  pane_id: string;
  workspace_id: string | null;
  tab_id: string | null;
  harness: string | null;
  agent_name: string | null;
  presence: 'idle' | 'working' | 'blocked' | 'done' | 'unknown';
  availability: string;
  availability_source: string;
};

export type HerdrPresence = {
  enabled: boolean;
  status: 'ok' | 'disabled' | 'not_configured' | 'unreachable' | 'unsupported_platform';
  source: string;
  observed_at_unix: number;
  panels: HerdrPanel[];
  note: string;
};

type BridgeLike = {
  fetchRaw: (url: string, init?: RequestInit) => Promise<unknown>;
};

type RuntimeTabProps = {
  bridge: BridgeLike | null;
};

function interpola(plantilla: string, vars: Record<string, string>): string {
  let texto = plantilla;
  for (const [clave, valor] of Object.entries(vars)) {
    texto = texto.replace('{' + clave + '}', valor);
  }
  return texto;
}

function isUnauthorizedError(err: unknown): boolean {
  if (err instanceof Error) {
    return /401|Unauthorized/i.test(err.message);
  }
  return false;
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export function RuntimeTab({ bridge }: RuntimeTabProps) {
  const { t } = useT();
  const [posts, setPosts] = useState<RuntimePost[] | null>(null);
  const [cards, setCards] = useState<AgentCardData[] | null>(null);
  const [nodes, setNodes] = useState<RuntimeNode[] | null>(null);
  const [nodesLoading, setNodesLoading] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [unauthorized, setUnauthorized] = useState(false);
  const [sideOpen, setSideOpen] = useState(false);
  const [sideNode, setSideNode] = useState<NodeSilva | null>(null);
  const [sideEstado, setSideEstado] = useState<NodeSideCardEstado>('carga');
  const [herdr, setHerdr] = useState<HerdrPresence | null>(null);

  useEffect(() => {
    if (!bridge) {
      // sin bridge no hay red — pinta vacio en lugar de colgar en carga
      setPosts([]);
      setCards([]);
      setLoading(false);
      return;
    }
    const b = bridge;
    let cancelled = false;
    async function load() {
      setLoading(true);
      try {
        const [postsRaw, cardsRaw] = await Promise.all([
          b.fetchRaw('/api/v1/runtime/posts'),
          b.fetchRaw('/api/v1/agent-cards'),
        ]);
        if (cancelled) return;
        setPosts(Array.isArray(postsRaw) ? (postsRaw as RuntimePost[]) : []);
        setCards(Array.isArray(cardsRaw) ? (cardsRaw as AgentCardData[]) : []);
      } catch (err) {
        if (cancelled) return;
        if (isUnauthorizedError(err)) {
          setUnauthorized(true);
        } else {
          setError(errorMessage(err));
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    }
    load();
    // HERDR-F1: presencia solo del operador; si esta sesion no lo es, la
    // seccion dice desconocido y el resto de la pestana sigue igual.
    b.fetchRaw('/api/v1/runtime/herdr/presence')
      .then((raw) => {
        if (!cancelled && raw && typeof raw === 'object') setHerdr(raw as HerdrPresence);
      })
      .catch(() => {
        if (!cancelled) setHerdr(null);
      });
    return () => {
      cancelled = true;
    };
  }, [bridge]);

  const assignPost = async (postId: string, cardId: string | null) => {
    if (!bridge) return;
    const b = bridge;
    try {
      await b.fetchRaw('/api/v1/runtime/posts/' + encodeURIComponent(postId), {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ card_id: cardId }),
      });
      setPosts((prev) =>
        prev ? prev.map((p) => (p.post_id === postId ? { ...p, card_id: cardId } : p)) : prev
      );
    } catch (err) {
      if (isUnauthorizedError(err)) {
        setUnauthorized(true);
      } else {
        setError(errorMessage(err));
      }
    }
  };

  // Interruptor del operador en pantalla: validate da el etag y edit
  // escribe solo herdr.enabled por la via validada de config.
  const toggleHerdr = async (enabled: boolean) => {
    if (!bridge) return;
    const b = bridge;
    try {
      const edits = [{ key: 'herdr.enabled', value: enabled }];
      const validado = (await b.fetchRaw('/api/v1/config/validate', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ edits }),
      })) as { etag?: string };
      await b.fetchRaw('/api/v1/config/edit', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ edits, etag: validado?.etag }),
      });
      const raw = await b.fetchRaw('/api/v1/runtime/herdr/presence');
      if (raw && typeof raw === 'object') setHerdr(raw as HerdrPresence);
    } catch (err) {
      if (isUnauthorizedError(err)) {
        setUnauthorized(true);
      } else {
        setError(errorMessage(err));
      }
    }
  };

  const openNodes = async (cardId: string) => {
    if (!bridge) return;
    const b = bridge;
    setNodesLoading(true);
    setNodes(null);
    try {
      const raw = await b.fetchRaw('/api/v1/agent-cards/' + encodeURIComponent(cardId) + '/nodes?limit=500&offset=0');
      setNodes(Array.isArray(raw) ? (raw as RuntimeNode[]) : []);
    } catch (err) {
      if (isUnauthorizedError(err)) {
        setUnauthorized(true);
      } else {
        setError(errorMessage(err));
      }
    } finally {
      setNodesLoading(false);
    }
  };

  const openNodeDetail = async (nodeId: string) => {
    if (!bridge) return;
    const b = bridge;
    setSideOpen(true);
    setSideEstado('carga');
    setSideNode(null);
    try {
      const raw = await b.fetchRaw('/api/v1/silva/node/' + encodeURIComponent(nodeId));
      if (raw && typeof raw === 'object') {
        setSideNode(raw as NodeSilva);
        setSideEstado('ok');
      } else {
        setSideEstado('no_encontrado');
      }
    } catch (err) {
      if (isUnauthorizedError(err)) {
        setUnauthorized(true);
      } else if (/404|not found/i.test(errorMessage(err))) {
        setSideEstado('no_encontrado');
      } else {
        setSideEstado('error');
      }
    }
  };

  if (unauthorized) {
    return (
      <div data-testid="runtime-unauthorized" role="alert" className="runtime-unauthorized">
        <p>{t('runtime.cards.no_access')}</p>
        <p>{t('runtime.cards.no_access_note')}</p>
      </div>
    );
  }

  if (error) {
    return (
      <div data-testid="runtime-error" role="alert" className="runtime-error">
        {t('runtime.error.load')}
      </div>
    );
  }

  if (loading || posts === null || cards === null) {
    return (
      <div data-testid="runtime-loading" role="status" className="runtime-loading">
        {t('runtime.loading')}
      </div>
    );
  }

  const agentCards: AgentCard[] = (cards ?? []).map((c) => ({
    card_id: c.card_id,
    nombre: c.name,
    arnes: c.harness,
    puesto: c.post_id,
    sessions_count: c.sessions_count,
  }));

  return (
    <div data-testid="runtime-tab" className="runtime-tab">
      {/* Puestos del flujo */}
      <section data-testid="runtime-posts" className="runtime-posts">
        <h2>{t('runtime.posts.title')}</h2>
        <p>{t('runtime.posts.subtitle')}</p>
        {posts.length === 0 ? (
          <p data-testid="runtime-posts-empty">{t('runtime.posts.empty')}</p>
        ) : (
          <table data-testid="runtime-posts-table" className="w-full border-collapse">
            <thead>
              <tr>
                <th>{t('runtime.posts.col_post')}</th>
                <th>{t('runtime.posts.col_kind')}</th>
                <th>{t('runtime.posts.col_card')}</th>
                <th>{t('runtime.posts.assign')}</th>
              </tr>
            </thead>
            <tbody>
              {posts.map((post) => {
                const kindLabel = t(('runtime.posts.kind_' + post.kind.toLowerCase()) as never);
                const assigned = post.card_id != null ? cards?.find((c) => c.card_id === post.card_id) : undefined;
                return (
                  <tr key={post.post_id}>
                    <td>{post.label}</td>
                    <td>{kindLabel}</td>
                    <td>{assigned ? assigned.name : '—'}</td>
                    <td>
                      <label htmlFor={'runtime-assign-' + post.post_id} className="sr-only">
                        {interpola(t('runtime.posts.assign_title'), { post: post.label })}
                      </label>
                      <select
                        id={'runtime-assign-' + post.post_id}
                        data-testid={'runtime-assign-' + post.post_id}
                        value={post.card_id ?? ''}
                        onChange={(e) => void assignPost(post.post_id, e.target.value === '' ? null : e.target.value)}
                      >
                        <option value="">—</option>
                        {agentCards.map((c) => (
                          <option key={c.card_id} value={c.card_id}>
                            {c.nombre}
                          </option>
                        ))}
                      </select>
                      {post.card_id != null && (
                        <button type="button" className="runtime-post-unassign" onClick={() => void assignPost(post.post_id, null)}>
                          {t('runtime.posts.unassign')}
                        </button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </section>


      {/* HERDR-F1: presencia de paneles, separada de la disponibilidad */}
      <section data-testid="runtime-herdr" className="runtime-herdr">
        <h2>{t('runtime.herdr.title')}</h2>
        <p>{t('runtime.herdr.switch_help')}</p>
        <p>{t('runtime.herdr.presence_note')}</p>
        <label htmlFor="runtime-herdr-switch">
          <input
            id="runtime-herdr-switch"
            data-testid="runtime-herdr-switch"
            type="checkbox"
            checked={herdr?.enabled === true}
            disabled={herdr === null}
            onChange={(e) => void toggleHerdr(e.target.checked)}
          />
          {t('runtime.herdr.switch_label')}
        </label>
        {herdr === null ? (
          <p data-testid="runtime-herdr-unknown">{t('runtime.herdr.unknown')}</p>
        ) : herdr.status === 'disabled' ? (
          <p data-testid="runtime-herdr-disabled">{t('runtime.herdr.disabled')}</p>
        ) : herdr.status !== 'ok' ? (
          <p data-testid="runtime-herdr-unreachable">{t('runtime.herdr.unreachable')}</p>
        ) : herdr.panels.length === 0 ? (
          <p data-testid="runtime-herdr-empty">{t('runtime.herdr.empty')}</p>
        ) : (
          <table data-testid="runtime-herdr-table" className="w-full border-collapse">
            <thead>
              <tr>
                <th>{t('runtime.herdr.col_pane')}</th>
                <th>{t('runtime.herdr.col_harness')}</th>
                <th>{t('runtime.herdr.col_presence')}</th>
                <th>{t('runtime.herdr.col_availability')}</th>
              </tr>
            </thead>
            <tbody>
              {herdr.panels.map((panel) => (
                <tr key={panel.pane_id}>
                  <td>{panel.agent_name ?? panel.pane_id}</td>
                  <td>{panel.harness ?? '—'}</td>
                  <td>{t(('runtime.herdr.state_' + panel.presence) as never)}</td>
                  <td>{t('runtime.herdr.availability_unknown')}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>

      {/* Cards de agentes (carrusel presentacional de ronin-2) */}
      <AgentCardsCarousel
        cards={agentCards}
        onSelect={() => {}}
        onOpenNodes={(card) => {
          void openNodes(card.card_id);
        }}
      />

      {/* Nodos de la card cuyos nodos se abrieron */}
      {nodes !== null && (
        <section data-testid="runtime-nodes" className="runtime-nodes">
          <h2>{t('runtime.nodes.title')}</h2>
          {nodesLoading ? (
            <p role="status">{t('runtime.nodes.loading')}</p>
          ) : nodes.length === 0 ? (
            <p>{t('runtime.nodes.empty')}</p>
          ) : (
            <table data-testid="runtime-nodes-table" className="w-full border-collapse">
              <thead>
                <tr>
                  <th>{t('runtime.nodes.col_id')}</th>
                  <th>{t('runtime.nodes.col_kind')}</th>
                  <th>{t('runtime.nodes.col_label')}</th>
                  <th>{t('runtime.nodes.col_weight')}</th>
                </tr>
              </thead>
              <tbody>
                {nodes.map((n) => (
                  <tr key={n.id}>
                    <td>{n.id}</td>
                    <td>{n.kind}</td>
                    <td>
                      <button type="button" className="runtime-node-abrir" onClick={() => void openNodeDetail(n.id)}>
                        {n.label}
                      </button>
                    </td>
                    <td>{n.weight}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          <p>{interpola(t('runtime.nodes.total'), { count: String(nodes.length) })}</p>
        </section>
      )}

      {/* Detalle lateral del nodo (NodeSideCard presentacional de ronin-2) */}
      {sideOpen && (
        <NodeSideCard
          node={sideNode}
          estado={sideEstado}
          onClose={() => {
            setSideOpen(false);
            setSideNode(null);
            setSideEstado('carga');
          }}
          onOpenCard={(card_id) => {
            void openNodes(card_id);
          }}
        />
      )}
    </div>
  );
}

export default RuntimeTab;
