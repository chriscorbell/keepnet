import { CircleAlert, Info, X } from 'lucide-react'
import { useEffect } from 'react'
import './fileops.css'

export interface Notice {
  id: number
  kind: 'error' | 'info'
  message: string
}

/** How long an info notice stays before it fades. Errors stay until dismissed. */
export const INFO_NOTICE_MS = 5000

function NoticeItem({ notice, onDismiss }: { notice: Notice; onDismiss(id: number): void }) {
  const { id, kind } = notice
  useEffect(() => {
    if (kind !== 'info') return
    const timer = window.setTimeout(() => onDismiss(id), INFO_NOTICE_MS)
    return () => window.clearTimeout(timer)
  }, [id, kind, onDismiss])

  return (
    <div className={`notice notice-${kind}`} role={kind === 'error' ? 'alert' : 'status'}>
      {kind === 'error' ? <CircleAlert size={16} aria-hidden /> : <Info size={16} aria-hidden />}
      <span className="notice-message">{notice.message}</span>
      <button type="button" className="notice-close" aria-label="Dismiss" onClick={() => onDismiss(id)}>
        <X size={14} aria-hidden />
      </button>
    </div>
  )
}

/** Bottom-left, so the transfer panel at the bottom right stays visible. */
export function NoticeStack({ notices, onDismiss }: { notices: readonly Notice[]; onDismiss(id: number): void }) {
  if (notices.length === 0) return null
  return (
    <div className="notice-stack">
      {notices.map((n) => (
        <NoticeItem key={n.id} notice={n} onDismiss={onDismiss} />
      ))}
    </div>
  )
}
