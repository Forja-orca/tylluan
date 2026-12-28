/** Las seis pestañas del panel, en orden. */
export const MAIN_TABS = ['overview', 'memory', 'coloquio', 'approvals', 'tools', 'settings'] as const;

/** Nombres antiguos (marcadores, enlaces, pestaña guardada) hacia la pestaña actual. */
export function resolveTab(id: string): string {
  const aliases: Record<string, string> = {
    team: 'coloquio',
    audit: 'approvals',
    guilds: 'tools',
    models: 'settings',
    'control-room': 'settings',
    diagnostic: 'settings',
    lab: 'settings',
    runtime: 'overview',
  };
  const target = aliases[id] ?? id;
  return (MAIN_TABS as readonly string[]).includes(target) ? target : 'overview';
}

export interface HomeHealth {
  status?: string;
  components?: {
    embeddings?: { ok?: boolean };
    silva?: { ok?: boolean; nodes?: number; edges?: number };
    guilds?: { ok?: boolean; active?: number; total?: number };
  };
}

export interface Attention {
  id: 'offline' | 'approvals' | 'approvals_unknown' | 'contradictions' | 'embeddings' | 'tools' | 'degraded';
  tab: string;
  section?: string;
  count?: number;
}

/**
 * Solo lo que pide una decisión. Sin dato no se afirma nada.
 * `silva.ok` no se usa: el kernel lo pone en falso cuando la memoria está vacía.
 */
export function homeAttention(input: {
  online: boolean;
  /** null = la consulta falló. */
  approvals: number | null;
  contradictions: number | null;
  health: HomeHealth | null;
}): Attention[] {
  const { health } = input;
  // Sin haber conectado nunca se está cargando, no desconectado.
  if (!input.online) return health ? [{ id: 'offline', tab: 'settings', section: 'technical' }] : [];
  const out: Attention[] = [];
  if (input.approvals === null) out.push({ id: 'approvals_unknown', tab: 'approvals' });
  else if (input.approvals > 0) out.push({ id: 'approvals', tab: 'approvals', count: input.approvals });
  if (input.contradictions) out.push({ id: 'contradictions', tab: 'memory', section: 'contradictions', count: input.contradictions });
  if (health?.components?.embeddings?.ok === false) out.push({ id: 'embeddings', tab: 'settings', section: 'inference' });
  if (health?.components?.guilds?.active === 0) out.push({ id: 'tools', tab: 'tools' });
  const degraded = health?.status === 'degraded' || health?.status === 'critical';
  if (degraded && !out.some((a) => a.id === 'embeddings' || a.id === 'tools')) {
    out.push({ id: 'degraded', tab: 'settings', section: 'technical' });
  }
  return out;
}

/** Deja en la URL la subsección que la pantalla de destino lee al montarse. */
export function setSection(section: string | undefined): void {
  const url = new URL(window.location.href);
  if (section) url.searchParams.set('section', section);
  else url.searchParams.delete('section');
  url.searchParams.delete('tab');
  window.history.replaceState(null, '', url);
}
