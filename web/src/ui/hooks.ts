import { useEffect, useState, useSyncExternalStore } from 'react'

/** Re-renders every `intervalMs` with the current time, for relative timestamps. */
export function useNow(intervalMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), intervalMs)
    return () => window.clearInterval(id)
  }, [intervalMs])
  return now
}

export function useMediaQuery(query: string): boolean {
  return useSyncExternalStore(
    (cb) => {
      const mq = window.matchMedia?.(query)
      mq?.addEventListener('change', cb)
      return () => mq?.removeEventListener('change', cb)
    },
    () => window.matchMedia?.(query).matches ?? false,
  )
}

/** Under 768 px: the phone layout. */
export const PHONE_QUERY = '(max-width: 767px)'
export const usePhone = () => useMediaQuery(PHONE_QUERY)

/**
 * The phone layout or a touch screen: a tap on a file or folder opens it, as in a phone's file
 * app. Elsewhere (a mouse or trackpad) a click selects and a double-click opens.
 */
export const TAP_OPENS_QUERY = `${PHONE_QUERY}, (pointer: coarse)`
export const useTapOpens = () => useMediaQuery(TAP_OPENS_QUERY)

export function useDocumentTitle(title: string): void {
  useEffect(() => {
    document.title = title
  }, [title])
}
