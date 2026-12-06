import type { AuditQuery } from '../../proto/generated'

export type ActionGroup = 'all' | 'file' | 'trash' | 'auth' | 'node'
export type ResultFilter = 'all' | 'ok' | 'error'

export interface ActivityFilters {
  group: ActionGroup
  /** A node name, or '' for every node. */
  node: string
  result: ResultFilter
  /** Free text (already debounced by the caller). */
  text: string
}

export const NO_FILTERS: ActivityFilters = { group: 'all', node: '', result: 'all', text: '' }

export const PAGE_SIZE = 50

export const GROUP_LABEL: Record<ActionGroup, string> = {
  all: 'All activity',
  file: 'File changes',
  // The hub filters by one exact action or one prefix: `trash.` covers emptying and automatic purges.
  // Trashing, restoring and permanent deletes of single items are `file.*`, under "File changes".
  trash: 'Trash emptied',
  auth: 'Sign-ins',
  node: 'Nodes',
}

/** The query for one page: `before` is the id of the last entry already shown. */
export function buildQuery(f: ActivityFilters, before?: number): AuditQuery {
  const query: AuditQuery = { limit: PAGE_SIZE }
  if (f.group !== 'all') query.action = `${f.group}.`
  if (f.node) query.node = f.node
  if (f.result !== 'all') query.result = f.result
  const text = f.text.trim()
  if (text) query.q = text
  if (before !== undefined) query.before = before
  return query
}

const LABELS: Record<string, string> = {
  'file.upload': 'Uploaded',
  'file.edit': 'Edited',
  'file.mkdir': 'Created folder',
  'file.rename': 'Renamed',
  'file.copy': 'Copied',
  'file.move': 'Moved',
  'file.trash': 'Moved to trash',
  'file.delete': 'Deleted',
  'file.restore': 'Restored',
  'file.purge': 'Deleted forever',
  'trash.empty': 'Emptied trash',
  'trash.auto_purge': 'Trash purged automatically',
  'auth.login': 'Signed in',
  'auth.login_failed': 'Sign-in failed',
  'auth.logout': 'Signed out',
  'auth.setup': 'Account created',
  'node.enrolled': 'Node joined',
  'node.revoked': 'Node revoked',
  'node.renamed': 'Node renamed',
  'node.deleted': 'Node removed',
}

/** A readable name for an audit action; unknown actions keep their dotted name. */
export function actionLabel(action: string): string {
  return LABELS[action] ?? action
}

/** Splits a `node:/path` target. Anything else (a user name, a node name) is not a location. */
export function parseLocation(target: string): { node: string; path: string } | null {
  const m = /^([^:/]+):(\/.*)$/.exec(target)
  return m ? { node: m[1]!, path: m[2]! } : null
}
