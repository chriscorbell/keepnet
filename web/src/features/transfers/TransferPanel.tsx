import { useState } from 'react'
import { ChevronDown, ChevronUp, CircleAlert, CircleCheck, Copy, FolderInput, RotateCcw, Upload, X } from 'lucide-react'
import { isActive, isFinished } from './jobs'
import { jobDetail, jobFraction, overallPercent } from './format'
import { useTransfers } from './TransferProvider'
import type { Job, JobKind } from './types'
import './transfers.css'

const KIND_ICON: Record<JobKind, typeof Upload> = { upload: Upload, copy: Copy, move: FolderInput }

function JobRow({ job, onCancel, onRetry, onDismiss }: { job: Job; onCancel: () => void; onRetry: () => void; onDismiss: () => void }) {
  const Icon = job.status === 'done' ? CircleCheck : job.status === 'failed' ? CircleAlert : KIND_ICON[job.kind]
  const fraction = jobFraction(job)
  const active = isActive(job)
  const indeterminate = active && fraction === null && job.status === 'running'
  const pct = fraction === null ? undefined : Math.round(fraction * 100)
  return (
    <li className={`transfer is-${job.status}`} data-testid="transfer-job">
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
        {active && job.currentItem && (
          <div className="transfer-current" title={job.currentItem}>
            {job.currentItem}
          </div>
        )}
        {job.error && <div className="transfer-error">{job.error}</div>}
      </div>
      <div className="transfer-actions">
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
  // A new job opens the panel (adjusting state while rendering, not in an effect).
  const newest = jobs[0]?.id ?? null
  const [seenNewest, setSeenNewest] = useState(newest)
  if (newest !== seenNewest) {
    setSeenNewest(newest)
    if (newest !== null) setCollapsed(false)
  }

  if (jobs.length === 0) return null

  const active = jobs.filter(isActive)
  const finished = jobs.filter(isFinished)
  const lastFinished = finished.reduce<Job | null>((a, j) => (a === null || (j.finishedAt ?? 0) > (a.finishedAt ?? 0) ? j : a), null)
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
              <JobRow key={job.id} job={job} onCancel={() => store.cancel(job.id)} onRetry={() => store.retry(job.id)} onDismiss={() => store.remove(job.id)} />
            ))}
          </ul>
        </>
      )}
    </section>
  )
}
