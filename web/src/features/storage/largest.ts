import { request } from '../../api/client'
import { ROUTES, type LargestFile, type LargestFilesQuery, type LargestFilesResponse } from '../../proto/generated'

/** Files per request. The hub's default is 50; the page asks for the same so a page of rows is a screenful or two. */
export const PAGE_SIZE = 50

/** The query string of `GET /api/v1/storage/largest`; the keys the hub knows, only those that are set. */
export function largestUrl(q: LargestFilesQuery): string {
  const params = new URLSearchParams()
  if (q.node) params.set('node', q.node)
  if (q.limit !== undefined) params.set('limit', String(q.limit))
  if (q.cursor) params.set('cursor', q.cursor)
  if (q.exclude_hidden) params.set('exclude_hidden', 'true')
  const qs = params.toString()
  return qs ? `${ROUTES.storageLargest}?${qs}` : ROUTES.storageLargest
}

/** One page of the largest files. `hideHidden` is the hidden-files pref turned around. */
export function fetchLargest(
  filter: { node: string | null; hideHidden: boolean; cursor?: string },
  signal?: AbortSignal,
): Promise<LargestFilesResponse> {
  return request<LargestFilesResponse>(
    largestUrl({
      ...(filter.node ? { node: filter.node } : {}),
      limit: PAGE_SIZE,
      ...(filter.cursor ? { cursor: filter.cursor } : {}),
      ...(filter.hideHidden ? { exclude_hidden: true } : {}),
    }),
    { signal },
  )
}

/** How many empty pages in a row `fetchLargestPage` follows before handing back what it has. */
export const MAX_EMPTY_HOPS = 10

/**
 * One page with rows in it, if any are left. While hidden files are left out the hub may end a
 * page early (its time budget ran out among hidden files) with no rows but a cursor to go on
 * from: this follows such cursors, a bounded number of times, instead of showing an empty list.
 */
export async function fetchLargestPage(
  filter: { node: string | null; hideHidden: boolean; cursor?: string },
  signal?: AbortSignal,
  fetchPage: typeof fetchLargest = fetchLargest,
): Promise<LargestFilesResponse> {
  let res = await fetchPage(filter, signal)
  for (let hop = 0; hop < MAX_EMPTY_HOPS && res.items.length === 0 && res.next_cursor; hop++) {
    res = await fetchPage({ ...filter, cursor: res.next_cursor }, signal)
  }
  return res
}

/** The key of a row: its machine and path. */
export function rowKey(item: Pick<LargestFile, 'node'> & { entry: Pick<LargestFile['entry'], 'path'> }): string {
  return `${item.node}\n${item.entry.path}`
}

/** `next` appended to `current`, without a file that is already there (the index moved between two requests). */
export function appendUnique(current: readonly LargestFile[], next: readonly LargestFile[]): LargestFile[] {
  const seen = new Set(current.map(rowKey))
  return [...current, ...next.filter((i) => !seen.has(rowKey(i)))]
}
