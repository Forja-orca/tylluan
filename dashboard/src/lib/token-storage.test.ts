import { beforeEach, describe, expect, it } from 'vitest'
import {
  forgetPeerMarker,
  getMasterToken,
  peerHasMdnsMarker,
  rememberPeerMdnsMarker,
  setMasterToken,
} from './nexus-bridge'

// 1.4: secretos fuera de claro persistente en el panel.
describe('token-storage (1.4)', () => {
  beforeEach(() => {
    localStorage.clear()
    sessionStorage.clear()
  })

  it('el token maestro vive en sessionStorage, nunca en localStorage', () => {
    setMasterToken('  secreto-de-sesion  ')
    expect(getMasterToken()).toBe('secreto-de-sesion')
    expect(sessionStorage.getItem('tylluan_token')).toBe('secreto-de-sesion')
    expect(localStorage.getItem('tylluan_token')).toBeNull()
    setMasterToken('')
    expect(getMasterToken()).toBe('')
    expect(sessionStorage.getItem('tylluan_token')).toBeNull()
  })

  it('purga el token maestro y de peers heredados de localStorage', () => {
    localStorage.setItem('tylluan_token', 'viejo-en-disco')
    localStorage.setItem('peer_token_casa', 'token-peer-viejo')
    localStorage.setItem('tylluan_theme', 'dark')
    expect(getMasterToken()).toBe('')
    expect(localStorage.getItem('tylluan_token')).toBeNull()
    expect(localStorage.getItem('peer_token_casa')).toBeNull()
    // Lo no secreto no se toca.
    expect(localStorage.getItem('tylluan_theme')).toBe('dark')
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
