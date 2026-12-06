import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { stemRange } from './newFolder'

interface Props {
  /** The current name; the input starts with it, stem selected. */
  name: string
  isDir: boolean
  /** Why the last attempt failed. Shown next to the input; the input stays open. */
  error: string | null
  /** Resolves true when the rename went through (the field is about to go away), false when it was refused (see `error`). */
  onCommit: (name: string) => Promise<boolean>
  onCancel: () => void
}

/**
 * An inline rename field. Enter commits, Escape cancels, and leaving the field cancels when
 * nothing changed (or the name was already refused) and commits when something did.
 */
export function RenameInput({ name, isDir, error, onCommit, onCancel }: Props) {
  const ref = useRef<HTMLInputElement>(null)
  const [value, setValue] = useState(name)
  const busy = useRef(false)
  const lastTried = useRef<string | null>(null)
  const done = useRef(false)

  useEffect(() => {
    const el = ref.current
    if (!el) return
    el.focus({ preventScroll: true })
    const [from, to] = stemRange(name, isDir)
    el.setSelectionRange(from, to)
    // Only on mount: later renders must not reset what's being typed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const commit = async (next: string) => {
    if (busy.current || done.current) return
    busy.current = true
    lastTried.current = next
    try {
      if (await onCommit(next)) done.current = true
    } finally {
      busy.current = false
    }
  }

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    // The list's own shortcuts (arrows, Space, Delete) must not see keys meant for the text.
    e.stopPropagation()
    if (e.key === 'Enter') {
      e.preventDefault()
      void commit(value)
    } else if (e.key === 'Escape') {
      e.preventDefault()
      onCancel()
    }
  }

  const onBlur = () => {
    if (busy.current || done.current) return
    // Unchanged, or the same refused value as last time: nothing new to try, so close the field.
    if (value === name || value === lastTried.current) onCancel()
    else void commit(value)
  }

  return (
    <span className="rename">
      <input
        ref={ref}
        className="rename-input"
        type="text"
        value={value}
        aria-label={`New name for ${name}`}
        aria-invalid={error !== null}
        aria-describedby={error ? 'rename-error' : undefined}
        spellCheck={false}
        autoComplete="off"
        autoCapitalize="off"
        draggable={false}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={onBlur}
        onClick={(e) => e.stopPropagation()}
        onDoubleClick={(e) => e.stopPropagation()}
      />
      {error && (
        <span id="rename-error" className="rename-error" role="alert">
          {error}
        </span>
      )}
    </span>
  )
}
