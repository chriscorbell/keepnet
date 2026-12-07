import type { ConflictResolver } from '../fileops/conflictTypes'
import type { TransferStore } from '../transfers/types'
import { startCollected } from './start'
import { gatherFromDataTransfer } from './traverse'

export interface DropFilesDeps {
  store: TransferStore
  resolveConflict: ConflictResolver
  notices: { error(message: string): void }
}

/**
 * Uploads what a drop from the desktop holds into `dir` on `node`: reads every dropped item now (the
 * browser empties the DataTransfer when the handler returns), then starts the upload.
 */
export function uploadDropped(dt: DataTransfer, target: { node: string; dir: string }, deps: DropFilesDeps): void {
  const gathered = gatherFromDataTransfer(dt)
  const { node, dir } = target
  const { store, resolveConflict, notices } = deps
  void gathered.then(
    (collected) => startCollected({ node, dir, collected, store, resolveConflict, notices }),
    () => notices.error("Couldn't read what was dropped. Try again, or use the Upload button."),
  )
}
