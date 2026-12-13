// U-RT-NODOCARD (ronin-2, TL T7167; claves de qwen T7169): tarjeta lateral al pulsar un nodo del grafo.
// PRESENTACIONAL — el grafo (components/graph/**, del TL) es dueno de la red y de la fetch a
// GET /api/v1/silva/node/{id} (PLAN_RUNTIME_CARDS.md); este fichero NO vive en graph/**.
// Contenido SIEMPRE como texto plano (React escapa el string; nunca HTML inyectado).
// i18n — 10 claves runtime.node.* del catalogo de qwen (T7169); campos compartidos reutilizan
// runtime.nodes.col_* de U-RT-I18N (T7147); t() no interpola, {max} se sustituye a mano.
import React, { useEffect, useRef } from 'react';
import { useT } from '../../i18n';
import { cn } from '../../lib/utils';

export type NodeSilva = {
  id: string;
  kind: string;
  label: string;
  content: string;
  content_truncated: boolean;
  created_at: string;
  weight: number;
  author: string;
  agent_card_id: string | null;
  edges_count: number;
};

export type NodeSideCardEstado = 'carga' | 'ok' | 'error' | 'sin_permiso' | 'no_encontrado';

export type NodeSideCardProps = {
  node: NodeSilva | null;
  estado: NodeSideCardEstado;
  onClose: () => void;
  onOpenCard: (card_id: string) => void;
};

const CLAVE_ESTADO: Record<NodeSideCardEstado, string> = {
  carga: 'runtime.node.carga',
  error: 'runtime.node.error',
  sin_permiso: 'runtime.node.sin_permiso',
  no_encontrado: 'runtime.node.no_encontrado',
  ok: '',
};

export function NodeSideCard({ node, estado, onClose, onOpenCard }: NodeSideCardProps) {
  const { t } = useT();
  const ref = useRef<HTMLElement | null>(null);
  const noOk = estado !== 'ok';
  const cardId = estado === 'ok' && node ? node.agent_card_id : null;

  useEffect(() => {
    ref.current?.focus();
  }, []);

  useEffect(() => {
    const alPulsar = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', alPulsar);
    return () => document.removeEventListener('keydown', alPulsar);
  }, [onClose]);

  return (
    <aside
      ref={ref}
      tabIndex={-1}
      role="dialog"
      aria-label={noOk ? t(CLAVE_ESTADO[estado]) : t('runtime.node.title')}
      className={cn('node-side-card', { 'node-side-card-estado-error': noOk && estado !== 'carga' })}
    >
      <button
        type="button"
        className="node-side-card-cerrar"
        onClick={onClose}
        aria-label={t('runtime.node.close')}
      >
        ×
      </button>
      {noOk ? (
        <div role={estado === 'carga' ? 'status' : 'alert'} className="node-side-card-estado">
          {t(CLAVE_ESTADO[estado])}
        </div>
      ) : node ? (
        <>
          <h3 className="node-side-card-titulo">{node.label}</h3>
          <div className="node-side-card-meta">
            <span className="node-side-card-tipo">
              {t('runtime.nodes.col_kind')}: {node.kind}
            </span>
            <span className="node-side-card-autor">
              {t('runtime.node.col_author')}: {node.author}
            </span>
            <span className="node-side-card-peso">
              {t('runtime.nodes.col_weight')}: {node.weight}
            </span>
            <span className="node-side-card-aristas">
              {t('runtime.node.col_edges')}: {node.edges_count}
            </span>
            <span className="node-side-card-fecha">{node.created_at}</span>
          </div>
          <div className="node-side-card-contenido">{node.content}</div>
          {node.content_truncated && (
            <div role="note" className="node-side-card-truncado">
              {t('runtime.node.truncado').replace('{max}', '2000')}
            </div>
          )}
          {cardId && (
            <button
              type="button"
              className="node-side-card-vercard"
              onClick={() => {
                if (cardId) onOpenCard(cardId);
              }}
            >
              {t('runtime.node.open_card')}
            </button>
          )}
        </>
      ) : null}
    </aside>
  );
}
