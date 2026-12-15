import { useCallback, useSyncExternalStore } from 'react'
import es from './i18n/es.json'
import en from './i18n/en.json'

export type Lang = 'es' | 'en'

export const LANG_STORAGE_KEY = 'tylluan-lang'

export const dictionaries: Record<Lang, Record<string, string>> = { es, en }

function readStoredLang(): Lang {
  try {
    const stored = localStorage.getItem(LANG_STORAGE_KEY)
    if (stored === 'es' || stored === 'en') return stored
  } catch {
    // localStorage unavailable; default
  }
  return 'es'
}

let currentLang: Lang | null = null

function applyDocumentLang(lang: Lang): void {
  // H-30: el atributo lang del documento sigue al idioma elegido
  // (lectores de pantalla y correctores dependen de él).
  if (typeof document !== 'undefined') {
    document.documentElement.lang = lang
  }
}

function getInitialLang(): Lang {
  if (currentLang === null) {
    currentLang = readStoredLang()
    applyDocumentLang(currentLang)
  }
  return currentLang
}

const langListeners = new Set<() => void>()

function subscribeLang(listener: () => void): () => void {
  langListeners.add(listener)
  return () => {
    langListeners.delete(listener)
  }
}

function getLangSnapshot(): Lang {
  return getInitialLang()
}

function setLangState(next: Lang): void {
  currentLang = next
  applyDocumentLang(next)
  try {
    localStorage.setItem(LANG_STORAGE_KEY, next)
  } catch {
    // ignore persistence failures
  }
  langListeners.forEach((listener) => listener())
}

export function useT(): {
  t: (key: string) => string
  lang: Lang
  setLang: (lang: Lang) => void
} {
  const lang = useSyncExternalStore(subscribeLang, getLangSnapshot)

  const t = useCallback(
    (key: string): string => {
      return dictionaries[lang][key] ?? key
    },
    [lang]
  )

  const setLang = useCallback((next: Lang) => {
    setLangState(next)
  }, [])

  return { t, lang, setLang }
}
