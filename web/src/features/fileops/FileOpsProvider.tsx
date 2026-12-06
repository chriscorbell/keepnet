import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { setDiscardAsker } from '../../app/unsaved'
import { ConfirmDialog, type ConfirmQuestion } from './ConfirmDialog'
import { ConflictDialog } from './ConflictDialog'
import { DropChip } from './DropChip'
import type { ConflictChoice, ConflictInfo, ConflictResolver } from './conflictTypes'
import { NoticeStack, type Notice, type NoticeOptions } from './Notices'
import { ServerConflicts } from './ServerConflicts'

type Confirm = (q: ConfirmQuestion) => Promise<boolean>
/** `info` takes an optional action (an Undo button); one notice with an action at a time. */
type Notices = { error(message: string): void; info(message: string, opts?: NoticeOptions): void }

interface Value {
  resolver: ConflictResolver
  notices: Notices
  confirm: Confirm
}

type Pending =
  | { id: number; kind: 'conflict'; info: ConflictInfo; resolve(choice: ConflictChoice): void }
  | { id: number; kind: 'confirm'; question: ConfirmQuestion; resolve(yes: boolean): void }

/** Without a provider (a component test, say) nothing is asked: conflicts cancel and confirmations say no. */
const fallback: Value = {
  resolver: async () => ({ mode: 'cancel' }),
  notices: { error: () => undefined, info: () => undefined },
  confirm: async () => false,
}

const Ctx = createContext<Value>(fallback)

const MAX_NOTICES = 4
let nextId = 1

/** Mounts the conflict dialog, the confirm dialog, the notices, the drag hint and the hub-job conflict questions; inside TransferProvider. */
export function FileOpsProvider({ children }: { children: ReactNode }) {
  // One dialog at a time: later questions wait in line.
  const [queue, setQueue] = useState<Pending[]>([])
  const [notices, setNotices] = useState<Notice[]>([])

  const enqueue = useCallback((pending: Pending) => setQueue((q) => [...q, pending]), [])
  const done = useCallback((id: number) => setQueue((q) => q.filter((p) => p.id !== id)), [])

  const value = useMemo<Value>(() => {
    const push = (kind: Notice['kind'], message: string, opts?: NoticeOptions) =>
      setNotices((list) =>
        [
          // A new notice with an action takes the place of the old one: its action is no longer offered.
          ...(opts?.action ? list.filter((n) => !n.action) : list),
          { id: nextId++, kind, message, action: opts?.action, durationMs: opts?.durationMs },
        ].slice(-MAX_NOTICES),
      )
    return {
      resolver: (info, signal) =>
        new Promise<ConflictChoice>((resolve) => {
          if (signal?.aborted) return resolve({ mode: 'cancel' })
          const id = nextId++
          enqueue({ id, kind: 'conflict', info, resolve })
          // The job was cancelled while this question waited: take it off the screen (or out of the line).
          signal?.addEventListener(
            'abort',
            () => {
              done(id)
              resolve({ mode: 'cancel' })
            },
            { once: true },
          )
        }),
      confirm: (question) =>
        new Promise<boolean>((resolve) => {
          enqueue({ id: nextId++, kind: 'confirm', question, resolve })
        }),
      notices: { error: (m) => push('error', m), info: (m, opts) => push('info', m, opts) },
    }
  }, [enqueue, done])

  // Leaving a text file with unsaved edits (a link, the back button) asks through this dialog.
  const { confirm } = value
  useEffect(
    () =>
      setDiscardAsker((edit) =>
        confirm({
          title: 'Discard unsaved changes?',
          body: `Your edits to ${edit.name} haven't been saved.`,
          confirmLabel: 'Discard changes',
          danger: true,
        }),
      ),
    [confirm],
  )

  const dismiss = useCallback((id: number) => setNotices((list) => list.filter((n) => n.id !== id)), [])
  const current = queue[0]

  return (
    <Ctx.Provider value={value}>
      {children}
      <ServerConflicts />
      <DropChip />
      {current?.kind === 'conflict' && (
        <ConflictDialog
          key={current.id}
          info={current.info}
          onChoose={(choice) => {
            done(current.id)
            current.resolve(choice)
          }}
        />
      )}
      {current?.kind === 'confirm' && (
        <ConfirmDialog
          key={current.id}
          question={current.question}
          onAnswer={(yes) => {
            done(current.id)
            current.resolve(yes)
          }}
        />
      )}
      <NoticeStack notices={notices} onDismiss={dismiss} />
    </Ctx.Provider>
  )
}

/** Shows the conflict dialog (replace / keep both / skip, "apply to all"). */
export function useConflictResolver(): ConflictResolver {
  return useContext(Ctx).resolver
}

/** Short messages at the bottom of the window. Errors stay until dismissed. */
export function useNotices(): Notices {
  return useContext(Ctx).notices
}

/** A modal yes/no question; resolves true when confirmed. */
export function useConfirm(): Confirm {
  return useContext(Ctx).confirm
}
