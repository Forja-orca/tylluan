import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { NexusBridge, getCsrfToken, setCsrfToken } from './nexus-bridge'

// Emparejamiento del panel (U-TOKEN-EMPAREJAMIENTO, parte del navegador): el operador
// teclea el codigo que el kernel imprime en su consola y obtiene la misma sesion que con
// el token maestro, sin manejar ese token.
function respuesta(ok: boolean, cuerpo: unknown = {}) {
  return { ok, json: async () => cuerpo } as unknown as Response
}

describe('NexusBridge.pairWithCode', () => {
  let fetchMock: ReturnType<typeof vi.fn>
  let bridge: NexusBridge

  beforeEach(() => {
    setCsrfToken('')
    fetchMock = vi.fn()
    vi.stubGlobal('fetch', fetchMock)
    window.fetch = fetchMock as unknown as typeof window.fetch
    bridge = new NexusBridge(() => {}, () => {}, 'http://127.0.0.1:47004')
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('manda el codigo en mayuscula a /panel/session/pair con cookie y guarda el CSRF', async () => {
    fetchMock.mockResolvedValue(respuesta(true, { csrf_token: 'csrf-nuevo' }))
    const ok = await bridge.pairWithCode('  abcd2345 ')
    expect(ok).toBe(true)
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe('http://127.0.0.1:47004/api/v1/panel/session/pair')
    expect(init.method).toBe('POST')
    expect(init.credentials).toBe('include')
    expect(JSON.parse(init.body)).toEqual({ code: 'ABCD2345' })
    expect(getCsrfToken()).toBe('csrf-nuevo')
  })

  it('un codigo rechazado devuelve false y borra el CSRF anterior', async () => {
    setCsrfToken('csrf-viejo')
    fetchMock.mockResolvedValue(respuesta(false))
    expect(await bridge.pairWithCode('ZZZZ9999')).toBe(false)
    expect(getCsrfToken()).toBe('')
  })

  it('el login con token maestro sigue yendo a /panel/session/login con su cuerpo', async () => {
    fetchMock.mockResolvedValue(respuesta(true, { csrf_token: 'c' }))
    await bridge.loginWithMasterToken('  tok ')
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe('http://127.0.0.1:47004/api/v1/panel/session/login')
    expect(JSON.parse(init.body)).toEqual({ token: 'tok' })
  })
})
