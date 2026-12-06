/**
 * Turns the hub's `TransferJob` into the panel's `Job` fields: titles, status, verification, notes
 * and plain-sentence errors. Pure, so the store and the tests share it.
 */
import { ApiError, describeError } from '../../api/client'
import { baseName } from '../../app/paths'
import type { ErrorBody, TransferItem, TransferJob } from '../../proto/generated'
import type { Job, JobStatus, Verification } from './types'

/** The fields of a `Job` that come from the hub (the store adds the speed and time left). */
export type ServerJobFields = Pick<
  Job,
  | 'kind'
  | 'title'
  | 'node'
  | 'destNode'
  | 'destDir'
  | 'status'
  | 'bytesDone'
  | 'bytesTotal'
  | 'itemsDone'
  | 'itemsTotal'
  | 'itemsFailed'
  | 'itemsSkipped'
  | 'currentItem'
  | 'error'
  | 'createdAt'
  | 'finishedAt'
  | 'canRetry'
  | 'serverId'
  | 'verification'
  | 'waitingFor'
  | 'canPause'
  | 'canResume'
  | 'notes'
>

export const serverJobId = (hubId: string): string => `srv-${hubId}`

const STATUS: Record<TransferJob['state'], JobStatus> = {
  queued: 'queued',
  running: 'running',
  paused: 'paused',
  waiting_node: 'waiting_node',
  needs_answer: 'waiting',
  done: 'done',
  failed: 'failed',
  cancelled: 'cancelled',
}

/** Codes whose message the hub words for the transfer ("node-b has no space left"). */
const HUB_WORDING = new Set<string>([
  'hash_mismatch',
  'stale',
  'permission_denied',
  'no_space',
  'read_only_path',
  'cannot_trash',
  'invalid_request',
  'unsupported',
  'node_offline',
  'io',
  'internal',
])

/** One plain sentence for an error the hub reported. */
export function describeErrorBody(err: ErrorBody): string {
  if (HUB_WORDING.has(err.code) && err.message.trim() !== '') return err.message
  switch (err.code) {
    case 'hash_mismatch':
      return 'A copy arrived different from the original, so it was discarded.'
    case 'stale':
      return 'It kept changing while it was copied.'
    default:
      return describeError(new ApiError(err.code, 0, err.message, err.retry_after_ms))
  }
}

function title(t: TransferJob): string {
  const verb = t.kind === 'move' ? 'Moving' : 'Copying'
  const first = t.items[0]
  if (t.items.length === 1 && first) return `${verb} “${first.name}” to ${t.dest_node}`
  const dir = t.dest_dir === '/' ? '' : baseName(t.dest_dir)
  const what = t.items.length === 0 ? verb : `${verb} ${t.items.length} items`
  return `${what} to ${dir ? `${dir} on ` : ''}${t.dest_node}`
}

function keptNote(item: TransferItem, node: string): string | null {
  const err = item.source_kept
  if (!err) return null
  // Not kept at all: the source was gone before the move could trash it (and isn't in the trash).
  if (err.code === 'not_found') return `“${item.name}” was no longer on ${node} after it was copied, so it wasn't moved to the trash.`
  const head = `Kept “${item.name}” on ${node}: `
  switch (err.code) {
    case 'read_only_path':
      return `${head}it is read-only there.`
    case 'cannot_trash':
      return `${head}it has no trash on its drive.`
    case 'stale':
      return `${head}it changed after it was copied.`
    case 'invalid_request':
      return `${head}some items in it weren't copied.`
    default:
      return `${head}it couldn't be moved to the trash.`
  }
}

function notes(t: TransferJob): string[] {
  const out: string[] = []
  for (const item of t.items) {
    const note = keptNote(item, t.source_node)
    if (note) out.push(note)
  }
  const leftOut = t.items.reduce((n, item) => n + item.left_out, 0)
  if (leftOut === 1) out.push("1 link or special file wasn't copied.")
  else if (leftOut > 1) out.push(`${leftOut} links or special files weren't copied.`)
  return out
}

function hasMismatch(t: TransferJob): boolean {
  if (t.error?.code === 'hash_mismatch') return true
  return t.items.some((i) => i.error?.code === 'hash_mismatch' || i.failures?.some((f) => f.error.code === 'hash_mismatch'))
}

function verification(t: TransferJob): Verification | null {
  if (hasMismatch(t)) return 'mismatch'
  if (t.state === 'done') return t.files_done > 0 ? 'verified' : null
  if (t.state === 'running') {
    if (t.phase === 'checking') return 'checking'
    if (t.phase === 'verifying') return 'verifying'
  }
  return null
}

/** What went wrong, for the line under the job. Null when nothing did. */
function problem(t: TransferJob): string | null {
  if (t.state === 'done') return null
  if (t.error) return describeErrorBody(t.error)
  const many = t.items.length > 1
  for (const item of t.items) {
    if (item.status !== 'failed') continue
    const fail = item.failures?.[0]
    if (item.error) return `${many ? `“${item.name}”: ` : ''}${describeErrorBody(item.error)}`
    if (fail) return `“${fail.rel}”: ${describeErrorBody(fail.error)}`
  }
  return null
}

export function serverJobFields(t: TransferJob): ServerJobFields {
  const status = STATUS[t.state]
  const finished = status === 'done' || status === 'failed' || status === 'cancelled'
  // The total grows while folders are scanned; until then there is nothing to measure against.
  const measured = t.state !== 'queued' && t.phase !== 'scanning'
  return {
    kind: t.kind,
    title: title(t),
    node: t.source_node,
    destNode: t.dest_node,
    destDir: t.dest_dir,
    status,
    bytesDone: t.bytes_done,
    bytesTotal: measured ? t.bytes_total : null,
    itemsDone: t.items.filter((i) => i.status === 'done').length,
    itemsTotal: t.items.length,
    itemsFailed: t.items.filter((i) => i.status === 'failed').length,
    itemsSkipped: t.items.filter((i) => i.status === 'skipped').length,
    currentItem: t.state === 'running' && t.current ? baseName(t.current) || null : null,
    error: problem(t),
    createdAt: t.created_at_ms,
    finishedAt: finished ? (t.finished_at_ms ?? t.updated_at_ms) : null,
    canRetry: t.state === 'failed' || t.state === 'cancelled',
    serverId: t.id,
    verification: verification(t),
    waitingFor: t.state === 'waiting_node' ? (t.waiting_for ?? null) : null,
    canPause: t.state === 'queued' || t.state === 'running' || t.state === 'waiting_node',
    canResume: t.state === 'paused',
    notes: notes(t),
  }
}
