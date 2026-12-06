/**
 * Where the app keeps track of work that would be lost by leaving: a text edit that isn't saved
 * (an editor registers itself while it is dirty) and, through `addLeaveBlocker`, anything else
 * that should make the browser ask before the page closes (uploads and transfers in flight).
 *
 * In-app navigation (`navigate()` and the browser's back button, see location.ts) asks first
 * when an edit is registered, through the asker the app installs with `setDiscardAsker`.
 */

export interface UnsavedEdit {
  node: string
  path: string
  /** The file's name, for the question. */
  name: string
}

const edits = new Set<UnsavedEdit>()
let asker: ((edit: UnsavedEdit) => Promise<boolean>) | null = null

/** Marks `edit` as unsaved until the returned function is called. */
export function registerUnsavedEdit(edit: UnsavedEdit): () => void {
  const mine = { ...edit }
  edits.add(mine)
  return () => {
    edits.delete(mine)
  }
}

/** The unsaved edit, if there is one. */
export function currentUnsavedEdit(): UnsavedEdit | null {
  for (const edit of edits) return edit
  return null
}

/** True when the unsaved edit is in `node` and inside (or is) one of `items`, so changing those items would lose it. */
export function editWithin(node: string, items: ReadonlyArray<{ path: string }>): boolean {
  const edit = currentUnsavedEdit()
  if (!edit || edit.node !== node) return false
  return items.some((item) => edit.path === item.path || edit.path.startsWith(item.path.endsWith('/') ? item.path : `${item.path}/`))
}

/** Installs the function that asks "discard unsaved changes?". Returns a function that removes it. */
export function setDiscardAsker(fn: (edit: UnsavedEdit) => Promise<boolean>): () => void {
  asker = fn
  return () => {
    if (asker === fn) asker = null
  }
}

let asking: Promise<boolean> | null = null

/**
 * Resolves true when nothing is unsaved or the user agreed to throw it away. Callers that ask
 * while the question is already open share that one dialog.
 */
export async function confirmDiscardEdits(): Promise<boolean> {
  const edit = currentUnsavedEdit()
  if (!edit || !asker) return true
  asking ??= asker(edit).finally(() => {
    asking = null
  })
  return asking
}

const blockers = new Set<() => boolean>()
let warning = false

function onBeforeUnload(e: BeforeUnloadEvent): void {
  for (const active of blockers) {
    if (active()) {
      e.preventDefault()
      // Older browsers want a return value too.
      e.returnValue = ''
      return
    }
  }
}

/**
 * Makes the browser ask before the page closes or reloads while `isActive()` is true.
 * Returns a function that removes the blocker.
 */
export function addLeaveBlocker(isActive: () => boolean): () => void {
  blockers.add(isActive)
  if (!warning && typeof window !== 'undefined') {
    warning = true
    window.addEventListener('beforeunload', onBeforeUnload)
  }
  return () => {
    blockers.delete(isActive)
  }
}
