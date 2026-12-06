import { browseHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import type { SearchHit } from '../../proto/generated'

/**
 * Where Enter goes: a folder opens itself; a file opens the folder that holds it, with a hint
 * (`?open=<path>`) that the folder view turns into the file selected and open in the viewer.
 */
export function hitHref(hit: SearchHit): string {
  if (hit.entry.kind === 'dir') return browseHref(hit.node, hit.entry.path)
  const folder = browseHref(hit.node, parentPath(hit.entry.path))
  return hit.entry.kind === 'file' ? `${folder}?open=${encodeURIComponent(hit.entry.path)}` : folder
}

export const hitKey = (hit: SearchHit) => `${hit.node}\u0000${hit.entry.path}`
