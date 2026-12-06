// STUB (owner: W2a).
import type { ConflictChoiceMode, ConflictInfo, ConflictResolver } from './conflictTypes'

/**
 * Wraps a resolver for one batch: once the user ticks "apply to all", later conflicts in the
 * batch get the same answer without asking. `cancel` stops the batch.
 */
export function createConflictPolicy(resolver: ConflictResolver): (info: ConflictInfo) => Promise<ConflictChoiceMode | 'cancel'> {
  return async (info) => {
    const c = await resolver(info)
    return c.mode
  }
}
