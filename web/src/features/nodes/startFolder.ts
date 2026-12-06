import type { NodeSummary, Prefs } from '../../proto/generated'

/**
 * Where a node opens: the owner's own choice ("Set as start folder"), else the folder its agent
 * is configured to start at, else its user's home folder, else `/`.
 */
export function startPathOf(node: Pick<NodeSummary, 'id' | 'start_path' | 'home_path'>, prefs: Pick<Prefs, 'start_folders'>): string {
  return prefs.start_folders[node.id] || node.start_path || node.home_path || '/'
}
