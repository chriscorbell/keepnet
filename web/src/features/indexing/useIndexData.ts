import { useCallback, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import type { IndexSettingsView, IndexStatusList } from '../../proto/generated'
import * as api from './api'
import { usePoll } from './usePoll'

export const INDEX_POLL_MS = 4000

export interface IndexData {
  status: IndexStatusList | null
  settings: IndexSettingsView | null
  /** `loading` until the first answer; later failures keep the last data. */
  state: 'loading' | 'ready' | 'error'
  error: string | null
  refresh: () => void
  /** A PUT answered with the new settings: show them now, and drop any older poll still in flight. */
  applySettings: (settings: IndexSettingsView) => void
}

/** Index status and settings, polled while the tab is visible. */
export function useIndexData(intervalMs = INDEX_POLL_MS): IndexData {
  const [status, setStatus] = useState<IndexStatusList | null>(null)
  const [settings, setSettings] = useState<IndexSettingsView | null>(null)
  const [state, setState] = useState<IndexData['state']>('loading')
  const [error, setError] = useState<string | null>(null)
  const [tick, setTick] = useState(0)
  const settingsVersion = useRef(0)

  const load = useCallback(async (signal: AbortSignal) => {
    const version = settingsVersion.current
    try {
      const [nextStatus, nextSettings] = await Promise.all([api.getIndexStatus(signal), api.getIndexSettings(signal)])
      if (signal.aborted) return
      setStatus(nextStatus)
      // A save that finished while this poll was in flight is newer than what the poll read.
      if (version === settingsVersion.current) setSettings(nextSettings)
      setState('ready')
      setError(null)
    } catch (e) {
      if (signal.aborted || (e instanceof DOMException && e.name === 'AbortError')) return
      setError(describeError(e))
      setState((s) => (s === 'ready' ? s : 'error'))
    }
  }, [])

  usePoll(load, intervalMs, tick)

  const refresh = useCallback(() => setTick((n) => n + 1), [])
  const applySettings = useCallback((next: IndexSettingsView) => {
    settingsVersion.current += 1
    setSettings(next)
  }, [])

  return { status, settings, state, error, refresh, applySettings }
}
