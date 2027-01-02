import { COLOR_SECCION, ramas } from './secciones';

/** Raíz tenue del color de la pestaña, detrás de su contenido. Estática salvo un latido: no gasta CPU. */
export function FondoRaiz({ tab }: { tab: string }) {
  const color = COLOR_SECCION[tab] ?? COLOR_SECCION.overview;
  return (
    <div aria-hidden="true" className="pointer-events-none absolute inset-0 overflow-hidden">
      <div
        className="absolute -right-40 -bottom-40 w-[620px] h-[620px] rounded-full motion-safe:animate-pulse [animation-duration:7s]"
        style={{ background: `radial-gradient(closest-side, rgba(${color},.13), transparent)` }}
      />
      <svg viewBox="0 0 400 400" className="absolute right-0 bottom-0 w-[min(520px,70%)] h-auto opacity-30" fill="none" stroke={`rgb(${color})`}>
        <path d="M400 400 Q 300 300 170 230" strokeWidth="2.5" />
        {ramas(tab, 16).map((r, i) => {
          const x = 400 - 230 * r.desde;
          const y = 400 - 170 * r.desde;
          const a = Math.PI * 1.2 + r.giro;
          const fx = x + Math.cos(a) * 110 * r.largo;
          const fy = y + Math.sin(a) * 110 * r.largo;
          return (
            <g key={i}>
              <path d={`M${x} ${y} Q ${(x + fx) / 2 + r.curva * 60} ${(y + fy) / 2 - r.curva * 60} ${fx} ${fy}`} strokeWidth="1" />
              <circle cx={fx} cy={fy} r="2" fill={`rgb(${color})`} stroke="none" />
            </g>
          );
        })}
      </svg>
    </div>
  );
}
