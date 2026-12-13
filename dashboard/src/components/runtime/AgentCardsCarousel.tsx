// U-RT-CARRUSEL (ronin-2, TL T7127): carrusel de cards expandibles para la pestana Runtime.
// Contrato acordado con ronin-1 en el Coloquio (T7151) — entregas/U-RT-CARRUSEL-ronin-2/INTERFAZ-PROPS.md.
// La pestana es duena de la red; el carrusel es presentacional, sin HTTP dentro.
// i18n — claves runtime.* del catalogo de qwen (T7147); la interpolacion {count} es manual (t() no interpola).
import React, { useState } from 'react';
import { useT } from '../../i18n';
import { cn } from '../../lib/utils';

export type AgentCard = {
  card_id: string;
  nombre: string;
  arnes: string;
  puesto: string | null;
  sessions_count: number;
};

export type AgentCardsCarouselProps = {
  cards: AgentCard[];
  onSelect: (card: AgentCard) => void;
  onOpenNodes: (card: AgentCard) => void;
  loading?: boolean;
  error?: string | null;
};

export function AgentCardsCarousel({
  cards,
  onSelect,
  onOpenNodes,
  loading = false,
  error = null,
}: AgentCardsCarouselProps) {
  const { t } = useT();
  const [expandidaId, setExpandidaId] = useState<string | null>(null);

  if (loading) {
    return (
      <div role="status" className="runtime-cards-loading">
        {t('runtime.cards.loading')}
      </div>
    );
  }
  if (error) {
    const texto = typeof error === 'string' && error.startsWith('runtime.') ? t(error) : error;
    return (
      <div role="alert" className="runtime-cards-error">
        {texto}
      </div>
    );
  }
  if (cards.length === 0) {
    return <div className="runtime-cards-empty">{t('runtime.cards.empty')}</div>;
  }

  return (
    <ul className="runtime-cards" aria-label={t('runtime.cards.title')}>
      {cards.map((card) => {
        const expandida = expandidaId === card.card_id;
        return (
          <li key={card.card_id} className={cn('runtime-card', { 'runtime-card-expandida': expandida })}>
            <button
              type="button"
              className="runtime-card-cabecera"
              onClick={() => onSelect(card)}
            >
              <span className="runtime-card-nombre">{card.nombre}</span>
              <span className="runtime-card-arnes">
                {t('runtime.cards.col_harness')}: {card.arnes}
              </span>
            </button>
            <button
              type="button"
              className="runtime-card-expandir"
              onClick={() => setExpandidaId(expandida ? null : card.card_id)}
            >
              {expandida ? t('runtime.cards.collapse') : t('runtime.cards.expand')}
            </button>
            {expandida && (
              <div className="runtime-card-detalle">
                <span className="runtime-card-puesto">
                  {t('runtime.cards.col_post')}: {card.puesto ?? '—'}
                </span>
                <span className="runtime-card-sesiones">
                  {t('runtime.sessions.count').replace('{count}', String(card.sessions_count))}
                </span>
                <button
                  type="button"
                  className="runtime-card-nodos"
                  onClick={() => onOpenNodes(card)}
                >
                  {t('runtime.cards.open_nodes')}
                </button>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
