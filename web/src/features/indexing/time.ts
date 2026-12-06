/** "5 min ago" or "in 12 min"; `—` when unknown. Accepts times on both sides of `now`. */
export function formatWhen(ms: number | null | undefined, now: number): string {
  if (ms === null || ms === undefined) return '—'
  const diff = ms - now
  const abs = Math.abs(diff)
  if (abs < 45_000) return diff > 0 ? 'in a moment' : 'just now'
  const text = formatSpan(abs)
  return diff > 0 ? `in ${text}` : `${text} ago`
}

/** A span as one or two units: `45 s`, `12 min`, `3 h 5 min`, `2 d`. */
export function formatSpan(ms: number): string {
  const sec = Math.max(0, Math.round(ms / 1000))
  if (sec < 60) return `${sec} s`
  const min = Math.round(sec / 60)
  if (min < 60) return `${min} min`
  const hours = Math.floor(min / 60)
  if (hours < 24) {
    const rest = min % 60
    return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`
  }
  const days = Math.floor(hours / 24)
  const restHours = hours % 24
  return restHours === 0 ? `${days} d` : `${days} d ${restHours} h`
}
