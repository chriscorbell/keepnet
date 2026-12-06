import { useState } from 'react'
import {
  ChevronDown,
  ChevronUp,
  CircleAlert,
  CircleCheck,
  Copy,
  FolderInput,
  Pause,
  Play,
  RotateCcw,
  ShieldAlert,
  ShieldCheck,
  ShieldEllipsis,
  Upload,
  WifiOff,
  X,
} from 'lucide-react'
import { isActive, isFinished } from './jobs'
import { jobDetail, jobFraction, overallPercent, verificationText } from './format'
import { useTransfers } from './TransferProvider'
import type { Job, JobKind, Verification } from './types'
import './transfers.css'

const KIND_ICON: Record<JobKind, typeof Upload> = { upload: Upload, copy: Copy, move: FolderInput }

const VERIFY_ICON: Record<Verification, typeof ShieldCheck> = {
  checking: ShieldEllipsis,
  verifying: ShieldEllipsis,
  verified: ShieldCheck,
  mismatch: ShieldAlert,
}

interface RowActions {
  onCancel: () => void
  onRetry: () => void
  onPause: () => void
  onResume: () => void
  onDismiss: () => void
}

function JobRow({ job, onCancel, onRetry, onPause, onResume, onDismiss }: { job: Job } & RowActions) {
  const Icon =
    job.status === 'done' ? CircleCheck : job.status === 'failed' ? CircleAlert : job.status === 'waiting_node' ? WifiOff : KIND_ICON[job.kind]
  const VerifyIcon = job.verification ? VERIFY_ICON[job.verification] : null
  const verifyText = verificationText(job.verification)
  const fraction = jobFraction(job)
  const active = isActive(job)
  const indeterminate = active && fraction === null && job.status === 'running'
  const pct = fraction === null ? undefined : Math.round(fraction * 100)
  return (
    <li
      className={`transfer is-${job.status}`}
      data-testid="transfer-job"
      data-job-status={job.status}
      data-verification={job.verification ?? undefined}
    >
      <Icon size={16} aria-hidden="true" className="transfer-icon" />
      <div className="transfer-main">
        <div className="transfer-title" title={job.title}>
          {job.title}
        </div>
        {(active || job.status === 'done') && (
          <div
            className={`transfer-bar${indeterminate ? ' is-indeterminate' : ''}`}
            role="progressbar"
            aria-label={job.title}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={indeterminate ? undefined : pct}
          >
            <div className="transfer-fill" style={indeterminate ? undefined : { width: `${pct ?? 0}%` }} />
          </div>
        )}
        <div className="transfer-detail">{jobDetail(job)}</div>
        {VerifyIcon && verifyText && (
          <div className={`transfer-verify is-${job.verification}`}>
            <VerifyIcon size={13} aria-hidden="true" />
            <span>{verifyText}</span>
          </div>
        )}
        {active && job.currentItem && (
          <div className="transfer-current" title={job.currentItem}>
            {job.currentItem}
          </div>
        )}
        {job.error && <div className="transfer-error">{job.error}</div>}
        {job.notes.map((note) => (
          <div key={note} className="transfer-note">
            {note}
          </div>
        ))}
      </div>
      <div className="transfer-actions">
        {job.canPause && (
          <button type="button" className="icon-btn" aria-label={`Pause ${job.title}`} title="Pause" onClick={onPause}>
            <Pause size={15} aria-hidden="true" />
          </button>
        )}
        {job.canResume && (
          <button type="button" className="icon-btn" aria-label={`Resume ${job.title}`} title="Resume" onClick={onResume}>
            <Play size={15} aria-hidden="true" />
          </button>
        )}
        {job.canRetry && (
          <button type="button" className="icon-btn" aria-label={`Retry ${job.title}`} title="Retry" onClick={onRetry}>
            <RotateCcw size={15} aria-hidden="true" />
          </button>
        )}
        {active ? (
          <button type="button" className="icon-btn" aria-label={`Cancel ${job.title}`} title="Cancel" onClick={onCancel}>
            <X size={15} aria-hidden="true" />
          </button>
        ) : (
          <button type="button" className="icon-btn" aria-label={`Dismiss ${job.title}`} title="Dismiss" onClick={onDismiss}>
            <X size={15} aria-hidden="true" />
          </button>
        )}
      </div>
    </li>
  )
}

