import { formatSize } from '../../app/format'
import { isActive } from './jobs'
import type { Job } from './types'

/** `8` -> `8 s left`, `125` -> `2 min left`, `4000` -> `1 h 7 min left`. */
export function formatEta(seconds: number): string {
  const s = Math.max(1, Math.round(seconds))
  if (s < 60) return `${s} s left`
  const min = Math.round(s / 60)
  if (min < 60) return `${min} min left`
  const h = Math.floor(min / 60)
  return `${h} h ${min % 60} min left`
}

/** 0..1, or null when the job has no measure of progress yet. */
export function jobFraction(job: Job): number | null {
  if (job.status === 'done') return 1
  if (job.bytesTotal !== null && job.bytesTotal > 0) return Math.min(1, job.bytesDone / job.bytesTotal)
  if (job.bytesTotal === null && job.itemsTotal > 1) return Math.min(1, job.itemsDone / job.itemsTotal)
  if (job.itemsTotal > 0 && job.bytesTotal === 0) return Math.min(1, job.itemsDone / job.itemsTotal)
  return null
}

/** Share of all active jobs' work that is done, for the collapsed pill. */
export function overallPercent(jobs: readonly Job[]): number | null {
  const active = jobs.filter(isActive)
  const withBytes = active.filter((j) => j.bytesTotal !== null && j.bytesTotal > 0)
  if (withBytes.length > 0) {
    const total = withBytes.reduce((a, j) => a + (j.bytesTotal ?? 0), 0)
    const done = withBytes.reduce((a, j) => a + Math.min(j.bytesDone, j.bytesTotal ?? 0), 0)
    return Math.floor((done / total) * 100)
  }
  const fractions = active.map(jobFraction).filter((f): f is number => f !== null)
  if (fractions.length === 0) return null
  return Math.floor((fractions.reduce((a, f) => a + f, 0) / fractions.length) * 100)
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`

/** The grey line under a job's title. */
export function jobDetail(job: Job): string {
  const parts: string[] = []
  switch (job.status) {
    case 'queued':
      return 'Waiting to start…'
    case 'waiting':
      return 'Waiting for your answer…'
    case 'waiting_node':
      return `Waiting for ${job.waitingFor ?? 'a node'} to come back online`
    case 'paused':
      return job.bytesTotal ? `Paused · ${formatSize(job.bytesDone)} of ${formatSize(job.bytesTotal)}` : 'Paused'
    case 'running': {
      if (job.bytesTotal !== null && job.bytesTotal > 0) {
        parts.push(`${formatSize(job.bytesDone)} of ${formatSize(job.bytesTotal)}`)
        if (job.speedBps !== null && job.speedBps > 0) parts.push(`${formatSize(job.speedBps)}/s`)
        if (job.etaSeconds !== null) parts.push(formatEta(job.etaSeconds))
        if (job.itemsTotal > 1) parts.push(`${job.itemsDone} of ${job.itemsTotal} items`)
      } else {
        parts.push(`${job.itemsDone} of ${plural(job.itemsTotal, 'item', 'items')}`)
      }
      break
    }
    case 'done':
      parts.push(plural(job.itemsTotal, 'item', 'items'))
      if (job.bytesTotal) parts.push(formatSize(job.bytesTotal))
      if (job.itemsSkipped > 0) parts.push(`${job.itemsSkipped} skipped`)
      return parts.join(' · ')
    case 'failed':
    case 'cancelled':
      parts.push(job.status === 'cancelled' ? 'Cancelled' : 'Stopped')
      parts.push(`${job.itemsDone} of ${plural(job.itemsTotal, 'item', 'items')} done`)
      if (job.itemsFailed > 0) parts.push(`${job.itemsFailed} failed`)
      if (job.itemsSkipped > 0) parts.push(`${job.itemsSkipped} skipped`)
      return parts.join(' · ')
  }
  if (job.itemsFailed > 0) parts.push(`${job.itemsFailed} failed`)
  if (job.itemsSkipped > 0) parts.push(`${job.itemsSkipped} skipped`)
  return parts.join(' · ')
}

/** The line about checking the copy, or null when the job has none. */
export function verificationText(v: Job['verification']): string | null {
  switch (v) {
    case 'checking':
      return 'Checking what was already copied…'
    case 'verifying':
      return 'Verifying…'
    case 'verified':
      return 'Verified'
    case 'mismatch':
      return 'Hash mismatch'
    default:
      return null
  }
}
