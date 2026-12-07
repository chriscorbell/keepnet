import { useCallback, useEffect, useRef, useState } from 'react'
import { isApiError } from '../../api/client'
import type { LargestFile } from '../../proto/generated'
import { parentPath } from '../../app/paths'
import { useChanges, type Change } from '../fileops/changes'
import { statFile } from '../preview/saveText'
import { rowKey } from './largest'

const NONE: ReadonlySet<string> = new Set()

/** How many rows one change checks at once. */
const MAX_CHECKS = 40

function touches(change: Change, item: LargestFile): boolean {
  if (change.kind === 'trash') return false
  if (change.node !== item.node) return false
  return change.kind === 'node' || change.dir === parentPath(item.entry.path)
}

/**
 * The files of the list that are no longer where the index saw them. The hub's index catches up
 * a moment after a trash, move or rename, so a refetch would still list the file: instead, when
 * a folder changes in this tab, the rows in it are asked about, the ones the machine says are gone
 * are hidden, and a file that came back (Undo) is shown again. `resetKey` forgets the answers (the
 * list was fetched anew). `markGone` hides a row the page itself found missing (opening it).
 */
export function useVanished(
  items: readonly LargestFile[],
  resetKey: string,
): { gone: ReadonlySet<string>; markGone: (key: string) => void } {
  const [state, setState] = useState<{ key: string; gone: ReadonlySet<string> }>({ key: resetKey, gone: new Set() })
  const latest = useRef({ items, resetKey })
  useEffect(() => {
    latest.current = { items, resetKey }
  })
  // Answers given for an earlier list don't carry over.
  const gone = state.key === resetKey ? state.gone : NONE

  const check = useCallback(async (change: Change) => {
    const mine = latest.current.resetKey
    const rows = latest.current.items.filter((i) => touches(change, i)).slice(0, MAX_CHECKS)
    const answers = await Promise.all(
      rows.map(async (item): Promise<[string, boolean | null]> => {
        try {
          const { entry } = await statFile(item.node, item.entry.path)
          return [rowKey(item), entry.kind !== 'file']
        } catch (e) {
          if (isApiError(e) && (e.code === 'not_found' || e.code === 'not_a_directory')) return [rowKey(item), true]
          // An offline machine or a hiccup says nothing about the file.
          return [rowKey(item), null]
        }
      }),
    )
    if (mine !== latest.current.resetKey) return
    setState((was) => {
      const prev = was.key === mine ? was.gone : NONE
      const next = new Set(prev)
      for (const [key, vanished] of answers) {
        if (vanished === true) next.add(key)
        else if (vanished === false) next.delete(key)
      }
      return { key: mine, gone: next.size === prev.size && [...next].every((k) => prev.has(k)) ? prev : next }
    })
  }, [])

  const markGone = useCallback((key: string) => {
    const mine = latest.current.resetKey
    setState((was) => {
      const prev = was.key === mine ? was.gone : NONE
      return prev.has(key) ? was : { key: mine, gone: new Set(prev).add(key) }
    })
  }, [])

  useChanges(
    (c) => c.kind !== 'trash',
    (c) => void check(c),
  )
  return { gone, markGone }
}
