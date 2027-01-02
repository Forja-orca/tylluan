import { useEffect, useMemo, useRef, useState } from 'react';
import type { NexusBridge } from '../../../lib/nexus-bridge';
import {
  construirRaices, fraccionesVisibles, metricasARaices, RADIO_MUNDO,
  type DefRaiz, type Metricas, type Rama, type Vec3,
} from './modelo';
import { autorDe, claveDe, constelacion, familiaDe, FAMILIAS, fechaDe, novedades, podar, rutaHasta, type Busqueda, type Estrella } from './memoria';

/**
 * Raíces vivas de Tylluan: una semilla central de la que crecen en esfera las raíces de energía (una por
 * recurso, cian como la raíz de Senedd) que se alargan o se retraen con el uso real de cada momento. Los
 * recuerdos de Silva son otra capa, una constelación propia unida por las relaciones reales del grafo, y
 * cada vez que un agente recupera uno se le ve viajar hasta él. Cada capa tiene su interruptor.
 * Canvas 2D con proyección 3D propia: sin dependencias nuevas.
 */

interface Props {
  bridge: NexusBridge;
  /** Recuerdo a resaltar (elegido en la lista). Si no está entre los dibujados, no se resalta nada. */
  resaltado?: string | null;
  onSelectNode?: (id: string) => void;
}

const REFRESCO_METRICAS_MS = 10000; // el límite de 300 peticiones/min lo comparte con los agentes locales
const REFRESCO_GRAFO_MS = 30000;
const MAX_NODOS = 120;
const REFRESCO_BUSQUEDAS_MS = 6000;
const DURACION_VIAJE_S = 3;
// Tiempo de asentamiento de los niveles (s): el crecimiento depende del reloj, no del numero de cuadros.
const TAU_NIVELES = 1.1;
const FOCAL = 900;
const GIRO_AUTO = 0.07; // rad/s
const COLOR_HALO = '63,244,255';
const COLOR_NUCLEO = '168,251,255';
const COLOR_CILIO = '226,184,110';
const COLOR_NODO = '240,250,255';

/** La ruta va por ids: la lista de recuerdos cambia con cada refresco. */
interface Viaje { ruta: string[]; u: number; agente: string }

interface Enlace { a: number; b: number; peso: number }

function rotar(p: Vec3, yaw: number, pitch: number): Vec3 {
  const cy = Math.cos(yaw), sy = Math.sin(yaw), cp = Math.cos(pitch), sp = Math.sin(pitch);
  const x = p[0] * cy - p[2] * sy;
  const z = p[0] * sy + p[2] * cy;
  return [x, p[1] * cp - z * sp, p[1] * sp + z * cp];
}

async function leer(bridge: NexusBridge, ruta: string, signal: AbortSignal): Promise<unknown> {
  try {
    return await bridge.fetchRaw(ruta, { signal });
  } catch {
    return null;
  }
}

