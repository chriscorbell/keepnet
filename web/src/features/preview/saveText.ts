import { request } from '../../api/client'
import type { SaveTextQuery, StatResponse } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'
import type { SaveBaseline } from './types'

const nodeRoute = (template: string, node: string) => template.replace('{node}', encodeURIComponent(node))

/** The file as it is on disk now. */
export function statFile(node: string, path: string, signal?: AbortSignal): Promise<StatResponse> {
  return request<StatResponse>(`${nodeRoute(ROUTES.nodeStat, node)}?path=${encodeURIComponent(path)}`, { signal })
}

/**
 * Replaces a text file's contents. The hub refuses with `stale` (412) when the file's size or
 * mtime no longer match `baseline`, unless `force` is set. Resolves to the saved file's
 * size and mtime.
 */
export async function saveText(
  node: string,
  path: string,
  text: string,
  baseline: SaveBaseline,
  opts: { force?: boolean } = {},
): Promise<SaveBaseline> {
  const query: SaveTextQuery = { path }
  if (opts.force) query.force = true
  else {
    query.base_size = baseline.size
    if (baseline.mtime_ms !== undefined) query.base_mtime_ms = baseline.mtime_ms
  }
  const qs = new URLSearchParams()
  for (const [k, v] of Object.entries(query)) qs.set(k, String(v))
  const res = await request<StatResponse>(`${nodeRoute(ROUTES.nodeText, node)}?${qs}`, {
    method: 'PUT',
    raw: { body: text, contentType: 'text/plain; charset=utf-8' },
  })
  return { size: res.entry.size, mtime_ms: res.entry.mtime_ms }
}
