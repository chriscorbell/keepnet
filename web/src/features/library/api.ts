// STUB (owner: W3). Final signatures; W3 replaces the bodies and adds the rest of the API.
import type { RecentAction } from '../../proto/generated'

/** Fire-and-forget: remember that a file was opened, previewed or downloaded through Keepnet. */
export function recordRecent(node: string, path: string, action: RecentAction): void {
  void node
  void path
  void action
}
