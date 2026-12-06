import { CircleAlert, Info, X } from 'lucide-react'
import { useEffect, useRef, useState, type FocusEvent } from 'react'
import { UNDO_NOTICE_MS } from './undo'
import './fileops.css'

/** A button on a notice, such as Undo. The notice goes away once `run` finishes. */
export interface NoticeAction {
  label: string
  run(): void | Promise<void>
}

export interface NoticeOptions {
  /** A button next to the message. Only one notice with an action is on screen at a time: a new one replaces the old. */
  action?: NoticeAction
  /** How long an info notice stays, in ms. Default 5 s, or 8 s with an action. Errors stay until dismissed. */
  durationMs?: number
}

export interface Notice {
  id: number
  kind: 'error' | 'info'
  message: string
  action?: NoticeAction
  durationMs?: number
}

/** How long an info notice stays before it fades. Errors stay until dismissed. */
export const INFO_NOTICE_MS = 5000

function NoticeItem({ notice, onDismiss }: { notice: Notice; onDismiss(id: number): void }) {
  const { id, kind, action } = notice
  const [hovered, setHovered] = useState(false)
  const [focused, setFocused] = useState(false)
  const [running, setRunning] = useState(false)
  const started = useRef(false)
  const remaining = useRef(notice.durationMs ?? (action ? UNDO_NOTICE_MS : INFO_NOTICE_MS))
  const paused = hovered || focused || running

  // The timer runs only while nobody is pointing at or tabbing into the notice; the time left carries over.
  useEffect(() => {
    if (kind !== 'info' || paused) return
    const begin = Date.now()
    const timer = window.setTimeout(() => onDismiss(id), remaining.current)
    return () => {
      window.clearTimeout(timer)
      remaining.current = Math.max(0, remaining.current - (Date.now() - begin))
    }
  }, [id, kind, paused, onDismiss])

  const leave = (e: FocusEvent<HTMLElement>) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setFocused(false)
  }

  async function runAction() {
    if (!action || started.current) return
    started.current = true
    setRunning(true)
    try {
      await action.run()
    } catch (e) {
      // The action reports its own failures; a stray throw only needs to leave the notice unstuck.
      console.error(e)
    } finally {
      onDismiss(id)
    }
  }

  return (
    <div
      className={`notice notice-${kind}${action ? ' has-action' : ''}`}
      role={kind === 'error' ? 'alert' : 'status'}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={leave}
    >
      {kind === 'error' ? <CircleAlert size={16} aria-hidden /> : <Info size={16} aria-hidden />}
      <span className="notice-message">{notice.message}</span>
      {action && (
        <button type="button" className="notice-action" disabled={running} onClick={() => void runAction()}>
          {action.label}
        </button>
      )}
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
