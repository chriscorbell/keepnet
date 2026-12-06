// STUB (owner: W2a).
import type { NodeSummary } from '../../proto/generated'

/**
 * Why writes into or at `path` on `node` are impossible right now, as a plain sentence, or null
 * when they're allowed: unknown node, offline, an agent without `fs.write`, the Windows drive
 * list (`/`), or a read-only path from the agent's config (matched by whole segments, ignoring
 * case on macOS and Windows nodes).
 */
export function writeBlockReason(node: NodeSummary | undefined, path: string): string | null {
  if (!node) return 'Unknown node.'
  void path
  return null
}
