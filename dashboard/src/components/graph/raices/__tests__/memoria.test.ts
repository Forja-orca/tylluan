import { describe, expect, it } from 'vitest';
import { autorDe, claveDe, constelacion, familiaDe, fechaDe, novedades, podar, rutaHasta } from '../memoria';

describe('constelacion de memoria', () => {
  const recuerdos = [
    { id: 'a', tipo: 'lesson', texto: 'uno' },
    { id: 'b', tipo: 'summary', texto: 'dos' },
  ];

  it('cada recuerdo conserva su sitio entre refrescos', () => {
    expect(constelacion(recuerdos)[0].p).toEqual(constelacion(recuerdos)[0].p);
    expect(constelacion(recuerdos)[0].p).not.toEqual(constelacion(recuerdos)[1].p);
  });

  it('la ruta termina en el recuerdo buscado y sigue las relaciones', () => {
    expect(rutaHasta([{ a: 0, b: 1 }, { a: 1, b: 2 }], 2)).toEqual([0, 1, 2]);
    expect(rutaHasta([], 4)).toEqual([4]);
  });

  it('de un grafo casi completo deja solo las relaciones mas fuertes de cada uno', () => {
    const todas = [];
    for (let a = 0; a < 10; a++) for (let b = a + 1; b < 10; b++) todas.push({ a, b, peso: (a + b) / 20 });
    const pocas = podar(todas, 2);
    const grado = (n: number) => pocas.filter((e) => e.a === n || e.b === n).length;
    expect(Math.max(...Array.from({ length: 10 }, (_, n) => grado(n)))).toBe(2);
    expect(pocas[0]).toEqual({ a: 8, b: 9, peso: 0.85 });
  });

  it('saca el autor de los metadatos, tambien de un agente que ya no esta', () => {
    expect(autorDe('{"agent_id":"hermes"}')).toBe('hermes');
    expect(autorDe(JSON.stringify(JSON.stringify({ author_id: 'dsh' })))).toBe('dsh');
    expect(autorDe('roto')).toBe('');
    expect(fechaDe('no es fecha')).toBe('');
    expect(fechaDe('2026-12-27T10:00:00Z')).toContain('2026');
  });

  it('junta los tipos en familias con el mismo color', () => {
    const [a, b] = constelacion([{ id: 'a', tipo: 'synthesis', texto: '' }, { id: 'b', tipo: 'summary', texto: '' }]);
    expect(a.color).toBe(b.color);
    expect(familiaDe('tipo_nuevo').nombre).toBe('Otros');
  });

  it('una busqueda ya dibujada no se repite', () => {
    const b = { node_id: 'a', agent_id: 'x', at: 2 };
    expect(novedades([b], new Set())).toEqual([b]);
    expect(novedades([b], new Set([claveDe(b)]))).toEqual([]);
  });
});
