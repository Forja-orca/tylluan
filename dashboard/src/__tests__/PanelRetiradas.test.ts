import { describe, expect, it } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

// PANEL-27dic: las pantallas muertas (Fleet/Collective/Sessions, sin ruta
// desde App), las retiradas por el cierre (federacion/mesh/decisión) y la
// copia muerta del cliente API (dashboard/src/lib/api, duplicado de
// packages/tylluan-ui-core) no vuelven sin que este test lo cante.
// Excepción declarada: OperatorPermissionsPanel sigue leyendo
// /api/v1/federation/peers para permisos hasta que el carril C retire la
// federación del kernel (identity/permissions se conservan).
const SRC = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SELF = path.basename(fileURLToPath(import.meta.url));

function walk(dir: string, out: string[] = []): string[] {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, out);
    else if (/\.(ts|tsx)$/.test(entry.name) && entry.name !== SELF) out.push(full);
  }
  return out;
}

const files = walk(SRC);
const corpus = files.map((f) => ({
  rel: path.relative(SRC, f).split(path.sep).join('/'),
  text: fs.readFileSync(f, 'utf8'),
}));

describe('PANEL-27dic pantallas muertas/retiradas y copias API', () => {
  it('no existen los componentes muertos ni los retirados', () => {
    for (const name of [
      'FleetTab.tsx',
      'CollectiveTab.tsx',
      'SessionsTab.tsx',
      'FederationTab.tsx',
      'DecisionServicePanel.tsx',
      'RepoImporterMockup.tsx',
      'runtime/RuntimeTab.tsx',
      'runtime/AgentCardsCarousel.tsx',
      'runtime/NodeSideCard.tsx',
    ]) {
      expect(fs.existsSync(path.join(SRC, 'components', name)), name).toBe(false);
    }
  });

  it('ningún fichero los importa ni llama a sus rutas', () => {
    const banned = [
      'FleetTab',
      'CollectiveTab',
      'SessionsTab',
      'FederationTab',
      'DecisionServicePanel',
      '/api/v1/mesh/',
      '/api/v1/decide/shadow',
      '/api/v1/collective/reputation',
      '/api/v1/collective/heatmap',
      '/api/v1/collective/suggest',
      "from '../lib/api/",
      "from '../../lib/api/",
    ];
    for (const { rel, text } of corpus) {
      for (const needle of banned) {
        expect(text.includes(needle), `${rel} contiene ${needle}`).toBe(false);
      }
      if (rel !== 'components/settings/OperatorPermissionsPanel.tsx') {
        expect(text.includes('/api/v1/federation/'), `${rel} llama a federación`).toBe(false);
      }
    }
  });

  it('la copia muerta del cliente API no existe (la viva es ui-core)', () => {
    expect(fs.existsSync(path.join(SRC, 'lib', 'api'))).toBe(false);
  });
});
