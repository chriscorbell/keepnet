import type { FileCategory, SearchQuery } from '../../proto/generated'

/** Kinds the filter offers (`other` is only ever a result, never a filter). */
export const KIND_OPTIONS: readonly FileCategory[] = ['folder', 'image', 'video', 'audio', 'document', 'code', 'archive']

export type SizePreset = 'any' | '10m' | '100m' | '1g' | 'custom'
export type ModifiedPreset = 'any' | 'today' | '7d' | '30d' | '1y'

export const SIZE_PRESETS: readonly { id: SizePreset; label: string }[] = [
  { id: 'any', label: 'Any size' },
  { id: '10m', label: 'Over 10 MB' },
  { id: '100m', label: 'Over 100 MB' },
  { id: '1g', label: 'Over 1 GB' },
  { id: 'custom', label: 'Custom range' },
]

export const MODIFIED_PRESETS: readonly { id: ModifiedPreset; label: string }[] = [
  { id: 'any', label: 'Any time' },
  { id: 'today', label: 'Today' },
  { id: '7d', label: 'Past 7 days' },
  { id: '30d', label: 'Past 30 days' },
  { id: '1y', label: 'Past year' },
]

export interface Filters {
  /** Node names. Empty means every node. */
  nodes: readonly string[]
  kinds: readonly FileCategory[]
  size: SizePreset
  /** Custom range in MB, as typed. Only used when `size` is `custom`. */
  minMb: string
  maxMb: string
  modified: ModifiedPreset
}

export const NO_FILTERS: Filters = { nodes: [], kinds: [], size: 'any', minMb: '', maxMb: '', modified: 'any' }

const MB = 1024 * 1024
const GB = 1024 * MB
const DAY_MS = 24 * 60 * 60 * 1000

/** Most rows one search asks for (the hub allows 200). */
export const RESULT_LIMIT = 100

function megabytes(text: string): number | undefined {
  const n = Number.parseFloat(text.trim())
  return Number.isFinite(n) && n >= 0 ? Math.round(n * MB) : undefined
}

function modifiedAfter(preset: ModifiedPreset, now: number): number | undefined {
  switch (preset) {
    case 'any':
      return undefined
    case 'today': {
      const d = new Date(now)
      d.setHours(0, 0, 0, 0)
      return d.getTime()
    }
    case '7d':
      return now - 7 * DAY_MS
    case '30d':
      return now - 30 * DAY_MS
    case '1y':
      return now - 365 * DAY_MS
  }
}

/** The hub query for what is typed and filtered. `now` fixes "today" and "past 7 days". */
export function buildQuery(text: string, f: Filters, now: number): SearchQuery {
  const query: SearchQuery = { q: text.trim(), limit: RESULT_LIMIT }
  if (f.nodes.length > 0) query.node = [...f.nodes]
  if (f.kinds.length > 0) query.kind = [...f.kinds]
  switch (f.size) {
    case '10m':
      query.min_size = 10 * MB
      break
    case '100m':
      query.min_size = 100 * MB
      break
    case '1g':
      query.min_size = GB
      break
    case 'custom': {
      const min = megabytes(f.minMb)
      const max = megabytes(f.maxMb)
      if (min !== undefined) query.min_size = min
      if (max !== undefined) query.max_size = max
      break
    }
    case 'any':
      break
  }
  const after = modifiedAfter(f.modified, now)
  if (after !== undefined) query.modified_after = after
  return query
}

/** An empty query is only valid with at least one filter. */
export function isSearchable(query: SearchQuery): boolean {
  return (
    query.q !== '' ||
    (query.node?.length ?? 0) > 0 ||
    (query.kind?.length ?? 0) > 0 ||
    query.min_size !== undefined ||
    query.max_size !== undefined ||
    query.modified_after !== undefined ||
    query.modified_before !== undefined
  )
}

export function hasFilters(f: Filters): boolean {
  return (
    f.nodes.length > 0 ||
    f.kinds.length > 0 ||
    f.size !== 'any' ||
    f.modified !== 'any'
  )
}

/** Stable text for "did the search change?". Ignores `now`, which drifts between renders. */
export function searchKey(text: string, f: Filters): string {
  return JSON.stringify([text.trim(), f])
}
