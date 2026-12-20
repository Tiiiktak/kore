import { useCallback, useMemo } from 'react'
import { resolveLanguage, translate, type AppLanguage, type I18nKey, type ResolvedLanguage } from './i18n'
import { appStore, useAppStore } from './store'

export function useI18n(): {
  lang: ResolvedLanguage
  prefLang: AppLanguage
  setLanguage: (next: AppLanguage) => void
  t: (key: I18nKey, params?: Record<string, string | number>) => string
} {
  const prefLang = useAppStore().prefs.language ?? 'system'
  const lang = useMemo(() => resolveLanguage(prefLang), [prefLang])
  const t = useCallback(
    (key: I18nKey, params?: Record<string, string | number>) => translate(lang, key, params),
    [lang],
  )
  const setLanguage = useCallback((next: AppLanguage) => {
    appStore.setPrefs({ language: next })
  }, [])
  return { lang, prefLang, setLanguage, t }
}

export function getActiveLanguage(): ResolvedLanguage {
  return resolveLanguage(appStore.getSnapshot().prefs.language)
}

export function tr(key: I18nKey, params?: Record<string, string | number>): string {
  return translate(getActiveLanguage(), key, params)
}