export function RaicesTylluan3D({ bridge, resaltado = null, onSelectNode }: Props) {
  const lienzo = useRef<HTMLCanvasElement | null>(null);
  const [raices, setRaices] = useState<DefRaiz[]>(() => metricasARaices({}));
  const [conDatos, setConDatos] = useState<boolean | null>(null);
  const [grafo, setGrafo] = useState<{ nodos: Array<{ id: string; etiqueta: string; tipo: string; autor?: string; fecha?: string }>; enlaces: Array<{ source: string; target: string; weight?: number }> }>({ nodos: [], enlaces: [] });
  const [tip, setTip] = useState<{ x: number; y: number; texto: string; id: string } | null>(null);
  const [capas, setCapas] = useState({ energia: true, memoria: true });
  const [abierto, setAbierto] = useState<string | null>(null);
  const [traidos, setTraidos] = useState<Array<{ id: string; etiqueta: string; tipo: string; autor?: string; fecha?: string }>>([]);
  const [ultima, setUltima] = useState<Busqueda | null>(null);

  // Forma estable: solo cambia si cambia el conjunto de raíces o de guilds activos, no en cada refresco.
  const firma = raices.map((r) => r.id + ':' + (r.hijos ?? []).map((h) => h.id).join(',')).join('|');
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const ramas: Rama[] = useMemo(() => construirRaices(raices), [firma]);
  const nodos: Estrella[] = useMemo(() => {
    const dibujados = new Set(grafo.nodos.map((n) => n.id));
    const extra = traidos.filter((n) => !dibujados.has(n.id));
    return constelacion([...grafo.nodos, ...extra].map((n) => ({ id: n.id, tipo: n.tipo, texto: n.etiqueta, autor: n.autor, fecha: n.fecha })));
  }, [grafo.nodos, traidos]);
  const todos: Enlace[] = useMemo(() => {
    const idx = new Map(nodos.map((n, i) => [n.id, i]));
    return grafo.enlaces.flatMap((l) => {
      const a = idx.get(l.source), b = idx.get(l.target);
      return a === undefined || b === undefined || a === b ? [] : [{ a, b, peso: Math.max(0.05, Math.min(1, l.weight ?? 0.3)) }];
    });
  }, [grafo.enlaces, nodos]);
  const enlaces = useMemo(() => podar(todos), [todos]);

  // Datos del kernel: métricas cada 10 s y grafo cada 30 s, en pausa con la pestaña oculta.
  useEffect(() => {
    const ctl = new AbortController();
    const metricas = async () => {
      if (document.hidden) return;
      const [status, golden, utilization, interoception] = await Promise.all([
        leer(bridge, '/api/v1/system/status', ctl.signal),
        leer(bridge, '/api/v1/health/golden-signals', ctl.signal),
        leer(bridge, '/api/v1/guilds/utilization', ctl.signal),
        leer(bridge, '/api/v1/interoception', ctl.signal),
      ]);
      if (ctl.signal.aborted) return;
      setConDatos(Boolean(status || golden || utilization));
      setRaices(metricasARaices({ status, golden, utilization, interoception } as Metricas));
    };
    const deGrafo = async () => {
      if (document.hidden) return;
      const g = (await leer(bridge, `/api/v1/silva/graph?limit=${MAX_NODOS}&mix=true`, ctl.signal)) as
        | { nodes?: Array<Record<string, unknown>>; links?: Array<{ source: string; target: string; weight?: number }> } | null;
      if (ctl.signal.aborted || !g) return;
      setGrafo({
        nodos: (g.nodes ?? []).slice(0, MAX_NODOS).map((n) => ({
          id: String(n.id ?? ''),
          etiqueta: String(n.label ?? n.content ?? n.id ?? '').slice(0, 400),
          tipo: String(n.type ?? n.node_type ?? ''),
          autor: autorDe(n.metadata),
          fecha: fechaDe(n.created_at),
        })).filter((n) => n.id),
        enlaces: Array.isArray(g.links) ? g.links : [],
      });
    };
    void metricas();
    void deGrafo();
    const t1 = setInterval(() => void metricas(), REFRESCO_METRICAS_MS);
    const t2 = setInterval(() => void deGrafo(), REFRESCO_GRAFO_MS);
    // Abierta en segundo plano no pide nada: al volver se ve todo sin esperar al siguiente turno.
    const alVolver = () => { void metricas(); void deGrafo(); };
    document.addEventListener('visibilitychange', alVolver);
    return () => { ctl.abort(); clearInterval(t1); clearInterval(t2); document.removeEventListener('visibilitychange', alVolver); };
  }, [bridge]);

  // Qué acaban de recuperar los agentes: cada búsqueda nueva es un viaje hacia su recuerdo.
  const pendientes = useRef<Busqueda[]>([]);
  useEffect(() => {
    const ctl = new AbortController();
    const vistas = new Set<string>();
    const mirar = async () => {
      if (document.hidden) return;
      const r = (await leer(bridge, '/api/v1/silva/graph?recalls=true', ctl.signal)) as
        | { recalls?: Busqueda[]; nodes?: Array<Record<string, unknown>> } | null;
      if (ctl.signal.aborted || !r?.recalls?.length) return;
      const nuevas = novedades(r.recalls, vistas);
      if (!nuevas.length) return;
      nuevas.forEach((b) => vistas.add(claveDe(b)));
      setTraidos((antes) => {
        const tiene = new Set(antes.map((n) => n.id));
        const mas = (r.nodes ?? [])
          .map((n) => ({
            id: String(n.id ?? ''), etiqueta: String(n.content ?? n.id ?? ''), tipo: String(n.type ?? ''),
            autor: autorDe(n.metadata), fecha: fechaDe(n.created_at),
          }))
          .filter((n) => n.id && !tiene.has(n.id));
        return mas.length ? [...antes, ...mas].slice(-40) : antes;
      });
      // Lo anterior a este último minuto es historia: no se anima como si pasara ahora.
      const vivas = nuevas.filter((b) => b.at * 1000 > Date.now() - 60_000);
      pendientes.current = [...pendientes.current, ...vivas].slice(-12);
      setUltima(nuevas[nuevas.length - 1]);
    };
    void mirar();
    const t = setInterval(() => void mirar(), REFRESCO_BUSQUEDAS_MS);
    return () => { ctl.abort(); clearInterval(t); };
  }, [bridge]);

  // Estado de animación fuera de React: los niveles se acercan suavemente al objetivo.
  const vivo = useRef({ niveles: {} as Record<string, number>, yaw: 0.6, pitch: -0.25, zoom: 1, arrastre: null as null | { x: number; y: number }, proy: [] as Array<[number, number, number]>, viajes: [] as Viaje[], t0: undefined as number | undefined });
  const objetivos = useMemo(() => {
    const o: Record<string, number> = {};
    for (const r of raices) {
      o[r.id] = r.nivel;
      for (const h of r.hijos ?? []) o[h.id] = h.nivel;
    }
    return o;
  }, [raices]);
  const objetivosRef = useRef(objetivos);
  const resaltadoRef = useRef(resaltado);
  resaltadoRef.current = resaltado;
  objetivosRef.current = objetivos;
  const capasRef = useRef(capas);
  capasRef.current = capas;
  const abiertoRef = useRef(abierto);
  abiertoRef.current = abierto;

  useEffect(() => {
    const canvas = lienzo.current;
    let ctx: CanvasRenderingContext2D | null = null;
    try { ctx = canvas?.getContext('2d') ?? null; } catch { ctx = null; }
    if (!canvas || !ctx) return;
    const quieto = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    const v = vivo.current;
    const troncos = ramas.filter((r) => r.padre < 0).map((r) => r.clave);
    const savia: Array<{ rama: number; u: number; vel: number; tam: number }> = [];
    let raf = 0, ultimo = 0;
    const idx = new Map(nodos.map((n, i) => [n.id, i]));
    const t0 = (v.t0 ??= performance.now());

    const ajustar = () => {
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const { width, height } = canvas.getBoundingClientRect();
      canvas.width = Math.max(1, Math.round(width * dpr));
      canvas.height = Math.max(1, Math.round(height * dpr));
      ctx!.setTransform(dpr, 0, 0, dpr, 0, 0);
    };
    ajustar();
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(ajustar) : null;
    ro?.observe(canvas);

    const cuadro = (ahora: number) => {
      raf = requestAnimationFrame(cuadro);
      if (document.hidden) { ultimo = 0; return; }
      // Un cuadro por refresco de pantalla: un tope de 30 fps con comparacion estricta saltaba cuadros de 16 ms y
      // dejaba pasos irregulares de 33 y 50 ms (el movimiento a tirones).
      const dt = Math.min(0.1, (ahora - (ultimo || ahora)) / 1000);
      ultimo = ahora;
      const t = (ahora - t0) / 1000;
      const W = canvas.clientWidth, H = canvas.clientHeight;
      const c = ctx!;

      // Niveles: crecen y decrecen suave (sin transición si el sistema pide menos movimiento).
      const paso = 1 - Math.exp(-dt / TAU_NIVELES);
      for (const [k, obj] of Object.entries(objetivosRef.current)) {
        const act = v.niveles[k] ?? 0.02;
        v.niveles[k] = quieto ? obj : act + (obj - act) * paso;
      }
      const f = fraccionesVisibles(ramas, v.niveles);
      const carga = troncos.length ? troncos.reduce((s, k) => s + (v.niveles[k] ?? 0), 0) / troncos.length : 0;
      if (!quieto && !v.arrastre) v.yaw += GIRO_AUTO * dt;

      const escala = (Math.min(W, H) / (RADIO_MUNDO * 1.9)) * v.zoom;
      const proyectar = (p: Vec3): [number, number, number] => {
        const r = rotar(p, v.yaw, v.pitch);
        const k = FOCAL / (FOCAL + r[2]);
        return [W / 2 + r[0] * k * escala, H / 2 + r[1] * k * escala, k];
      };

      // Fondo: noche profunda con un leve resplandor en la semilla.
      const fondo = c.createRadialGradient(W / 2, H / 2, 0, W / 2, H / 2, Math.max(W, H) * 0.7);
      fondo.addColorStop(0, '#06202a');
      fondo.addColorStop(1, '#010509');
      c.globalCompositeOperation = 'source-over';
      c.fillStyle = fondo;
      c.fillRect(0, 0, W, H);

      const respira = 0.78 + 0.22 * Math.sin(t * (0.9 + carga * 2.5));
      const vaiven = quieto ? 0 : 1.5 + carga * 6;
      const vivas: Array<{ i: number; pts: Array<[number, number, number]>; z: number }> = [];
      ramas.forEach((r, i) => {
        if (f[i] <= 0.002) return;
        const n = r.pts.length - 1, largo = Math.max(1, n * f[i]);
        const hasta = Math.min(n, Math.ceil(largo));
        const pts: Array<[number, number, number]> = [];
        let z = 0;
        for (let j = 0; j <= hasta; j++) {
          // La punta no salta de vertice en vertice: el ultimo tramo se recorta a la fraccion exacta.
          const a = Math.min(j, largo), j0 = Math.floor(a), fr = a - j0, j1 = Math.min(n, j0 + 1);
          const s = a / n, osc = Math.sin(t * (0.7 + carga) + r.fase + a * 0.35) * vaiven * (r.prof + 1) * s * s;
          const p0 = r.pts[j0], p1 = r.pts[j1];
          const p: Vec3 = [p0[0] + (p1[0] - p0[0]) * fr, p0[1] + (p1[1] - p0[1]) * fr, p0[2] + (p1[2] - p0[2]) * fr];
          const q = proyectar([p[0] + r.perp[0] * osc, p[1] + r.perp[1] * osc, p[2] + r.perp[2] * osc]);
          pts.push(q);
          z += q[2];
        }
        vivas.push({ i, pts, z: z / pts.length });
      });
      vivas.sort((a, b) => a.z - b.z); // lo lejano primero
      if (!capasRef.current.energia) vivas.length = 0;

      // Raíces de energía: halo ancho y núcleo, suma de luz.
      c.globalCompositeOperation = 'lighter';
      c.lineCap = 'round';
      c.lineJoin = 'round';
      for (const { i, pts, z } of vivas) {
        const r = ramas[i];
        const prof = Math.max(0.25, Math.min(1.3, (z - 0.7) * 2));
        const gr = r.grosor * (0.35 + 0.65 * Math.min(1, (v.niveles[r.clave] ?? 0) * 1.6)) * z * escala * 0.9;
        c.beginPath();
        c.moveTo(pts[0][0], pts[0][1]);
        for (let j = 1; j < pts.length; j++) c.lineTo(pts[j][0], pts[j][1]);
        c.strokeStyle = `rgba(${COLOR_HALO},${(0.11 * respira * prof).toFixed(3)})`;
        c.lineWidth = gr * 3.2 + 2;
        c.stroke();
        c.strokeStyle = `rgba(${COLOR_NUCLEO},${((0.45 + 0.4 * respira) * prof).toFixed(3)})`;
        c.lineWidth = Math.max(0.5, gr);
        c.stroke();
      }

      // Savia de luz: chispas que salen de la semilla y corren hacia las puntas; más cuanta más carga.
      if (!quieto) {
        const quiero = Math.min(70, Math.round(carga * 60) + 4);
        while (savia.length < quiero && vivas.length) {
          const elegida = vivas[Math.floor(Math.random() * vivas.length)];
          savia.push({ rama: elegida.i, u: 0, vel: 0.25 + Math.random() * 0.3 + carga * 0.4, tam: 0.8 + Math.random() * 1.2 });
        }
        const porRama = new Map(vivas.map((x) => [x.i, x.pts]));
        for (let s = savia.length - 1; s >= 0; s--) {
          const ch = savia[s];
          ch.u += ch.vel * dt;
          const pts = porRama.get(ch.rama);
          if (!pts || ch.u >= 1 || savia.length > quiero + 8) { savia.splice(s, 1); continue; }
          const pos = Math.min(pts.length - 1, ch.u * (pts.length - 1)), k0 = Math.floor(pos), k1 = Math.min(pts.length - 1, k0 + 1), kf = pos - k0;
          const p: [number, number, number] = [pts[k0][0] + (pts[k1][0] - pts[k0][0]) * kf, pts[k0][1] + (pts[k1][1] - pts[k0][1]) * kf, pts[k0][2] + (pts[k1][2] - pts[k0][2]) * kf];
          c.fillStyle = `rgba(232,254,255,${Math.sin(ch.u * Math.PI).toFixed(2)})`;
          c.beginPath();
          c.arc(p[0], p[1], ch.tam * p[2], 0, Math.PI * 2);
          c.fill();
        }
      }

      // Semilla central.
      const centro = proyectar([0, 0, 0]);
      const brillo = c.createRadialGradient(centro[0], centro[1], 0, centro[0], centro[1], 26 * escala * (0.8 + carga));
      brillo.addColorStop(0, `rgba(${COLOR_NUCLEO},${(0.55 * respira).toFixed(2)})`);
      brillo.addColorStop(1, 'rgba(0,0,0,0)');
      if (capasRef.current.energia) {
        c.fillStyle = brillo;
        c.beginPath();
        c.arc(centro[0], centro[1], 26 * escala * (0.8 + carga), 0, Math.PI * 2);
        c.fill();
      }

      // Memoria: constelación propia, gira al revés y más despacio para dar profundidad.
      if (!capasRef.current.memoria) { v.proy = []; v.viajes = []; pendientes.current = []; return; }
      const yawB = -v.yaw * 0.55 + 1.2;
      const proy: Array<[number, number, number]> = nodos.map((n) => {
        const flota = quieto ? 0 : 4;
        const r = rotar([
          n.p[0] + Math.sin(t * 0.4 + n.fase) * flota,
          n.p[1] + Math.cos(t * 0.33 + n.fase) * flota,
          n.p[2] + Math.sin(t * 0.27 + n.fase * 2) * flota,
        ], yawB, v.pitch * 0.9);
        const k = FOCAL / (FOCAL + r[2]);
        return [W / 2 + r[0] * k * escala, H / 2 + r[1] * k * escala, k];
      });
      v.proy = proy;
      // Sin suma de luz: con muchos recuerdos juntos se quemaba en blanco.
      c.globalCompositeOperation = 'source-over';

      // Relaciones reales entre recuerdos, finas y ámbar.
      c.lineWidth = 0.8;
      for (const e of enlaces) {
        const a = proy[e.a], b = proy[e.b];
        if (!a || !b) continue;
        c.strokeStyle = `rgba(${COLOR_CILIO},${((0.08 + 0.34 * e.peso) * Math.min(1, (a[2] + b[2]) / 2)).toFixed(3)})`;
        c.beginPath();
        c.moveTo(a[0], a[1]);
        c.quadraticCurveTo((a[0] + b[0]) / 2, (a[1] + b[1]) / 2 - 10 * Math.sin(t + e.a), b[0], b[1]);
        c.stroke();
      }
      proy.forEach((p, i) => {
        const n = nodos[i];
        const marcado = n.id === resaltadoRef.current || n.id === abiertoRef.current;
        const rad = (marcado ? 3.5 : 1.7) * p[2] * Math.max(0.8, escala);
        const halo = c.createRadialGradient(p[0], p[1], 0, p[0], p[1], rad * 6);
        halo.addColorStop(0, `rgba(${n.color},${(0.55 * respira).toFixed(2)})`);
        halo.addColorStop(1, 'rgba(0,0,0,0)');
        c.fillStyle = halo;
        c.beginPath();
        c.arc(p[0], p[1], rad * 6, 0, Math.PI * 2);
        c.fill();
        c.fillStyle = `rgba(${COLOR_NODO},${Math.min(1, 0.35 + 0.6 * p[2]).toFixed(2)})`;
        c.beginPath();
        c.arc(p[0], p[1], rad, 0, Math.PI * 2);
        c.fill();
        if (marcado) {
          c.strokeStyle = `rgba(${n.color},0.9)`;
          c.lineWidth = 1.5;
          c.beginPath();
          c.arc(p[0], p[1], rad + 6 + 2 * respira, 0, Math.PI * 2);
          c.stroke();
        }
      });

      // Agentes buscando: viajan por las relaciones hasta el recuerdo que han recuperado.
      pendientes.current = pendientes.current.filter((b) => {
        const destino = idx.get(b.node_id);
        if (destino === undefined) return true;
        if (quieto) return false;
        v.viajes.push({ ruta: rutaHasta(enlaces, destino).map((i) => nodos[i].id), u: -0.15 * v.viajes.length, agente: b.agent_id });
        return false;
      });
      for (let s = v.viajes.length - 1; s >= 0; s--) {
        const viaje = v.viajes[s];
        viaje.u += dt / DURACION_VIAJE_S;
        if (viaje.u >= 1.4) { v.viajes.splice(s, 1); continue; }
        if (viaje.u < 0) continue;
        const n = viaje.ruta.length - 1;
        const pos = Math.min(1, viaje.u) * n, k = Math.floor(pos), fr = pos - k;
        const a = proy[idx.get(viaje.ruta[k]) ?? -1], b = proy[idx.get(viaje.ruta[Math.min(n, k + 1)]) ?? -1];
        if (!a || !b) continue;
        // Un recuerdo suelto: el agente llega desde el centro.
        const de = n === 0 ? [W / 2, H / 2] : a;
        const avance = n === 0 ? Math.min(1, viaje.u) : fr;
        const x = de[0] + (b[0] - de[0]) * avance, y = de[1] + (b[1] - de[1]) * avance;
        const luz = c.createRadialGradient(x, y, 0, x, y, 16);
        luz.addColorStop(0, 'rgba(255,255,255,0.95)');
        luz.addColorStop(0.3, 'rgba(120,230,255,0.5)');
        luz.addColorStop(1, 'rgba(0,0,0,0)');
        c.fillStyle = luz;
        c.beginPath();
        c.arc(x, y, 16, 0, Math.PI * 2);
        c.fill();
        c.fillStyle = 'rgba(232,254,255,0.95)';
        c.font = '11px sans-serif';
        c.fillText(viaje.agente, x + 10, y - 8);
      }
    };
    raf = requestAnimationFrame(cuadro);
    return () => { cancelAnimationFrame(raf); ro?.disconnect(); };
  }, [ramas, nodos, enlaces]);

  // Interacción: arrastrar gira, la rueda acerca, pasar por encima de un recuerdo lo muestra.
  const bajoElPuntero = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const caja = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - caja.left, y = e.clientY - caja.top;
    let mejor = -1, dmin = 12 * 12;
    vivo.current.proy.forEach((p, i) => {
      const d = (p[0] - x) ** 2 + (p[1] - y) ** 2;
      if (d < dmin) { dmin = d; mejor = i; }
    });
    return { x, y, n: mejor >= 0 ? nodos[mejor] : undefined };
  };
  const alMover = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const v = vivo.current;
    if (v.arrastre) {
      v.yaw += (e.clientX - v.arrastre.x) * 0.006;
      v.pitch = Math.max(-1.3, Math.min(1.3, v.pitch + (e.clientY - v.arrastre.y) * 0.006));
      v.arrastre = { x: e.clientX, y: e.clientY };
      return;
    }
    const { x, y, n } = bajoElPuntero(e);
    setTip(n ? { x, y, id: n.id, texto: (n.texto || n.id).slice(0, 90) } : null);
  };
  const alPulsar = (e: React.PointerEvent<HTMLCanvasElement>) => {
    // Se calcula aquí: en pantalla táctil no hay movimiento previo.
    const { n } = bajoElPuntero(e);
    if (n) {
      setAbierto(n.id);
      onSelectNode?.(n.id);
    }
    vivo.current.arrastre = { x: e.clientX, y: e.clientY };
    e.currentTarget.setPointerCapture?.(e.pointerId);
  };

  const elegido = abierto ? nodos.findIndex((n) => n.id === abierto) : -1;
  const ficha = elegido >= 0 ? nodos[elegido] : null;
  const resumen = raices.map((r) => `${r.nombre} ${r.valor}`).join('; ');
  return (
    <section
      aria-label="Raíces vivas de Tylluan: uso de recursos en tiempo real"
      className="relative flex-1 min-h-[420px] rounded-lg border border-border overflow-hidden bg-[#010509]"
    >
      <canvas
        ref={lienzo}
        aria-hidden="true"
        data-testid="raices-lienzo"
        className="absolute inset-0 w-full h-full cursor-grab active:cursor-grabbing touch-none"
        onPointerMove={alMover}
        onPointerDown={alPulsar}
        onPointerUp={() => { vivo.current.arrastre = null; }}
        onPointerLeave={() => { vivo.current.arrastre = null; setTip(null); }}
        onWheel={(e) => { vivo.current.zoom = Math.max(0.6, Math.min(2.4, vivo.current.zoom * (e.deltaY > 0 ? 0.92 : 1.08))); }}
      />
      <fieldset className="absolute top-3 right-3 flex gap-3 rounded bg-black/50 px-2 py-1 text-[11px] text-cyan-50/90">
        <legend className="sr-only">Capas</legend>
        {([['energia', 'Energía'], ['memoria', 'Memoria']] as const).map(([k, nombre]) => (
          <label key={k} className="flex items-center gap-1 cursor-pointer">
            <input type="checkbox" checked={capas[k]} onChange={(e) => setCapas((c) => ({ ...c, [k]: e.target.checked }))} />
            {nombre}
          </label>
        ))}
      </fieldset>
      {capas.memoria && nodos.length ? (
        <ul aria-label="Familias de recuerdos" className="absolute bottom-3 left-3 flex flex-wrap gap-x-3 gap-y-1 max-w-[60%] text-[11px] text-[#fffbeb] pointer-events-none">
          {FAMILIAS.filter((f) => nodos.some((n) => familiaDe(n.tipo) === f)).map((f) => (
            <li key={f.nombre} className="flex items-center gap-1">
              <span aria-hidden="true" className="inline-block w-2 h-2 rounded-full" style={{ background: `rgb(${f.color})` }} />
              {f.nombre}
            </li>
          ))}
        </ul>
      ) : null}
      {ficha && capas.memoria ? (
        <aside aria-label="Recuerdo" className="absolute top-12 right-3 w-72 max-h-[60%] overflow-auto rounded border border-amber-300/30 bg-black/85 p-3 text-[12px] text-[#fffbeb]">
          <div className="flex items-start justify-between gap-2">
            <strong style={{ color: `rgb(${ficha.color})` }}>{ficha.tipo || 'recuerdo'}</strong>
            <button type="button" className="text-[#fef3c7]/70 hover:text-white" onClick={() => setAbierto(null)} aria-label="Cerrar">×</button>
          </div>
          <p className="mt-1 text-[11px] text-[#fffbeb]">
            {ficha.autor ? `Lo dejó ${ficha.autor}` : 'Autor sin anotar'}{ficha.fecha ? ` · ${ficha.fecha}` : ''}
          </p>
          <p className="break-all text-[10px] text-[#fef3c7]/50">{ficha.id}</p>
          <p className="mt-2 whitespace-pre-wrap break-words">{ficha.texto}</p>
          <p className="mt-2 text-[11px] text-[#fef3c7]/70">
            {enlaces.filter((e) => e.a === elegido || e.b === elegido).length} relaciones a la vista
          </p>
        </aside>
      ) : null}
      {ultima && capas.memoria ? (
        <p aria-live="polite" className="absolute bottom-9 right-3 text-[11px] text-[#cffafe]/80 pointer-events-none">
          Última búsqueda: {ultima.agent_id} · {new Date(ultima.at * 1000).toLocaleTimeString('es-ES', { hour: '2-digit', minute: '2-digit' })}
        </p>
      ) : null}
      <ul className="absolute top-3 left-3 space-y-1 text-[11px] text-cyan-50/90 pointer-events-none" aria-label="Recursos">
        {raices.map((r) => (
          <li key={r.id} className="flex items-center gap-2">
            <span className="w-16 font-semibold">{r.nombre}</span>
            <span className="w-20 h-1 rounded-full bg-white/10 overflow-hidden" aria-hidden="true">
              <span className="block h-full bg-[#3ff4ff]" style={{ width: `${Math.round(r.nivel * 100)}%` }} />
            </span>
            <span className="text-[#cffafe]/70">{r.valor}</span>
          </li>
        ))}
      </ul>
      <p className="absolute bottom-3 right-3 text-[11px] text-[#fef3c7]/70 pointer-events-none">
        <span className="inline-block w-4 h-px align-middle mr-1.5 bg-amber-300/70" aria-hidden="true" />
        {nodos.length} recuerdos · {enlaces.length < todos.length ? `${enlaces.length} de ${todos.length}` : enlaces.length} relaciones
        {conDatos === false ? ' · sin datos del kernel' : ''}
      </p>
      <p className="sr-only">{resumen}</p>
      {tip ? (
        <div
          role="tooltip"
          className="absolute max-w-xs px-2 py-1 rounded bg-black/80 border border-amber-300/30 text-[11px] text-[#fffbeb] pointer-events-none"
          style={{ left: tip.x + 12, top: tip.y + 12 }}
        >
          {tip.texto}
        </div>
      ) : null}
    </section>
  );
}
