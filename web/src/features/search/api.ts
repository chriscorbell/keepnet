import { request } from '../../api/client'
import { ROUTES, type SearchQuery, type SearchResponse } from '../../proto/generated'

/**
 * The query string for `GET /api/v1/search`. `node` and `kind` repeat once per value;
 * unset and empty values are left out so the URL stays short.
 */
export function searchParams(query: SearchQuery): URLSearchParams {
  const params = new URLSearchParams()
  const q = query.q.trim()
  if (q) params.set('q', q)
  for (const node of query.node ?? []) params.append('node', node)
  for (const kind of query.kind ?? []) params.append('kind', kind)
  if (query.min_size !== undefined) params.set('min_size', String(query.min_size))
  if (query.max_size !== undefined) params.set('max_size', String(query.max_size))
  if (query.modified_after !== undefined) params.set('modified_after', String(query.modified_after))
  if (query.modified_before !== undefined) params.set('modified_before', String(query.modified_before))
  if (query.limit !== undefined) params.set('limit', String(query.limit))
  if (query.exclude_hidden) params.set('exclude_hidden', 'true')
  return params
}

export function searchHref(query: SearchQuery): string {
  const qs = searchParams(query).toString()
  return qs ? `${ROUTES.search}?${qs}` : ROUTES.search
}

export const searchFiles = (query: SearchQuery, signal?: AbortSignal) =>
  request<SearchResponse>(searchHref(query), { signal })
