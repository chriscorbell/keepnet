/** A counting semaphore: at most `limit` holders at a time, the rest wait in order. */
export interface Limiter {
  /** Resolves with a release function once a slot is free; rejects with an AbortError if `signal` aborts first. */
  acquire(signal?: AbortSignal): Promise<() => void>
}

export function createLimiter(limit: number): Limiter {
  let active = 0
  const waiting: Array<() => void> = []
  const release = () => {
    active--
    waiting.shift()?.()
  }
  return {
    acquire(signal) {
      return new Promise<() => void>((resolve, reject) => {
        if (signal?.aborted) return reject(new DOMException('Aborted', 'AbortError'))
        const grant = () => {
          signal?.removeEventListener('abort', onAbort)
          active++
          let released = false
          resolve(() => {
            if (released) return
            released = true
            release()
          })
        }
        const onAbort = () => {
          const i = waiting.indexOf(grant)
          if (i !== -1) waiting.splice(i, 1)
          reject(new DOMException('Aborted', 'AbortError'))
        }
        if (active < limit) return grant()
        waiting.push(grant)
        signal?.addEventListener('abort', onAbort, { once: true })
      })
    },
  }
}
