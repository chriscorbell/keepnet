import { Search } from 'lucide-react'
import { useLocationKey } from '../../app/location'
import { createContext, lazy, Suspense, use, useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'

// The palette (and its CSS) loads on first use, so it stays out of the first-load bundle.
const loadPalette = () => import('./SearchPalette')
const SearchPalette = lazy(loadPalette)

/** Warms the palette chunk, e.g. when the pointer reaches a search button. */
export function preloadSearch(): void {
  void loadPalette()
}

interface SearchValue {
  open: () => void
}

const SearchContext = createContext<SearchValue | null>(null)

export function useSearchPalette(): SearchValue {
  const value = use(SearchContext)
  if (!value) throw new Error('useSearchPalette outside SearchProvider')
  return value
}

/** `⌘K` on Apple platforms, `Ctrl K` elsewhere. */
export function shortcutLabel(): string {
  const platform = typeof navigator === 'undefined' ? '' : navigator.platform || navigator.userAgent
  return /Mac|iPhone|iPad/i.test(platform) ? '⌘K' : 'Ctrl K'
}

const isShortcut = (e: KeyboardEvent) =>
  (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k'

/** Owns the Cmd/Ctrl+K shortcut and whether the palette is open. */
export function SearchProvider({ children }: { children: ReactNode }) {
  // Open "at" a location: Back/Forward (or any navigation) closes the palette by itself.
  const locationKey = useLocationKey()
  const [openAt, setOpenAt] = useState<string | null>(null)
  const isOpen = openAt === locationKey
  const open = useCallback(() => setOpenAt(locationKey), [locationKey])
  const close = useCallback(() => setOpenAt(null), [])

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!isShortcut(e)) return
      // Capture phase and preventDefault: it works from inside text fields too, and the
      // browser's own Ctrl+K (focus the address bar's search) doesn't fire.
      e.preventDefault()
      open()
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [open])

  const value = useMemo(() => ({ open }), [open])
  return (
    <SearchContext value={value}>
      {children}
      {isOpen && (
        <Suspense fallback={null}>
          <SearchPalette onClose={close} />
        </Suspense>
      )}
    </SearchContext>
  )
}

/** The visible "Search" button for the sidebar. */
export function SearchButton({ className }: { className?: string }) {
  const { open } = useSearchPalette()
  return (
    <button
      type="button"
      className={className}
      aria-haspopup="dialog"
      aria-keyshortcuts="Control+K Meta+K"
      onPointerEnter={preloadSearch}
      onFocus={preloadSearch}
      onClick={open}
      data-testid="search-open"
    >
      <Search size={16} aria-hidden="true" />
      <span className="search-btn-label">Search</span>
      <kbd className="search-kbd">{shortcutLabel()}</kbd>
    </button>
  )
}

/** The icon-only search button for the phone's top bar. */
export function SearchIconButton({ className }: { className?: string }) {
  const { open } = useSearchPalette()
  return (
    <button
      type="button"
      className={className}
      aria-label="Search"
      aria-haspopup="dialog"
      onFocus={preloadSearch}
      onClick={open}
      data-testid="search-open-mobile"
    >
      <Search size={20} aria-hidden="true" />
    </button>
  )
}
