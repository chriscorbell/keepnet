import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { isApiError } from '../../api/client'
import type { FileEntry, RecentItem } from '../../proto/generated'
import { statFile } from '../preview/saveText'

/** The key of a recent file: its machine and path. */
export function itemKey(item: Pick<RecentItem, 'node' | 'path'>): string {
  return `${item.node}\n${item.path}`
}

/** What the recent list itself knows about a file, for a machine that can't be asked. */
export function fallbackEntry(item: RecentItem): FileEntry {
  return { name: item.name, path: item.path, kind: 'file', category: item.category, size: 0 }
}

/** What asking the machine about a recent file found. */
export type Found = { status: 'ready'; entry: FileEntry } | { status: 'gone' } | { status: 'unknown' }

/** How many stat calls run at once. The page asks about a screenful of files, not the whole list. */
const CONCURRENCY = 4

/** Entries seen earlier, so coming back to Home shows thumbnails at once while fresh answers load. */
const seen = new Map<string, FileEntry>()

export function resetRecentEntries(): void {
  seen.clear()
}

async function lookup(item: RecentItem, signal?: AbortSignal): Promise<Found> {
  try {
    const { entry } = await statFile(item.node, item.path, signal)
    // A file replaced by a folder (or the other way round) isn't the recent file any more.
    if (entry.kind !== 'file') return { status: 'gone' }
    seen.set(itemKey(item), entry)
    return { status: 'ready', entry }
  } catch (e) {
    if (isApiError(e) && (e.code === 'not_found' || e.code === 'not_a_directory')) {
      seen.delete(itemKey(item))
      return { status: 'gone' }
    }
    return { status: 'unknown' }
  }
}

export interface RecentEntries {
  /** The file as the machine last reported it (this visit or an earlier one), if it did. */
  entryOf(item: RecentItem): FileEntry | null
  /** The machine said the file is no longer there. */
  isGone(item: RecentItem): boolean
  /** Asks about one file now (opening it in quick look), whatever was asked before. */
  resolve(item: RecentItem): Promise<Found>
}

/**
 * Stats the files of the recent list that are on machines that are online (a few at a time, in
 * list order) so cards can show thumbnails. Offline machines are never asked: their cards keep
 * whatever was seen earlier, and the icon otherwise.
 */
export function useRecentEntries(items: readonly RecentItem[], isOnline: (node: string) => boolean): RecentEntries {
  const [found, setFound] = useState<ReadonlyMap<string, Found>>(() => new Map())
  const asked = useRef(new Set<string>())
  const stop = useRef<AbortController | null>(null)
  const online = useRef(isOnline)
  const latest = useRef(items)
  useEffect(() => {
    online.current = isOnline
    latest.current = items
  })
  // Calls in flight when the page goes away are dropped.
  useEffect(() => {
    const ac = new AbortController()
    stop.current = ac
    return () => ac.abort()
  }, [])
  // One queue for the whole page and a count of the workers on it, so a re-render never starts more
  // than CONCURRENCY calls.
  const queue = useRef<RecentItem[]>([])
  const running = useRef(0)
  // Strings that only change when the list or the online machines do (`items` is a new array on
  // every render).
  const itemsKey = items.map(itemKey).join('\n')
  const onlineKey = [...new Set(items.map((i) => i.node))].filter(isOnline).sort().join('\n')

  useEffect(() => {
    const ac = stop.current
    if (!ac) return
    // The list as it is now, in order, replaces what was still waiting.
    queue.current = latest.current.filter((i) => !asked.current.has(itemKey(i)) && online.current(i.node))
    const worker = async () => {
      running.current++
      try {
        while (!ac.signal.aborted) {
          const item = queue.current.shift()
          if (!item) return
          const key = itemKey(item)
          if (asked.current.has(key) || !online.current(item.node)) continue
          asked.current.add(key)
          const result = await lookup(item, ac.signal)
          if (ac.signal.aborted) {
            // Cut off by leaving the page: asked again on the next visit.
            asked.current.delete(key)
            return
          }
          setFound((prev) => new Map(prev).set(key, result))
        }
      } finally {
        running.current--
      }
    }
    const spare = Math.min(CONCURRENCY - running.current, queue.current.length)
    for (let i = 0; i < spare; i++) void worker()
  }, [itemsKey, onlineKey])

  const entryOf = useCallback(
    (item: RecentItem): FileEntry | null => {
      const f = found.get(itemKey(item))
      if (f?.status === 'ready') return f.entry
      if (f?.status === 'gone') return null
      return seen.get(itemKey(item)) ?? null
    },
    [found],
  )
  const isGone = useCallback((item: RecentItem) => found.get(itemKey(item))?.status === 'gone', [found])
  const resolve = useCallback(
    async (item: RecentItem): Promise<Found> => {
      const known = found.get(itemKey(item))
      if (known && known.status !== 'unknown') return known
      const result = await lookup(item)
      setFound((prev) => new Map(prev).set(itemKey(item), result))
      return result
    },
    [found],
  )
  return useMemo(() => ({ entryOf, isGone, resolve }), [entryOf, isGone, resolve])
}
