import { browseHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import type { SearchHit } from '../../proto/generated'

/** Where Enter goes: a folder opens itself, a file opens the folder that holds it. */
export function hitHref(hit: SearchHit): string {
  return browseHref(hit.node, hit.entry.kind === 'dir' ? hit.entry.path : parentPath(hit.entry.path))
}

export const hitKey = (hit: SearchHit) => `${hit.node}\u0000${hit.entry.path}`
