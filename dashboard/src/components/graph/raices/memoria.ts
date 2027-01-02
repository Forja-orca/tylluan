/**
 * Capa de memoria de las raíces: una constelación propia, separada de las raíces de energía
 * (prototipo aprobado el 20-dic). Funciones puras: se prueban sin canvas.
 */
import { azar, direccionesEsfera, type Vec3 } from './modelo';

export interface Recuerdo {
  id: string;
  tipo: string;
  texto: string;
  /** Quién lo dejó y cuándo: la memoria es de todo el equipo, también de quien ya no está. */
  autor?: string;
  fecha?: string;
}

export interface Estrella extends Recuerdo {
  p: Vec3;
  color: string;
  fase: number;
}

export interface Busqueda {
  node_id: string;
  agent_id: string;
  at: number;
}

const RADIO_CUMULO = 300;
const DISPERSION = 62;
export interface Familia { nombre: string; color: string; tipos: string[] }

/** Con un grupo por cada tipo la memoria parecía polvo: se juntan en pocas familias. */
export const FAMILIAS: Familia[] = [
  { nombre: 'Lecciones', color: '251,191,36', tipos: ['lesson', 'reglas_operativas', 'incident', 'incidente', 'experience', 'resolution'] },
  { nombre: 'Conversaciones', color: '56,189,248', tipos: ['coloquio_memory', 'coloquio_digest', 'session_digest'] },
  { nombre: 'Resúmenes', color: '192,132,252', tipos: ['summary', 'synthesis', 'consolidated_summary', 'task_synthesis'] },
  { nombre: 'Agentes', color: '163,230,53', tipos: ['agent_memory', 'agent_summary', 'agent_identity', 'agent_skill', 'memory', 'project_skill'] },
  { nombre: 'Saber', color: '45,212,191', tipos: ['document', 'web_research', 'concept', 'entity', 'artifact', 'code_entity', 'image'] },
  { nombre: 'Vivido', color: '251,146,60', tipos: ['episode', 'episodic', 'task'] },
  { nombre: 'Identidad', color: '244,114,182', tipos: ['identity'] },
];
const OTRA: Familia = { nombre: 'Otros', color: '203,213,225', tipos: [] };

export const familiaDe = (tipo: string): Familia => FAMILIAS.find((f) => f.tipos.includes(tipo)) ?? OTRA;

function semillaDe(texto: string): number {
  let h = 7;
  for (let i = 0; i < texto.length; i++) h = (h * 31 + texto.charCodeAt(i)) % 2147483647;
  return h;
}

/** Autor guardado en los metadatos; vacío si no consta. */
export function autorDe(metadata: unknown): string {
  try {
    let m: unknown = metadata;
    for (let i = 0; i < 2 && typeof m === 'string'; i++) m = JSON.parse(m);
    const campos = (m ?? {}) as Record<string, unknown>;
    const autor = campos.agent_id ?? campos.author_id ?? campos.agent;
    return typeof autor === 'string' ? autor.slice(0, 60) : '';
  } catch {
    return '';
  }
}

export function fechaDe(creado: unknown): string {
  // La base guarda UTC sin decir la zona.
  const dado = typeof creado === 'string' && /^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(creado) ? `${creado.replace(' ', 'T')}Z` : creado;
  const d = new Date(typeof dado === 'string' || typeof dado === 'number' ? dado : NaN);
  return Number.isNaN(d.getTime()) ? '' : d.toLocaleDateString('es-ES', { day: 'numeric', month: 'short', year: 'numeric' });
}

/** Cada familia forma su cúmulo; el sitio de cada recuerdo sale de su id y no salta entre refrescos. */
export function constelacion(recuerdos: Recuerdo[]): Estrella[] {
  const nombres = [...FAMILIAS, OTRA].map((f) => f.nombre);
  // Un sitio fijo por familia: que aparezca o falte una no mueve las demás.
  const centros = direccionesEsfera(nombres.length);
  const cuantos = new Map<string, number>();
  for (const r of recuerdos) {
    const n = familiaDe(r.tipo).nombre;
    cuantos.set(n, (cuantos.get(n) ?? 0) + 1);
  }
  return recuerdos.map((r) => {
    const familia = familiaDe(r.tipo);
    // Una familia numerosa ocupa más sitio para que no se apelmace.
    const ancho = DISPERSION * Math.max(1, Math.cbrt((cuantos.get(familia.nombre) ?? 1) / 16));
    const c = centros[Math.max(0, nombres.indexOf(familia.nombre))];
    const az = azar(semillaDe(r.id));
    az();
    const g = () => (az() + az() + az() - 1.5) * ancho;
    const p: Vec3 = [c[0] * RADIO_CUMULO + g(), c[1] * RADIO_CUMULO * 0.5 + g() * 0.7, c[2] * RADIO_CUMULO + g()];
    return { ...r, p, color: familia.color, fase: az() * Math.PI * 2 };
  });
}

/** De cada recuerdo solo se dibujan sus relaciones más fuertes: el grafo real es casi completo. */
export function podar<E extends { a: number; b: number; peso: number }>(enlaces: E[], porNodo = 3): E[] {
  const grado = new Map<number, number>();
  return [...enlaces].sort((x, y) => y.peso - x.peso).filter((e) => {
    const ga = grado.get(e.a) ?? 0, gb = grado.get(e.b) ?? 0;
    if (ga >= porNodo || gb >= porNodo) return false;
    grado.set(e.a, ga + 1);
    grado.set(e.b, gb + 1);
    return true;
  });
}

/** Camino por las relaciones reales hasta `destino`; si está suelto, va solo. */
export function rutaHasta(enlaces: Array<{ a: number; b: number }>, destino: number, maxSaltos = 5): number[] {
  const ady = new Map<number, number[]>();
  for (const { a, b } of enlaces) {
    ady.set(a, [...(ady.get(a) ?? []), b]);
    ady.set(b, [...(ady.get(b) ?? []), a]);
  }
  const previo = new Map<number, number>([[destino, -1]]);
  const cola = [destino];
  let lejano = destino;
  const salto = new Map<number, number>([[destino, 0]]);
  while (cola.length) {
    const x = cola.shift() as number;
    lejano = x;
    if ((salto.get(x) ?? 0) >= maxSaltos) continue;
    for (const y of ady.get(x) ?? []) {
      if (previo.has(y)) continue;
      previo.set(y, x);
      salto.set(y, (salto.get(x) ?? 0) + 1);
      cola.push(y);
    }
  }
  const ruta: number[] = [];
  for (let x = lejano; x !== -1; x = previo.get(x) ?? -1) ruta.push(x);
  return ruta;
}

/** Búsquedas aún no dibujadas, de la más antigua a la más nueva. */
export function novedades(busquedas: Busqueda[], vistas: Set<string>): Busqueda[] {
  return busquedas
    .filter((b) => !vistas.has(`${b.node_id}|${b.agent_id}|${b.at}`))
    .sort((x, y) => x.at - y.at);
}

export const claveDe = (b: Busqueda): string => `${b.node_id}|${b.agent_id}|${b.at}`;
