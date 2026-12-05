/**
 * Modelo de las «raíces vivas» de Tylluan (vista Cortex).
 *
 * Reutiliza el diseño de la raíz de Senedd (árbol semilla cuyas ramas tienen un «nacimiento»
 * y aparecen o se retraen con el nivel) pero en 3D: cada recurso es una raíz que sale de una
 * semilla central hacia una dirección de una esfera, y crece o decrece con su uso real.
 * Aquí solo hay funciones puras (sin DOM): se prueban sin canvas.
 */

export type Vec3 = [number, number, number];

/** Una raíz principal: un recurso de Tylluan medido en este momento. */
export interface DefRaiz {
  id: string;
  nombre: string;
  /** Nivel objetivo 0-1 (cuánto debe estar crecida). */
  nivel: number;
  /** Valor legible para la leyenda («68 %», «3 en cola»...). */
  valor: string;
  /** Ramas con nombre propio y nivel propio (p. ej. un guild activo cada una). */
  hijos?: Array<{ id: string; nombre: string; nivel: number }>;
}

export interface Rama {
  pts: Vec3[];
  /** Vector perpendicular a la rama para el vaivén. */
  perp: Vec3;
  grosor: number;
  prof: number;
  /** Nivel a partir del que empieza a crecer y cuánto nivel tarda en completarse. */
  nace: number;
  dura: number;
  fase: number;
  /** Clave del nivel que la gobierna: id de la raíz o id de un hijo con nombre. */
  clave: string;
  raiz: number;
  /** Índice de la rama madre y fracción de la madre donde nace (-1 si es tronco). */
  padre: number;
  u: number;
}

export interface Metricas {
  status?: {
    system?: { cpu_usage?: number; memory_percent?: number; used_memory_mb?: number; total_memory_mb?: number };
  } | null;
  golden?: {
    inference_budget?: { waiting_now?: number; permits?: number; wait_ms?: { p95?: number } };
    errors?: { rate_percent?: number; total_errors?: number };
    saturation?: { node_count?: number; edge_count?: number };
  } | null;
  utilization?: {
    active?: number;
    total?: number;
    active_guilds?: Array<{ name: string; idle_secs?: number; tools?: number }>;
  } | null;
  interoception?: { stress_level?: number } | null;
}

export const RADIO_MUNDO = 300;
const SEGMENTOS = 18;
const PROF_MAX = 3;
/** Segundos de inactividad a los que la rama de un guild ha decrecido a ~37 %. */
const GUILD_DECAE_S = 900;
const GUILD_NIVEL_MIN = 0.08;
/** Cada recurso asoma siempre un poco, para que la esfera se lea aunque esté en reposo. */
export const TRONCO_MIN = 0.16;

const clamp01 = (x: number) => (Number.isFinite(x) ? Math.max(0, Math.min(1, x)) : 0);
const num = (x: unknown): number | null => (typeof x === 'number' && Number.isFinite(x) ? x : null);

/** Traduce lo que el kernel mide ahora a las raíces que se dibujan. Nunca lanza: lo que falta queda a 0 y «—». */
export function metricasARaices(m: Metricas): DefRaiz[] {
  const cpu = num(m.status?.system?.cpu_usage);
  const ram = num(m.status?.system?.memory_percent);
  const espera = num(m.golden?.inference_budget?.waiting_now);
  const p95 = num(m.golden?.inference_budget?.wait_ms?.p95);
  const nodos = num(m.golden?.saturation?.node_count);
  const aristas = num(m.golden?.saturation?.edge_count);
  const errores = num(m.golden?.errors?.rate_percent);
  const estres = num(m.interoception?.stress_level);
  const guilds = m.utilization?.active_guilds ?? [];
  const hijos = guilds.slice(0, 16).map((g) => {
    const idle = num(g.idle_secs) ?? GUILD_DECAE_S * 10;
    return { id: `guild:${g.name}`, nombre: g.name, nivel: Math.max(GUILD_NIVEL_MIN, Math.exp(-idle / GUILD_DECAE_S)) };
  });
  const activoGuild = hijos.reduce((a, h) => Math.max(a, h.nivel), 0);

  return [
    { id: 'cpu', nombre: 'CPU', nivel: clamp01((cpu ?? 0) / 100), valor: cpu === null ? '—' : `${Math.round(cpu)} %` },
    { id: 'ram', nombre: 'RAM', nivel: clamp01((ram ?? 0) / 100), valor: ram === null ? '—' : `${Math.round(ram)} %` },
    {
      id: 'inferencia',
      nombre: 'Inferencia',
      nivel: clamp01(0.06 + Math.log2(1 + (espera ?? 0)) / 3 + Math.min(0.5, (p95 ?? 0) / 20000)),
      valor: espera === null ? '—' : `${espera} en cola · p95 ${p95 === null ? '—' : `${(p95 / 1000).toFixed(1)} s`}`,
    },
    {
      id: 'guilds',
      nombre: 'Guilds',
      nivel: hijos.length ? clamp01(0.3 + 0.7 * activoGuild) : 0,
      valor: m.utilization ? `${m.utilization.active ?? hijos.length} activos de ${m.utilization.total ?? '—'}` : '—',
      hijos,
    },
    {
      id: 'memoria',
      nombre: 'Memoria',
      nivel: clamp01(Math.log10(1 + (nodos ?? 0)) / 5),
      valor: nodos === null ? '—' : `${nodos.toLocaleString('es-ES')} nodos · ${(aristas ?? 0).toLocaleString('es-ES')} aristas`,
    },
    {
      id: 'estres',
      nombre: 'Estrés',
      nivel: clamp01(Math.max(0.04, (errores ?? 0) / 10, estres ?? 0)),
      valor: errores === null && estres === null ? '—' : `${(errores ?? 0).toFixed(1)} % errores`,
    },
  ];
}

