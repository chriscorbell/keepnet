import type { FileEntry, NodeSummary } from '../../proto/generated'
import { pathSegments } from '../../app/paths'

type PermissionNode = Pick<NodeSummary, 'os' | 'read_only_paths'>

/** macOS and Windows filesystems ignore case by default, so their read-only paths do too. */
function ignoresCase(os: string): boolean {
  const o = os.toLowerCase()
  return o === 'macos' || o === 'windows' || o === 'darwin'
}

function isWindows(os: string): boolean {
  return os.toLowerCase() === 'windows'
}

/**
 * The read-only path from the agent's config that covers `path` (the path itself or a parent
 * of it, matched by whole segments), or null.
 */
export function readOnlyRoot(node: PermissionNode, path: string): string | null {
  const fold = ignoresCase(node.os)
  const norm = (p: string) => pathSegments(fold ? p.toLowerCase() : p)
  const target = norm(path)
  for (const root of node.read_only_paths) {
    const segments = norm(root)
    if (segments.length <= target.length && segments.every((s, i) => s === target[i])) return root
  }
  return null
}

/**
 * A read-only path from the agent's config that lies strictly inside `path` (matched by whole
 * segments), or null. Renaming, moving or deleting `path` would change it, so the agent refuses.
 */
export function readOnlyInside(node: PermissionNode, path: string): string | null {
  const fold = ignoresCase(node.os)
  const norm = (p: string) => pathSegments(fold ? p.toLowerCase() : p)
  const target = norm(path)
  for (const root of node.read_only_paths) {
    const segments = norm(root)
    if (segments.length > target.length && target.every((s, i) => s === segments[i])) return root
  }
  return null
}

/** True when the agent refuses writes at or under `path`. */
export function isReadOnlyPath(node: PermissionNode, path: string): boolean {
  return readOnlyRoot(node, path) !== null
}

function nodeBlockReason(node: NodeSummary | undefined): string | null {
  if (!node) return 'Unknown node.'
  if (!node.online) return `${node.name} is offline.`
  if (!node.writable) return `The agent on ${node.name} can't change files. Update it to use file management.`
  return null
}

/**
 * Why writes into the folder `path` on `node` are impossible right now, as a plain sentence, or
 * null when they're allowed: unknown node, offline, an agent without `fs.write`, the Windows
 * drive list (`/`), or a read-only path from the agent's config (matched by whole segments,
 * ignoring case on macOS and Windows nodes).
 */
export function writeBlockReason(node: NodeSummary | undefined, path: string): string | null {
  const base = nodeBlockReason(node)
  if (base || !node) return base
  if (isWindows(node.os) && pathSegments(path).length === 0) return 'Pick a drive first.'
  const root = readOnlyRoot(node, path)
  return root ? `${root} is read-only in ${node.name}'s agent config.` : null
}

/**
 * Why the existing entry can't be changed (renamed, moved away, trashed), or null. Same checks
 * as `writeBlockReason`, plus: a Windows drive isn't a folder you can rename or move, and a
 * folder that contains a read-only path can't be changed either.
 */
export function entryBlockReason(node: NodeSummary | undefined, entry: Pick<FileEntry, 'path' | 'name'>): string | null {
  const base = nodeBlockReason(node)
  if (base || !node) return base
  if (isWindows(node.os) && pathSegments(entry.path).length <= 1) return "A drive can't be changed here."
  const root = readOnlyRoot(node, entry.path)
  if (root) return `${root} is read-only in ${node.name}'s agent config.`
  const inside = readOnlyInside(node, entry.path)
  return inside ? `${entry.name} contains ${inside}, which is read-only in ${node.name}'s agent config.` : null
}
