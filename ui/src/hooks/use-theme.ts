import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { kernel } from '@/lib/kernel'
import { announce, onAnnouncement } from '@/lib/window-bus'
import { shellAvailable, windowSetTheme } from '@/shell'
import {
  applyTheme,
  hasRetiredTheme,
  onSystemThemeChange,
  resolvedTheme,
  storeTheme,
  storedTheme,
  type ThemePreference,
} from '@/theme'

export function useTheme(): {
  theme: ThemePreference
  resolvedTheme: 'light' | 'dark'
  chooseTheme: (next: ThemePreference) => void
} {
  const [theme, setTheme] = useState<ThemePreference>(() => storedTheme())
  const painted = useRef<ThemePreference | null>(null)
  const retiredOnce = useRef(false)

  const resolved = useMemo(() => resolvedTheme(theme), [theme])

  useEffect(() => {
    if (!retiredOnce.current && hasRetiredTheme()) {
      retiredOnce.current = true
      storeTheme('dark')
      void kernel.send({ op: 'set_theme', theme: 'dark' }).catch(() => {})
      if (theme !== 'dark') {
        setTheme('dark')
        return
      }
    }
    const animate = painted.current !== null && painted.current !== theme
    painted.current = theme
    applyTheme(theme, { animate })
    storeTheme(theme)
    if (shellAvailable()) {
      void windowSetTheme(theme === 'system' ? null : theme).catch(() => {})
    }
    if (theme !== 'system') return
    return onSystemThemeChange(() => applyTheme(theme))
  }, [theme])

  useEffect(() => {
    return onAnnouncement((message) => {
      if (message.type === 'theme') setTheme(message.theme)
    })
  }, [])

  const chooseTheme = useCallback((next: ThemePreference) => {
    setTheme(next)
    void kernel.send({ op: 'set_theme', theme: next }).catch(() => {})
    announce({ type: 'theme', theme: next })
  }, [])

  return { theme, resolvedTheme: resolved, chooseTheme }
}