/** Generador determinista (mismo que la raíz de Senedd): la forma no salta entre refrescos. */
export function azar(semilla: number): () => number {
  let s = semilla % 2147483647;
  if (s <= 0) s += 2147483646;
  return () => (s = (s * 16807) % 2147483647) / 2147483647;
}

const suma = (a: Vec3, b: Vec3): Vec3 => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
const escala = (a: Vec3, k: number): Vec3 => [a[0] * k, a[1] * k, a[2] * k];
const cruz = (a: Vec3, b: Vec3): Vec3 => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
export const unit = (a: Vec3): Vec3 => {
  const l = Math.hypot(a[0], a[1], a[2]) || 1;
  return [a[0] / l, a[1] / l, a[2] / l];
};

/** Un vector unitario perpendicular a `v`, girado `ang` radianes alrededor de `v`. */
function perpendicular(v: Vec3, ang: number): Vec3 {
  const base: Vec3 = Math.abs(v[1]) < 0.9 ? [0, 1, 0] : [1, 0, 0];
  const p1 = unit(cruz(v, base));
  const p2 = unit(cruz(v, p1));
  return unit(suma(escala(p1, Math.cos(ang)), escala(p2, Math.sin(ang))));
}

/** Direcciones repartidas por igual en una esfera (espiral de Fibonacci). */
export function direccionesEsfera(n: number): Vec3[] {
  const out: Vec3[] = [];
  const oro = Math.PI * (3 - Math.sqrt(5));
  for (let i = 0; i < n; i++) {
    const y = n === 1 ? 0 : 1 - (2 * (i + 0.5)) / n;
    const r = Math.sqrt(1 - y * y);
    out.push([Math.cos(oro * i) * r, y, Math.sin(oro * i) * r]);
  }
  return out;
}

