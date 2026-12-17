import { beforeEach, describe, expect, it } from 'vitest'
import {
  forgetPeerMarker,
  getCsrfToken,
  peerHasMdnsMarker,
  purgeLegacyMasterToken,
  rememberPeerMdnsMarker,
  setCsrfToken,
} from './nexus-bridge'

// Oleada 2 bloque 1: el token maestro no vive en el navegador.
// Sesion = cookie HttpOnly del kernel; en JS solo el CSRF en memoria.
describe('token-storage (sesion HttpOnly)', () => {
  beforeEach(() => {
    localStorage.clear()
    sessionStorage.clear()
    setCsrfToken('')
  })

  it('purga el maestro heredado de sessionStorage y localStorage (XSS no lo lee)', () => {
    sessionStorage.setItem('tylluan_token', 'secreto-viejo')
    localStorage.setItem('tylluan_token', 'viejo-en-disco')
    localStorage.setItem('peer_token_casa', 'token-peer-viejo')
    localStorage.setItem('tylluan_theme', 'dark')
    purgeLegacyMasterToken()
    expect(sessionStorage.getItem('tylluan_token')).toBeNull()
    expect(localStorage.getItem('tylluan_token')).toBeNull()
    expect(localStorage.getItem('peer_token_casa')).toBeNull()
    expect(localStorage.getItem('tylluan_theme')).toBe('dark')
    const todo = JSON.stringify({ ...sessionStorage, ...localStorage })
    expect(todo).not.toContain('secreto-viejo')
  })

  it('el CSRF vive solo en memoria, nunca en almacenamiento', () => {
    setCsrfToken('csrf-de-sesion')
    expect(getCsrfToken()).toBe('csrf-de-sesion')
    expect(sessionStorage.length).toBe(0)
    expect(localStorage.length).toBe(0)
    setCsrfToken('')
    expect(getCsrfToken()).toBe('')
  })

  it('del peer solo queda marcador mDNS, jamas su token', () => {
    rememberPeerMdnsMarker('casa', 'token-peer-real')
    expect(peerHasMdnsMarker('casa')).toBe(false)
    expect(sessionStorage.length).toBe(0)
    expect(localStorage.length).toBe(0)
    rememberPeerMdnsMarker('auto', 'mdns-auto')
    expect(peerHasMdnsMarker('auto')).toBe(true)
    const todo = JSON.stringify({ ...sessionStorage, ...localStorage })
    expect(todo).not.toContain('token-peer-real')
    forgetPeerMarker('auto')
    expect(peerHasMdnsMarker('auto')).toBe(false)
  })
})
