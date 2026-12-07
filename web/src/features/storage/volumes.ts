import type { NodeSummary, Volume } from '../../proto/generated'

/** A bar turns to the warning color above this share of the volume. */
export const FULL_RATIO = 0.9

export interface Usage {
  used: number
  free: number
  total: number
  /** Used share of the total, 0..1 (0 when the total is unknown). */
  ratio: number
  /** `ratio` as a whole percent. */
  percent: number
  /** Above 90% used. */
  full: boolean
}

function usageFrom(used: number, free: number, total: number): Usage {
  const safeTotal = total > 0 ? total : 0
  const ratio = safeTotal > 0 ? Math.min(1, Math.max(0, used / safeTotal)) : 0
  return { used, free, total: safeTotal, ratio, percent: Math.round(ratio * 100), full: ratio > FULL_RATIO }
}

/** One volume's numbers, as the agent last reported them. */
export function usageOf(v: Pick<Volume, 'used_bytes' | 'free_bytes' | 'total_bytes'>): Usage {
  return usageFrom(v.used_bytes, v.free_bytes, v.total_bytes)
}

/** The sum of several volumes: used, free and total add up; the ratio is of the sums. */
export function totalOf(volumes: ReadonlyArray<Pick<Volume, 'used_bytes' | 'free_bytes' | 'total_bytes'>>): Usage {
  let used = 0
  let free = 0
  let total = 0
  for (const v of volumes) {
    used += v.used_bytes
    free += v.free_bytes
    total += v.total_bytes
  }
  return usageFrom(used, free, total)
}

/** Every volume of every machine, for the summary at the top of the page. */
export function grandTotal(nodes: ReadonlyArray<Pick<NodeSummary, 'volumes'>>): Usage {
  return totalOf(nodes.flatMap((n) => n.volumes))
}

/** Why a machine's numbers may be old, or null when it is online and they are live. */
export function staleReason(n: Pick<NodeSummary, 'online' | 'revoked'>): string | null {
  if (n.revoked) return 'Credential revoked'
  return n.online ? null : 'Offline'
}
