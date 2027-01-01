import { useCallback, useEffect, useState } from 'react';
import { FolderPlus, RefreshCw, Trash2 } from 'lucide-react';
import type { NexusBridge } from '../lib/nexus-bridge';

interface Props {
  bridge: NexusBridge | null;
  notify: (msg: string, type?: 'info' | 'error') => void;
}

interface VaultFolder {
  id: number;
  name: string;
  path: string;
  last_scan: string | null;
  scanning: boolean;
  files: number;
  name_only: number;
  excluded_secrets: number;
  notice: string | null;
}

const BASE = '/api/v1/vault/folders';
const POLL_MS = 2000;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function VaultPanel({ bridge, notify }: Props) {
  const [folders, setFolders] = useState<VaultFolder[] | null>(null);
  const [path, setPath] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    if (!bridge) return;
    try {
      // Con señal propia la respuesta no sale de la caché de 5 s del puente.
      const res = (await bridge.fetchRaw(BASE, { signal: new AbortController().signal })) as {
        folders: VaultFolder[];
      };
      setFolders(res.folders);
      setError(null);
    } catch (e) {
      setError(message(e));
    }
  }, [bridge]);

  useEffect(() => {
    void load();
  }, [load]);

  const scanning = folders?.some((f) => f.scanning) ?? false;
  useEffect(() => {
    if (!scanning) return undefined;
    const timer = setInterval(() => void load(), POLL_MS);
    return () => clearInterval(timer);
  }, [scanning, load]);

  const run = async (action: () => Promise<unknown>, done: string) => {
    setBusy(true);
    try {
      await action();
      notify(done, 'info');
      await load();
    } catch (e) {
      notify(message(e), 'error');
    } finally {
      setBusy(false);
    }
  };

  const add = (e: React.FormEvent) => {
    e.preventDefault();
    const wanted = path.trim();
    if (!bridge || !wanted) return;
    void run(async () => {
      await bridge.fetchRaw(BASE, { method: 'POST', body: JSON.stringify({ path: wanted }) });
      setPath('');
    }, 'Carpeta añadida');
  };

  const remove = (folder: VaultFolder) => {
    if (!bridge) return;
    const question = `¿Quitar «${folder.path}» de la bóveda? Se borra su índice; los ficheros no se tocan.`;
    if (!window.confirm(question)) return;
    void run(() => bridge.fetchRaw(`${BASE}/${folder.id}`, { method: 'DELETE' }), 'Carpeta quitada');
  };

  const rescan = (folder: VaultFolder) => {
    if (!bridge) return;
    void run(() => bridge.fetchRaw(`${BASE}/${folder.id}/rescan`, { method: 'POST' }), 'Revisando la carpeta');
  };

  return (
    <section aria-labelledby="vault-title" className="space-y-3 p-1 text-sm">
      <div>
        <h2 id="vault-title" className="font-semibold text-foreground">Bóveda del operador</h2>
        <p className="text-xs text-muted-foreground">
          Los agentes pueden listar, buscar y leer estas carpetas, sin modificarlas. No pasan a la memoria.
          Claves y ficheros .env quedan fuera.
        </p>
      </div>

      <form onSubmit={add} className="flex flex-wrap gap-2">
        <label htmlFor="vault-path" className="sr-only">Ruta completa de la carpeta</label>
        <input
          id="vault-path"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          placeholder="Ruta completa de la carpeta"
          className="flex-1 min-w-48 rounded-md border border-border bg-card px-3 py-1.5 font-mono text-xs focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
        />
        <button
          type="submit"
          disabled={busy || !bridge || !path.trim()}
          className="flex items-center gap-1.5 rounded-md border border-primary/30 bg-primary/10 px-3 py-1.5 text-xs font-semibold text-primary disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
        >
          <FolderPlus className="h-3.5 w-3.5" aria-hidden="true" />
          Añadir carpeta
        </button>
      </form>

      {error && <p role="alert" className="text-xs text-rose-700 dark:text-rose-300">No se pudo leer la bóveda: {error}</p>}
      {folders?.length === 0 && <p className="text-xs text-muted-foreground">Todavía no hay carpetas.</p>}

      <ul className="space-y-2">
        {folders?.map((folder) => (
          <li key={folder.id} className="flex flex-wrap items-center gap-2 rounded-md border border-border bg-card p-3">
            <div className="min-w-0 flex-1">
              <p className="break-all font-mono text-xs text-foreground">{folder.path}</p>
              <p className="text-xs text-muted-foreground">
                {folder.scanning ? 'Indexando… ' : ''}
                {folder.files} ficheros · {folder.name_only} solo por nombre · {folder.excluded_secrets} secretos fuera
              </p>
              {folder.notice && <p className="text-xs text-amber-700 dark:text-amber-300">{folder.notice}</p>}
            </div>
            <button
              type="button"
              onClick={() => rescan(folder)}
              disabled={busy || folder.scanning}
              aria-label={`Volver a revisar ${folder.path}`}
              className="rounded-md border border-border p-1.5 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
            >
              <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
            </button>
            <button
              type="button"
              onClick={() => remove(folder)}
              disabled={busy}
              aria-label={`Quitar ${folder.path}`}
              className="rounded-md border border-border p-1.5 text-rose-700 dark:text-rose-300 disabled:opacity-50 focus-visible:ring-2 focus-visible:ring-primary focus-visible:outline-none"
            >
              <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
