import { describe, expect, it } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

// U-I18N-GATE (codex, encargo TL T7281): gate estatico de i18n.
// Recorre dashboard/src/**/*.tsx, extrae los literales t('clave') / t("clave")
// (y plantillas sin interpolacion) y afirma que cada clave existe en es.json
// Y en en.json. Los sitios dinamicos (plantilla con ${}, concatenacion o
// variable) no son extraibles como literal: deben coincidir EXACTAMENTE con
// la allowlist explicita de abajo (fichero + sitio + motivo + n de sitios);
// cualquier sitio dinamico nuevo rompe este test hasta revisarlo.

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const SRC_DIR = path.resolve(TEST_DIR, '..');
const I18N_DIR = path.join(SRC_DIR, 'i18n');

const LITERAL_RE = /\bt\(\s*(['"])([^'"]+)\1\s*[,)]/g;
const TEMPLATE_RE = /\bt\(\s*`([^`]*)`/g;
const CONCAT_RE = /\bt\(\s*(["'][^"']*["'])\s*\+/g;
const VAR_RE = /\bt\(\s*([A-Za-z_][\w.]*)\s*[,)]/g;
const KEY_OK = /^[A-Za-z0-9_.-]+$/;

interface DynSite {
  file: string;
  snippet: string;
  motive: string;
  count: number;
}

const DYNAMIC_ALLOWLIST: DynSite[] = [
  {
    file: 'components/FederationTab.tsx',
    snippet: 't(meshError)',
    motive:
      'variable con el codigo de error de la malla ya resuelto a clave en tiempo de ejecucion; sin literal en el tsx',
    count: 2,
  },
  {
    file: 'components/FederationTab.tsx',
    snippet: 't(fedNodesError)',
    motive:
      'variable con el codigo de error de nodos ya resuelto a clave en tiempo de ejecucion; sin literal en el tsx',
    count: 2,
  },
  {
    file: 'components/runtime/AgentCardsCarousel.tsx',
    snippet: 't(error)',
    motive:
      'variable con la clave/mensaje de error recibido en tiempo de ejecucion; sin literal en el tsx',
    count: 1,
  },
];

function flattenDict(node: unknown, prefix = '', out = new Map<string, unknown>()): Map<string, unknown> {
  if (node !== null && typeof node === 'object' && !Array.isArray(node)) {
    for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
      flattenDict(v, prefix ? `${prefix}.${k}` : k, out);
    }
  } else if (prefix) {
    out.set(prefix, node);
  }
  return out;
}

function listTsxFiles(dir: string, base = dir, out: string[] = []): string[] {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) listTsxFiles(full, base, out);
    else if (entry.isFile() && entry.name.endsWith('.tsx')) out.push(path.relative(base, full).split(path.sep).join('/'));
  }
  return out.sort();
}

const es = flattenDict(JSON.parse(fs.readFileSync(path.join(I18N_DIR, 'es.json'), 'utf8')));
const en = flattenDict(JSON.parse(fs.readFileSync(path.join(I18N_DIR, 'en.json'), 'utf8')));
const tsxFiles = listTsxFiles(SRC_DIR);
const usedBy = new Map<string, Set<string>>();
const dynamics = new Map<string, number>();

function noteUsed(key: string, rel: string): void {
  if (!usedBy.has(key)) usedBy.set(key, new Set());
  usedBy.get(key)?.add(rel);
}

for (const rel of tsxFiles) {
  const txt = fs.readFileSync(path.join(SRC_DIR, rel), 'utf8');
  for (const m of txt.matchAll(LITERAL_RE)) {
    if (KEY_OK.test(m[2])) noteUsed(m[2], rel);
  }
  for (const m of txt.matchAll(TEMPLATE_RE)) {
    if (m[1].includes('${')) {
      const k = `${rel}::t(\`...\`)`;
      dynamics.set(k, (dynamics.get(k) ?? 0) + 1);
    } else if (KEY_OK.test(m[1])) {
      noteUsed(m[1], rel);
    }
  }
  for (const m of txt.matchAll(CONCAT_RE)) {
    const k = `${rel}::${m[1]} +`;
    dynamics.set(k, (dynamics.get(k) ?? 0) + 1);
  }
  for (const m of txt.matchAll(VAR_RE)) {
    const k = `${rel}::t(${m[1]})`;
    dynamics.set(k, (dynamics.get(k) ?? 0) + 1);
  }
}

function missingIn(dict: Map<string, unknown>): string[] {
  const out: string[] = [];
  for (const [key, files] of [...usedBy.entries()].sort()) {
    if (!dict.has(key)) out.push(`${key} (usada en ${[...files].sort().join(', ')})`);
  }
  return out;
}

describe('U-I18N-GATE: literales t() de los .tsx existen en los dicts', () => {
  it('el barrido no es vacuo (archivos y claves en ordenes de magnitud reales)', () => {
    expect(tsxFiles.length).toBeGreaterThan(100);
    expect(usedBy.size).toBeGreaterThan(150);
    expect(es.size).toBeGreaterThan(300);
    expect(en.size).toBeGreaterThan(300);
  });

  it('ningun literal t() falta en es.json', () => {
    expect(missingIn(es)).toEqual([]);
  });

  it('ningun literal t() falta en en.json', () => {
    expect(missingIn(en)).toEqual([]);
  });

  it('los sitios dinamicos coinciden exactamente con la allowlist explicita', () => {
    const expected = new Map<string, number>();
    for (const s of DYNAMIC_ALLOWLIST) expected.set(`${s.file}::${s.snippet}`, s.count);
    expect(Object.fromEntries([...dynamics.entries()].sort())).toEqual(
      Object.fromEntries([...expected.entries()].sort()),
    );
  });
});