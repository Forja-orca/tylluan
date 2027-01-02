import { useEffect, useRef } from 'react';
import { COLOR_SECCION, ramas, sitio, type Seccion } from './secciones';

/**
 * Portada del panel: una semilla central y una raíz viva por sección. El lienzo solo dibuja; lo que se
 * pulsa y se lee son botones de verdad colocados sobre las puntas.
 */

const CUADRO_MS = 33;

interface Props {
  etiqueta: string;
  secciones: Seccion[];
  onOpen: (tab: string) => void;
}

function luz(g: CanvasRenderingContext2D, x: number, y: number, color: string, r: number) {
  const h = g.createRadialGradient(x, y, 0, x, y, r * 5);
  h.addColorStop(0, `rgba(${color},.7)`);
  h.addColorStop(1, `rgba(${color},0)`);
  g.fillStyle = h;
  g.beginPath();
  g.arc(x, y, r * 5, 0, Math.PI * 2);
  g.fill();
  g.fillStyle = `rgb(${color})`;
  g.beginPath();
  g.arc(x, y, r, 0, Math.PI * 2);
  g.fill();
}

/** Curva cuadrática que respira; devuelve la función que da un punto de ella. */
function raiz(
  g: CanvasRenderingContext2D, a: [number, number], b: [number, number], curva: number,
  color: string, ancho: number, alfa: number, t: number,
): (k: number) => [number, number] {
  const onda = Math.sin(t / 1400 + curva * 9) * 3;
  const mx = (a[0] + b[0]) / 2 - (b[1] - a[1]) * curva * 0.5 + onda;
  const my = (a[1] + b[1]) / 2 + (b[0] - a[0]) * curva * 0.5 - onda;
  g.strokeStyle = `rgba(${color},${alfa})`;
  g.lineWidth = ancho;
  g.lineCap = 'round';
  g.beginPath();
  g.moveTo(a[0], a[1]);
  g.quadraticCurveTo(mx, my, b[0], b[1]);
  g.stroke();
  return (k) => [
    (1 - k) ** 2 * a[0] + 2 * (1 - k) * k * mx + k * k * b[0],
    (1 - k) ** 2 * a[1] + 2 * (1 - k) * k * my + k * k * b[1],
  ];
}

function pintar(g: CanvasRenderingContext2D, w: number, h: number, secciones: Seccion[], t: number) {
  g.clearRect(0, 0, w, h);
  const centro: [number, number] = [w / 2, h / 2];
  const escala = Math.min(w, h);
  secciones.forEach((s, i) => {
    const color = COLOR_SECCION[s.tab] ?? COLOR_SECCION.overview;
    const [fx, fy] = sitio(i, secciones.length);
    const punta: [number, number] = [fx * w, fy * h];
    const en = raiz(g, centro, punta, 0.14, color, 4, 0.85, t);
    const rumbo = Math.atan2(punta[1] - centro[1], punta[0] - centro[0]);
    ramas(s.tab).forEach((r, k) => {
      const origen = en(r.desde);
      const L = escala * 0.16 * r.largo;
      const fin: [number, number] = [origen[0] + Math.cos(rumbo + r.giro) * L, origen[1] + Math.sin(rumbo + r.giro) * L];
      raiz(g, origen, fin, r.curva, color, 1, 0.45, t);
      luz(g, fin[0], fin[1], color, k % 3 === 0 ? 2.2 : 1.2);
    });
    const [sx, sy] = en((t / 3200 + i / secciones.length) % 1);
    luz(g, sx, sy, color, 2);
    const latido = s.aviso ? 6 + Math.sin(t / 260) * 2.5 : 5;
    luz(g, punta[0], punta[1], s.aviso ? '248,113,113' : color, latido);
  });
  luz(g, centro[0], centro[1], COLOR_SECCION.overview, 10);
}

export function Bosque({ etiqueta, secciones, onOpen }: Props) {
  const lienzo = useRef<HTMLCanvasElement | null>(null);
  const vivas = useRef(secciones);
  const repintar = useRef<() => void>(() => {});

  useEffect(() => {
    vivas.current = secciones;
    repintar.current();
  }, [secciones]);

  useEffect(() => {
    const cv = lienzo.current;
    const g = cv?.getContext?.('2d');
    if (!cv || !g) return;
    const calma = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    let cuadro = 0;
    let antes = 0;
    let roto = false;
    let aLaVista = true;
    const vista = typeof IntersectionObserver === 'undefined' ? null : new IntersectionObserver(([e]) => { aLaVista = e.isIntersecting; });
    vista?.observe(cv);
    const dibujar = (t: number) => {
      const { width: w, height: h } = cv.getBoundingClientRect();
      if (!w || !h || !aLaVista) return;
      const d = window.devicePixelRatio || 1;
      if (cv.width !== Math.round(w * d) || cv.height !== Math.round(h * d)) {
        cv.width = Math.round(w * d);
        cv.height = Math.round(h * d);
      }
      try {
        g.setTransform(d, 0, 0, d, 0, 0);
        pintar(g, w, h, vivas.current, t);
      } catch (e) {
        // El dibujo es decorativo: si el lienzo falla, se para; los botones siguen.
        roto = true;
        console.warn('[Bosque] no se puede dibujar', e);
      }
    };
    const bucle = (t: number) => {
      if (t - antes >= CUADRO_MS) {
        antes = t;
        dibujar(t);
      }
      if (!roto) cuadro = requestAnimationFrame(bucle);
    };
    repintar.current = () => { if (calma) dibujar(0); };
    const observador = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => dibujar(antes));
    observador?.observe(cv);
    if (calma) dibujar(0);
    else cuadro = requestAnimationFrame(bucle);
    return () => {
      cancelAnimationFrame(cuadro);
      observador?.disconnect();
      vista?.disconnect();
      repintar.current = () => {};
    };
  }, []);

  return (
    <nav
      aria-label={etiqueta}
      className="relative w-full grid grid-cols-2 gap-2 p-3 sm:block sm:p-0 sm:h-[480px] rounded-2xl border border-cyan-400/20 overflow-hidden"
      style={{ background: 'radial-gradient(120% 90% at 50% 45%, #06202a 0%, #010509 70%)' }}
    >
      <canvas ref={lienzo} aria-hidden="true" className="hidden sm:block absolute inset-0 w-full h-full" />
      {secciones.map((s, i) => {
        const [x, y] = sitio(i, secciones.length);
        return (
          <button
            key={s.tab}
            type="button"
            data-aviso={s.aviso ? 'true' : 'false'}
            onClick={() => onOpen(s.tab)}
            className="sm:absolute sm:-translate-x-1/2 sm:-translate-y-1/2 min-w-0 sm:max-w-[12rem] min-h-11 px-3 py-1.5 rounded-xl border backdrop-blur-sm text-center cursor-pointer focus-visible:ring-2 focus-visible:ring-cyan-300 focus-visible:outline-none hover:brightness-125"
            style={{
              left: `${x * 100}%`,
              top: `${y * 100}%`,
              background: 'rgba(1,5,9,.72)',
              borderColor: `rgba(${s.aviso ? '248,113,113' : COLOR_SECCION[s.tab]},.65)`,
            }}
          >
            <span className="block truncate text-sm font-semibold" style={{ color: `rgb(${COLOR_SECCION[s.tab]})` }}>{s.nombre}</span>
            <span className="block truncate text-[11px]" style={{ color: s.aviso ? '#fca5a5' : '#cbd5e1' }}>{s.detalle}</span>
          </button>
        );
      })}
    </nav>
  );
}
