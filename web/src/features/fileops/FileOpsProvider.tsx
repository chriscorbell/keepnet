// STUB (owner: W2a). Final exports and signatures; W2a replaces the bodies.
import type { ReactNode } from 'react'
import type { ConflictResolver } from './conflictTypes'

/** Mounts the conflict dialog, the confirm dialog and the notices; inside TransferProvider. */
export function FileOpsProvider({ children }: { children: ReactNode }) {
  return <>{children}</>
}

/** Shows the conflict dialog (replace / keep both / skip, "apply to all"). */
export function useConflictResolver(): ConflictResolver {
  return async () => ({ mode: 'cancel' })
}

/** Short messages at the bottom of the window. Errors stay until dismissed. */
export function useNotices(): { error(message: string): void; info(message: string): void } {
  return { error: () => undefined, info: () => undefined }
}

/** A modal yes/no question; resolves true when confirmed. */
export function useConfirm(): (q: { title: string; body: string; confirmLabel: string; danger?: boolean }) => Promise<boolean> {
  return async () => false
}
