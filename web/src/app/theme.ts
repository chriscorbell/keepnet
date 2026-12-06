import { useSyncExternalStore } from 'react'
import { readStorage, writeStorage } from './storage'

export type Theme = 'dark' | 'light'
const KEY = 'keepnet:theme'
const listeners = new Set<() => void>()

export function getTheme(): Theme {
  return readStorage(KEY) === 'light' ? 'light' : 'dark'
}

export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme
  const meta = document.querySelector('meta[name="theme-color"]')
  meta?.setAttribute('content', theme === 'light' ? '#f6f7f9' : '#0e1013')
}

export function setTheme(theme: Theme): void {
  writeStorage(KEY, theme)
  applyTheme(theme)
  listeners.forEach((l) => l())
}

export function useTheme(): [Theme, (t: Theme) => void] {
  const theme = useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    getTheme,
  )
  return [theme, setTheme]
}
