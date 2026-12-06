import { useEffect, useRef } from 'react'

/**
 * Calls `load` now and then every `intervalMs` while the tab is visible. Coming back to a hidden
 * tab loads at once. `load` gets an AbortSignal that fires when the next call starts or the
 * component unmounts, so a slow answer never overwrites a newer one.
 */
export function usePoll(load: (signal: AbortSignal) => Promise<void>, intervalMs: number, tick: number): void {
  const loadRef = useRef(load)
  useEffect(() => {
    loadRef.current = load
  })

  useEffect(() => {
    let timer: number | undefined
    let current: AbortController | null = null
    let stopped = false

    const run = () => {
      current?.abort()
      const ac = new AbortController()
      current = ac
      void loadRef.current(ac.signal).catch(() => {
        // `load` reports its own errors; this only keeps an abort from surfacing as unhandled.
      })
    }
    const schedule = () => {
      window.clearInterval(timer)
      timer = window.setInterval(() => {
        if (!stopped && document.visibilityState === 'visible') run()
      }, intervalMs)
    }
    const onVisibility = () => {
      if (document.visibilityState === 'visible') {
        run()
        schedule()
      }
    }
    run()
    schedule()
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      stopped = true
      current?.abort()
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [intervalMs, tick])
}
