import { readStorage, writeStorage } from '../../app/storage'

const KEY = 'keepnet:side-open'

/** Which machines the owner opened or closed in the sidebar, by node name. A convenience; it only lives in this browser. */
export function readExpanded(): Record<string, boolean> {
  const raw = readStorage(KEY)
  if (!raw) return {}
  try {
    const parsed: unknown = JSON.parse(raw)
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return {}
    const out: Record<string, boolean> = {}
    for (const [name, value] of Object.entries(parsed)) if (typeof value === 'boolean') out[name] = value
    return out
  } catch {
    return {}
  }
}

export function writeExpanded(state: Record<string, boolean>): void {
  writeStorage(KEY, JSON.stringify(state))
}
