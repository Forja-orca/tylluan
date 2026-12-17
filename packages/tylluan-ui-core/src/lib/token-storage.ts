// Oleada 2 bloque 1: el token maestro ya NO vive en el navegador.
// El panel hace login una vez (POST /api/v1/panel/session/login) y el
// kernel emite una cookie de sesion HttpOnly que JS no puede leer:
// un XSS no se lleva la credencial. Lo unico que queda en memoria JS
// es el token CSRF de la sesion (no autentica por si solo; sin la
// cookie no vale nada) y se recupera tras recargar con
// GET /api/v1/panel/session/me.
//
// Las claves heredadas (sessionStorage/localStorage de la etapa 1.4)
// se purgan en cada acceso: una pestaña vieja no conserva el maestro.

const MASTER_KEY = 'tylluan_token';
const PEER_PREFIX = 'peer_token_';
const PEER_MARKER_PREFIX = 'peer_mdns_';

let csrfTokenInMemory = '';

/** Borra el token maestro heredado de sessionStorage y localStorage. */
export function purgeLegacyMasterToken(): void {
  for (const storage of [sessionStorage, localStorage]) {
    try {
      const doomed: string[] = [];
      for (let i = 0; i < storage.length; i += 1) {
        const key = storage.key(i);
        if (key && (key === MASTER_KEY || key.startsWith(PEER_PREFIX))) {
          doomed.push(key);
        }
      }
      for (const key of doomed) storage.removeItem(key);
    } catch {
      // Almacenamiento no disponible: no hay nada que purgar.
    }
  }
}

/** Token CSRF de la sesion del panel: solo memoria, nunca almacenamiento. */
export function getCsrfToken(): string {
  purgeLegacyMasterToken();
  return csrfTokenInMemory;
}

export function setCsrfToken(token: string): void {
  purgeLegacyMasterToken();
  csrfTokenInMemory = token.trim();
}

/**
 * El token de un peer federado NO se guarda en el navegador: el kernel ya
 * lo custodia al registrar el peer. Lo unico que la UI necesitaba era
 * saber si el peer llego por mDNS automatico, y eso es un marcador sin
 * secreto.
 */
export function rememberPeerMdnsMarker(peerName: string, peerToken: string): void {
  purgeLegacyMasterToken();
  try {
    const key = `${PEER_MARKER_PREFIX}${peerName.trim()}`;
    if (peerToken.trim() === 'mdns-auto') {
      sessionStorage.setItem(key, '1');
    } else {
      sessionStorage.removeItem(key);
    }
  } catch {
    // Marcador cosmetico: si no se puede guardar, no pasa nada.
  }
}

export function peerHasMdnsMarker(peerName: string): boolean {
  purgeLegacyMasterToken();
  try {
    return sessionStorage.getItem(`${PEER_MARKER_PREFIX}${peerName}`) === '1';
  } catch {
    return false;
  }
}

export function forgetPeerMarker(peerName: string): void {
  purgeLegacyMasterToken();
  try {
    sessionStorage.removeItem(`${PEER_MARKER_PREFIX}${peerName}`);
  } catch {
    // Nada que olvidar si no hay almacenamiento.
  }
}

/** Borra la cookie heredada `nexus_token` escrita por JS (1.4). */
export function purgeLegacyTokenCookie(): void {
  try {
    document.cookie = 'nexus_token=; path=/; max-age=0; SameSite=Strict';
  } catch {
    // Sin document (tests/node) no hay cookie que purgar.
  }
}