/** Construye el árbol 3D de todas las raíces. Cada rama aparece en el array después de su madre. */
export function construirRaices(raices: DefRaiz[], semilla = 20261204): Rama[] {
  const az = azar(semilla);
  const ramas: Rama[] = [];
  const dirs = direccionesEsfera(raices.length);

  function crecer(origen: Vec3, dir: Vec3, largo: number, grosor: number, prof: number, nace: number,
    clave: string, raiz: number, padre: number, u: number, conNombre?: DefRaiz['hijos']): void {
    const pts: Vec3[] = [];
    let v = unit(dir);
    let p = origen;
    const giro = perpendicular(v, az() * Math.PI * 2);
    const curva = (az() - 0.5) * 0.5;
    for (let i = 0; i <= SEGMENTOS; i++) {
      pts.push(p);
      const ondula = Math.sin(i * (0.5 + az() * 0.4)) * 0.06;
      v = unit(suma(v, escala(giro, curva / SEGMENTOS + ondula)));
      p = suma(p, escala(v, largo / SEGMENTOS));
    }
    const yo = ramas.length;
    const dura = prof === 0 ? 0.85 : 0.12 + az() * 0.06;
    // nace + dura <= 1: con el recurso al 100 % todas las ramas llegan a crecer del todo
    ramas.push({
      pts, perp: perpendicular(v, az() * Math.PI * 2), grosor, prof,
      nace: Math.min(nace, 1 - dura), dura, fase: az() * Math.PI * 2, clave, raiz, padre, u,
    });
    if (prof >= PROF_MAX) return;
    const nombrados = prof === 0 && conNombre && conNombre.length ? conNombre : null;
    const hijos = nombrados ? nombrados.length : prof === 0 ? 9 : prof === 1 ? 3 : 2;
    for (let k = 0; k < hijos; k++) {
      const uh = Math.min(0.95, (k + 0.6 + az() * 0.3) / (hijos + 0.5));
      const i = Math.floor(uh * SEGMENTOS);
      const tangente = unit(suma(pts[Math.min(SEGMENTOS, i + 1)], escala(pts[i], -1)));
      const aparta = prof === 0 ? 0.75 + az() * 0.75 : 0.45 + az() * 0.6;
      const dh = unit(suma(escala(tangente, Math.cos(aparta)), escala(perpendicular(tangente, az() * Math.PI * 2), Math.sin(aparta))));
      const largoH = prof === 0 ? largo * (0.42 + az() * 0.3) : largo * (0.45 + az() * 0.25);
      const naceH = nombrados ? 0 : Math.min(0.98, nace + uh * 0.85 * 0.92 + 0.02 + (prof ? az() * 0.06 : 0));
      const claveH = nombrados ? nombrados[k].id : clave;
      crecer(pts[i], dh, largoH, grosor * 0.55, prof + 1, naceH, claveH, raiz, yo, uh);
    }
  }

  raices.forEach((r, i) => crecer([0, 0, 0], dirs[i], RADIO_MUNDO * 0.8, 4.2, 0, 0, r.id, i, -1, 0, r.hijos));
  return ramas;
}

/**
 * Fracción crecida (0-1) de cada rama según los niveles actuales. Una rama no asoma hasta que su madre
 * ha crecido más allá del punto donde nace, así las raíces se encogen desde las puntas hacia la semilla.
 */
export function fraccionesVisibles(ramas: Rama[], niveles: Record<string, number>): Float32Array {
  const f = new Float32Array(ramas.length);
  ramas.forEach((r, i) => {
    const propio = Math.max(0, Math.min(1, ((niveles[r.clave] ?? 0) - r.nace) / r.dura));
    f[i] = r.padre < 0 ? Math.max(TRONCO_MIN, propio) : f[r.padre] >= r.u ? propio : 0;
  });
  return f;
}

export interface NodoMemoria {
  id: string;
  etiqueta: string;
  rama: number;
  /** Posición a lo largo de la rama cuando está crecida del todo (0-1). */
  u: number;
  desvio: Vec3;
}

function hash(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
  return h >>> 0;
}

/**
 * Engancha cada recuerdo de Silva a una rama: los del Coloquio y el enrutado a los guilds, el resto a la raíz
 * de memoria. Al encogerse la rama el nodo se desliza hacia su base
 * (se aprietan); al crecer, se esparcen.
 */
export function engancharNodos(
  nodos: Array<{ id: string; etiqueta: string; tipo: string }>, ramas: Rama[], raices: DefRaiz[],
): NodoMemoria[] {
  const indice = (id: string) => raices.findIndex((r) => r.id === id);
  return nodos.map((n) => {
    const h = hash(n.id);
    const t = n.tipo.toLowerCase() + ' ' + n.id.toLowerCase();
    // Todo lo de Silva es memoria; lo del Coloquio y el enrutado vive en los guilds que lo usan.
    let ri = t.includes('coloquio') || t.includes('routing') || t.includes('guild') ? indice('guilds') : indice('memoria');
    if (ri < 0) ri = h % raices.length;
    const candidatas = ramas.map((r, i) => (r.raiz === ri && r.prof >= 1 ? i : -1)).filter((i) => i >= 0);
    const rama = candidatas.length ? candidatas[h % candidatas.length] : ramas.findIndex((r) => r.raiz === ri);
    const a = azar(h);
    return {
      id: n.id, etiqueta: n.etiqueta, rama: Math.max(0, rama), u: 0.2 + a() * 0.8,
      desvio: escala(unit([a() - 0.5, a() - 0.5, a() - 0.5]), 6 + a() * 16),
    };
  });
}
