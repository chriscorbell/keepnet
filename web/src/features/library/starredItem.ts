import type { Pin, RecentItem } from '../../proto/generated'

/** A starred file as a recent-list item, so the viewer and the file lookups of Home treat it like a recent one. */
export function starredItem(p: Pin): RecentItem {
  return { node: p.node, path: p.path, name: p.name, category: p.category, at_ms: p.created_at_ms, action: 'opened' }
}

/** Newest star first, the way Drive lists them. Folders and files are mixed. */
export function newestFirst(pins: readonly Pin[]): Pin[] {
  return [...pins].sort((a, b) => b.created_at_ms - a.created_at_ms || b.id - a.id)
}
