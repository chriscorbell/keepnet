import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { setSessionLostHandler } from '../../api/client'
import { MAX_CHUNK_REQUESTS, putChunk } from './api'

class FakeXhr {
  static all: FakeXhr[] = []
  upload: { onprogress: ((e: { loaded: number }) => void) | null; onload: (() => void) | null } = { onprogress: null, onload: null }
  onload: (() => void) | null = null
  onerror: (() => void) | null = null
  onabort: (() => void) | null = null
  ontimeout: (() => void) | null = null
  status = 0
  statusText = ''
  responseText = ''
  withCredentials = false
  aborted = false
  constructor() {
    FakeXhr.all.push(this)
  }
  open() {}
  setRequestHeader() {}
  send() {}
  abort() {
    this.aborted = true
    this.onabort?.()
  }
  reply(status: number, body: unknown) {
    this.status = status
    this.responseText = JSON.stringify(body)
    this.onload?.()
  }
}

const session = { id: 'u1', node: 'node-a', path: '/x', size: 4, offset: 4 }

beforeEach(() => {
  FakeXhr.all = []
  vi.stubGlobal('XMLHttpRequest', FakeXhr)
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  setSessionLostHandler(null)
})

describe('putChunk', () => {
  it('resolves with the session the hub answers with', async () => {
    const p = putChunk('u1', 0, new Blob(['abcd']))
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(1))
    FakeXhr.all[0]!.reply(200, session)
    await expect(p).resolves.toEqual(session)
  })

  it('has at most three chunk requests going at once, across every caller', async () => {
    expect(MAX_CHUNK_REQUESTS).toBe(3)
    const calls = Array.from({ length: 5 }, () => putChunk('u1', 0, new Blob(['abcd'])))
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(3))
    await new Promise((r) => setTimeout(r, 10))
    expect(FakeXhr.all).toHaveLength(3)
    FakeXhr.all[0]!.reply(200, session)
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(4))
    for (const x of FakeXhr.all.slice(1)) x.reply(200, session)
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(5))
    FakeXhr.all[4]!.reply(200, session)
    await Promise.all(calls)
  })

  it('gives up on a chunk that stops sending, with an error the uploader retries', async () => {
    vi.useFakeTimers()
    const p = putChunk('u1', 0, new Blob(['abcd']), { stallMs: 1000 })
    const caught = p.catch((e: unknown) => e)
    await vi.advanceTimersByTimeAsync(0)
    const xhr = FakeXhr.all[0]!
    await vi.advanceTimersByTimeAsync(900)
    xhr.upload.onprogress?.({ loaded: 2 }) // progress restarts the clock
    await vi.advanceTimersByTimeAsync(900)
    expect(xhr.aborted).toBe(false)
    await vi.advanceTimersByTimeAsync(200)
    expect(xhr.aborted).toBe(true)
    expect(await caught).toMatchObject({ code: 'timeout' })
  })

  it('treats a user abort as an abort, not a timeout', async () => {
    const ac = new AbortController()
    const p = putChunk('u1', 0, new Blob(['abcd']), { signal: ac.signal })
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(1))
    ac.abort()
    await expect(p).rejects.toMatchObject({ name: 'AbortError' })
  })

  it('tells the app the session is over on a 401', async () => {
    const lost = vi.fn()
    setSessionLostHandler(lost)
    const p = putChunk('u1', 0, new Blob(['abcd']))
    await vi.waitFor(() => expect(FakeXhr.all).toHaveLength(1))
    FakeXhr.all[0]!.reply(401, { error: { code: 'unauthorized', message: 'Sign in again.' } })
    await expect(p).rejects.toMatchObject({ code: 'unauthorized' })
    expect(lost).toHaveBeenCalledTimes(1)
  })
})
