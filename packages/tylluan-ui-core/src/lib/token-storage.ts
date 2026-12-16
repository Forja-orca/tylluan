// 1.4 (secretos fuera de claro): el token maestro del panel vive SOLO en
// sessionStorage (muere al cerrar la pestaña/navegador), nunca en
// localStorage persistente ni en una cookie escrita por JS. Las claves
// heredadas de localStorage se purgan en cada acceso: un disco robado o
// un perfil de navegador copiado ya no lleva el token maestro dentro.
//
// Limite honesto: sessionStorage sigue siendo legible por JS del propio
// origen (un XSS lo leeria igual). El cierre completo es sesion con
// cookie HttpOnly emitida por el kernel; esto elimina la persistencia en
// disco, que era el residual 16 declarado.

const MASTER_KEY = 'tylluan_token';
const PEER_PREFIX = 'peer_token_';
const PEER_MARKER_PREFIX = 'peer_mdns_';

function purgeLegacyLocalStorage(): void {
  try {
    const doomed: string[] = [];
    for (let i = 0; i < localStorage.length; i += 1) {
      const key = localStorage.key(i);
      if (key && (key === MASTER_KEY || key.startsWith(PEER_PREFIX))) {
        doomed.push(key);
      }
    }
    for (const key of doomed) localStorage.removeItem(key);
  } catch {
    // Almacenamiento no disponible: no hay nada que purgar.
  }
}

export function getMasterToken(): string {
  purgeLegacyLocalStorage();
  try {
    return sessionStorage.getItem(MASTER_KEY) || '';
  } catch {
    return '';
  }
}

export function setMasterToken(token: string): void {
  purgeLegacyLocalStorage();
  try {
    const trimmed = token.trim();
    if (trimmed) {
      sessionStorage.setItem(MASTER_KEY, trimmed);
    } else {
      sessionStorage.removeItem(MASTER_KEY);
    }
  } catch {
    // Sin sessionStorage la sesion vive solo en memoria del bridge.
  }
}

/**
 * El token de un peer federado NO se guarda en el navegador: el kernel ya
 * lo custodia al registrar el peer. Lo unico que la UI necesitaba era
 * saber si el peer llego por mDNS automatico, y eso es un marcador sin
 * secreto.
 */
export function rememberPeerMdnsMarker(peerName: string, peerToken: string): void {
  purgeLegacyLocalStorage();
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
  purgeLegacyLocalStorage();
  try {
    return sessionStorage.getItem(`${PEER_MARKER_PREFIX}${peerName}`) === '1';
  } catch {
    return false;
  }
}

export function forgetPeerMarker(peerName: string): void {
  purgeLegacyLocalStorage();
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
