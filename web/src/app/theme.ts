import { getPrefs, subscribePrefs, updatePrefs, usePrefs } from './prefs'

export type Theme = 'dark' | 'light'

/** The theme from the owner's preferences (dark unless they chose light). */
export function getTheme(): Theme {
  return getPrefs().theme === 'light' ? 'light' : 'dark'
}

export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme
  const meta = document.querySelector('meta[name="theme-color"]')
  meta?.setAttribute('content', theme === 'light' ? '#f6f7f9' : '#0e1013')
}

/** Saves the choice with the owner's preferences (on the hub); the page follows at once. */
export function setTheme(theme: Theme): void {
  updatePrefs({ theme })
}

// Every preference change (this tab's, or one loaded from the hub) repaints when the theme moved.
let applied: Theme | null = null
subscribePrefs(() => {
  const theme = getTheme()
  if (theme !== applied && typeof document !== 'undefined') {
    applied = theme
    applyTheme(theme)
  }
})

export function useTheme(): [Theme, (t: Theme) => void] {
  const theme = usePrefs().theme === 'light' ? 'light' : 'dark'
  return [theme, setTheme]
}
