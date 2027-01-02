/** Color de cada pestaña (canales RGB), el mismo en la portada, el fondo y el menú. */
export const COLOR_SECCION: Record<string, string> = {
  overview: '63,244,255',
  memory: '251,191,36',
  coloquio: '56,189,248',
  approvals: '244,114,182',
  tools: '163,230,53',
  settings: '192,132,252',
};

export interface Seccion {
  tab: string;
  nombre: string;
  detalle: string;
  /** Pide una decisión o algo falla. */
  aviso?: boolean;
}

/** Sitio de la raíz i de n, en fracciones del lienzo: la primera arriba y el resto en rueda. */
export function sitio(i: number, n: number): [number, number] {
  const a = -Math.PI / 2 + (i * 2 * Math.PI) / n;
  return [0.5 + Math.cos(a) * 0.35, 0.5 + Math.sin(a) * 0.36];
}

export interface Rama {
  /** Punto del tronco del que sale (0 a 1). */
  desde: number;
  giro: number;
  largo: number;
  curva: number;
}

/** Ramas de una sección: pseudoaleatorias pero siempre las mismas. */
export function ramas(tab: string, cuantas = 12): Rama[] {
  let s = 7;
  for (const c of tab) s = (s * 31 + c.charCodeAt(0)) % 2147483647;
  const azar = () => (s = (s * 16807) % 2147483647) / 2147483647;
  return Array.from({ length: cuantas }, () => ({
    desde: 0.3 + azar() * 0.68,
    giro: (azar() - 0.5) * 2.6,
    largo: 0.25 + azar() * 0.75,
    curva: azar() - 0.5,
  }));
}