/** Floating list of uploads and copies. Opens when a job starts; collapses to a pill. */
export function TransferPanel() {
  const { jobs, store } = useTransfers()
  const [collapsed, setCollapsed] = useState(false)
  // A new unfinished job opens the panel (adjusting state while rendering, not in an effect). The
  // hub's history, listed after a reload, doesn't: when it's all that's there the panel starts
  // collapsed.
  const newest = jobs[0] ?? null
  const [seenNewest, setSeenNewest] = useState<string | null>(null)
  if ((newest?.id ?? null) !== seenNewest) {
    setSeenNewest(newest?.id ?? null)
    if (newest !== null && isActive(newest)) setCollapsed(false)
    else if (newest !== null && seenNewest === null && newest.serverId !== null) setCollapsed(true)
  }
  // Only jobs that finish while the page is open are announced, not the history: hub jobs that
  // were already finished when the panel first saw them. (Kept in a set that only grows.)
  const [history] = useState(() => ({ known: new Set<string>(), finished: new Set<string>() }))
  for (const j of jobs) {
    if (history.known.has(j.id)) continue
    history.known.add(j.id)
    if (j.serverId !== null && isFinished(j)) history.finished.add(j.id)
  }

  if (jobs.length === 0) return null

  const active = jobs.filter(isActive)
  const finished = jobs.filter(isFinished)
  const lastFinished = finished
    .filter((j) => !history.finished.has(j.id))
    .reduce<Job | null>((a, j) => (a === null || (j.finishedAt ?? 0) > (a.finishedAt ?? 0) ? j : a), null)
  const announcement = lastFinished
    ? `${lastFinished.status === 'done' ? 'Finished' : lastFinished.status === 'cancelled' ? 'Cancelled' : 'Failed'}: ${lastFinished.title}`
    : ''

  const pct = overallPercent(jobs)
  const pillText =
    active.length > 0
      ? `${active.length} ${active.length === 1 ? 'transfer' : 'transfers'}${pct === null ? '' : ` · ${pct}%`}`
      : `${jobs.length} ${jobs.length === 1 ? 'transfer' : 'transfers'} finished`

  return (
    <section className={`transfers${collapsed ? ' is-collapsed' : ''}`} role="region" aria-label="Transfers">
      <div className="visually-hidden" role="status" aria-live="polite">
        {announcement}
      </div>
      {collapsed ? (
        <button type="button" className="transfers-pill" aria-expanded="false" onClick={() => setCollapsed(false)}>
          <Upload size={15} aria-hidden="true" />
          <span>{pillText}</span>
          <ChevronUp size={15} aria-hidden="true" />
        </button>
      ) : (
        <>
          <header className="transfers-head">
            <h2>{active.length > 0 ? pillText : 'Transfers'}</h2>
            {finished.length > 0 && (
              <button type="button" className="btn btn-ghost btn-sm" onClick={() => store.clearFinished()}>
                Clear finished
              </button>
            )}
            <button type="button" className="icon-btn" aria-label="Collapse transfers" aria-expanded="true" title="Collapse" onClick={() => setCollapsed(true)}>
              <ChevronDown size={16} aria-hidden="true" />
            </button>
          </header>
          <ul className="transfers-list">
            {jobs.map((job) => (
              <JobRow
                key={job.id}
                job={job}
                onCancel={() => store.cancel(job.id)}
                onRetry={() => store.retry(job.id)}
                onPause={() => store.pause(job.id)}
                onResume={() => store.resume(job.id)}
                onDismiss={() => store.remove(job.id)}
              />
            ))}
          </ul>
        </>
      )}
    </section>
  )
}
