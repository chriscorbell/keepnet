/**
 * Pure helpers for reading a file in Range chunks and decoding it as UTF-8.
 * No DOM or CodeMirror here, so they are easy to test.
 */

export interface ContentRange {
  start: number
  /** Last byte position, inclusive. */
  end: number
  /** Total size, or `null` when the server answered `*`. */
  total: number | null
}

/** Parses `bytes 0-524287/5242880` (total may be `*`). Returns null for anything else. */
export function parseContentRange(header: string | null | undefined): ContentRange | null {
  if (!header) return null
  const m = /^\s*bytes\s+(\d+)-(\d+)\/(\d+|\*)\s*$/i.exec(header)
  if (!m) return null
  const start = Number(m[1])
  const end = Number(m[2])
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || end < start) return null
  return { start, end, total: m[3] === '*' ? null : Number(m[3]) }
}

/** Parses the total out of an unsatisfiable-range header (`bytes` then `*` then `/` then the size). */
export function parseUnsatisfiedTotal(header: string | null | undefined): number | null {
  const m = header ? /^\s*bytes\s+\*\/(\d+)\s*$/i.exec(header) : null
  return m ? Number(m[1]) : null
}

export interface Chunk {
  /** Offset of the first byte in `bytes`. */
  offset: number
  bytes: Uint8Array
  /** Total file size when the server told us, else null. */
  total: number | null
  /** No more bytes after this chunk. */
  done: boolean
}

export class ChunkError extends Error {
  constructor(
    message: string,
    readonly status?: number,
  ) {
    super(message)
    this.name = 'ChunkError'
  }
}

/** Reads up to `limit` bytes from a stream, skipping the first `skip`, then cancels it. */
async function readWindow(
  body: ReadableStream<Uint8Array> | null,
  skip: number,
  limit: number,
): Promise<{ bytes: Uint8Array; ended: boolean }> {
  if (!body) return { bytes: new Uint8Array(0), ended: true }
  const reader = body.getReader()
  const parts: Uint8Array[] = []
  let toSkip = skip
  let have = 0
  let ended = false
  try {
    while (have < limit) {
      const { done, value } = await reader.read()
      if (done) {
        ended = true
        break
      }
      let part = value
      if (toSkip > 0) {
        if (part.length <= toSkip) {
          toSkip -= part.length
          continue
        }
        part = part.subarray(toSkip)
        toSkip = 0
      }
      const room = limit - have
      if (part.length > room) part = part.subarray(0, room)
      parts.push(part)
      have += part.length
    }
  } finally {
    // Don't download the rest of a file that ignored Range.
    if (!ended) await reader.cancel().catch(() => undefined)
    else reader.releaseLock()
  }
  const bytes = new Uint8Array(have)
  let at = 0
  for (const p of parts) {
    bytes.set(p, at)
    at += p.length
  }
  return { bytes, ended }
}

/**
 * Turns a fetch Response to a Range request for `[offset, offset + length)` into a
 * {@link Chunk}. Handles 206 (normal), 200 (server ignored Range: skip to the offset,
 * keep `length` bytes, cancel the rest) and 416 (offset is at or past the end).
 */
export async function chunkFromResponse(res: Response, offset: number, length: number): Promise<Chunk> {
  if (res.status === 416) {
    const total = parseUnsatisfiedTotal(res.headers.get('content-range'))
    return { offset, bytes: new Uint8Array(0), total: total ?? offset, done: true }
  }
  if (res.status === 206) {
    const range = parseContentRange(res.headers.get('content-range'))
    const start = range?.start ?? offset
    const { bytes } = await readWindow(res.body, 0, length)
    const total = range?.total ?? null
    const done = total !== null ? start + bytes.length >= total : bytes.length === 0
    return { offset: start, bytes, total, done }
  }
  if (res.status === 200) {
    const lengthHeader = res.headers.get('content-length')
    const declared = lengthHeader !== null && /^\d+$/.test(lengthHeader) ? Number(lengthHeader) : null
    const { bytes, ended } = await readWindow(res.body, offset, length)
    const done = ended || (declared !== null && offset + bytes.length >= declared)
    return { offset, bytes, total: declared, done }
  }
  throw new ChunkError(`The hub answered ${res.status}`, res.status)
}

/** Fetches one chunk of `src` (same-origin, with cookies). */
export async function fetchChunk(
  src: string,
  offset: number,
  length: number,
  signal?: AbortSignal,
): Promise<Chunk> {
  const res = await fetch(src, {
    headers: { Range: `bytes=${offset}-${offset + length - 1}` },
    credentials: 'same-origin',
    signal,
  })
  return chunkFromResponse(res, offset, length)
}

/** Streaming UTF-8 decoder: bytes can be split anywhere, even inside a multi-byte character. */
export class ChunkDecoder {
  private readonly decoder = new TextDecoder('utf-8', { fatal: false, ignoreBOM: false })
  private first = true

  decode(bytes: Uint8Array, final = false): string {
    let text = this.decoder.decode(bytes, { stream: !final })
    if (this.first && text.length > 0) {
      this.first = false
      if (text.charCodeAt(0) === 0xfeff) text = text.slice(1)
    }
    return text
  }
}

/**
 * Binary sniffing on the first bytes of a file: a NUL byte, or lots of control characters
 * / invalid UTF-8 (U+FFFD after decoding), means this isn't text.
 */
export function looksBinary(sample: Uint8Array): boolean {
  const n = Math.min(sample.length, 8192)
  if (n === 0) return false
  let control = 0
  for (let i = 0; i < n; i++) {
    const b = sample[i]!
    if (b === 0) return true
    // Control characters other than tab, LF, FF, CR and ESC.
    if (b < 32 && b !== 9 && b !== 10 && b !== 12 && b !== 13 && b !== 27) control++
  }
  if (control / n > 0.1) return true
  // Decode a copy; drop a possibly truncated tail character before counting bad sequences.
  const text = new TextDecoder('utf-8', { fatal: false }).decode(sample.subarray(0, n))
  let bad = 0
  for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) === 0xfffd) bad++
  const tail = n === sample.length ? 0 : 1
  return bad - tail > Math.max(2, text.length * 0.02)
}
