import { useEffect, useState } from 'react'
import { getPreviewInfo } from '../../api/endpoints'
import type { PreviewInfo } from '../../proto/generated'

export type InfoState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; info: PreviewInfo }
  | { status: 'error'; error: unknown }

/** Wait this long after the cursor settles before asking the hub, so holding an arrow key doesn't flood it. */
export const INFO_DELAY_MS = 80

type Result = { key: string; info: PreviewInfo } | { key: string; error: unknown }

/**
 * The hub's preview info for one file. A new file (or a changed one) aborts the request in
 * flight. While `enabled` is false nothing is fetched and the state is `idle`.
 */
export function usePreviewInfo(node: string, file: { path: string; size: number; mtime_ms?: number } | null, enabled: boolean): InfoState {
  const path = file?.path ?? null
  const size = file?.size ?? 0
  const mtime = file?.mtime_ms ?? 0
  const key = `${node}\n${path}\n${size}\n${mtime}`
  const active = enabled && path !== null
  const [result, setResult] = useState<Result | null>(null)

  useEffect(() => {
    if (!active || path === null) return
    const controller = new AbortController()
    const timer = window.setTimeout(() => {
      getPreviewInfo(node, path, controller.signal).then(
        (info) => setResult({ key, info }),
        (error: unknown) => {
          if (controller.signal.aborted) return
          setResult({ key, error })
        },
      )
    }, INFO_DELAY_MS)
    return () => {
      window.clearTimeout(timer)
      controller.abort()
    }
  }, [active, node, path, key])

  if (!active) return { status: 'idle' }
  if (result?.key !== key) return { status: 'loading' }
  return 'info' in result ? { status: 'ready', info: result.info } : { status: 'error', error: result.error }
}
