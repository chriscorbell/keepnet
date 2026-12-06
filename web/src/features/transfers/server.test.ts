import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import {
  cancelTransfer,
  clearTransfers,
  createTransfer,
  deleteTransfer,
  getServerJobs,
  pauseTransfer,
  refreshServerJobs,
  resetServerJobs,
  resolveTransfer,
  resumeTransfer,
  retryTransfer,
  subscribeServerJobs,
} from './server'
import { hubJob } from './testData'

const fetchMock = vi.fn()

function reply(body: unknown, status = 200): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

beforeEach(() => {
  vi.stubGlobal('fetch', fetchMock)
})

afterEach(() => {
  resetServerJobs()
  fetchMock.mockReset()
  vi.unstubAllGlobals()
})

const lastCall = () => {
  const [url, init] = fetchMock.mock.calls.at(-1) as [string, RequestInit]
  return { url, method: init.method, body: init.body as string | undefined, headers: init.headers as Record<string, string> }
}

describe('transfer API', () => {
  it('creates a job and shows it at once', async () => {
    const listener = vi.fn()
    subscribeServerJobs(listener)
    const job = hubJob({ id: 'new' })
    fetchMock.mockResolvedValueOnce(reply(job, 201))
    const req = { kind: 'copy' as const, source_node: 'node-a', sources: ['/srv/data/a.txt'], dest_node: 'node-b', dest_dir: '/srv/data' }
    await expect(createTransfer(req)).resolves.toEqual(job)
    expect(lastCall()).toMatchObject({ url: '/api/v1/transfers', method: 'POST', body: JSON.stringify(req) })
    expect(lastCall().headers['x-keepnet-csrf']).toBe('1')
    expect(getServerJobs()).toEqual([job])
    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('calls the right endpoint for each control and keeps the answer in the list', async () => {
    const calls: [string, (id: string) => Promise<unknown>][] = [
      ['cancel', cancelTransfer],
      ['pause', pauseTransfer],
      ['resume', resumeTransfer],
      ['retry', retryTransfer],
    ]
    for (const [action, fn] of calls) {
      fetchMock.mockResolvedValueOnce(reply(hubJob({ id: 'a b', state: 'paused', updated_at_ms: 5 })))
      await fn('a b')
      expect(lastCall()).toMatchObject({ url: `/api/v1/transfers/a%20b/${action}`, method: 'POST' })
    }
    expect(getServerJobs()).toHaveLength(1)
    expect(getServerJobs()[0]?.state).toBe('paused')
  })

  it('sends answers to resolve', async () => {
    fetchMock.mockResolvedValueOnce(reply(hubJob()))
    const body = { answers: [{ source: '/srv/data/a.txt', conflict: 'replace' as const }] }
    await resolveTransfer('j1', body)
    expect(lastCall()).toMatchObject({ url: '/api/v1/transfers/j1/resolve', method: 'POST', body: JSON.stringify(body) })
  })

  it('deletes a job and drops it from the list, and clears finished jobs', async () => {
    fetchMock.mockResolvedValueOnce(reply(hubJob({ id: 'j1', state: 'done' })))
    await retryTransfer('j1')
    fetchMock.mockResolvedValueOnce(reply(null, 204))
    await deleteTransfer('j1')
    expect(lastCall()).toMatchObject({ url: '/api/v1/transfers/j1', method: 'DELETE' })
    expect(getServerJobs()).toEqual([])
    fetchMock.mockResolvedValueOnce(reply(null, 204))
    await clearTransfers()
    expect(lastCall()).toMatchObject({ url: '/api/v1/transfers/clear', method: 'POST' })
  })

  it('rejects with the hub error', async () => {
    fetchMock.mockResolvedValueOnce(reply({ error: { code: 'node_offline', message: 'node-b is offline.' } }, 503))
    const err = await createTransfer({ kind: 'copy', source_node: 'a', sources: ['/x'], dest_node: 'b', dest_dir: '/' }).catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect(err).toMatchObject({ code: 'node_offline', status: 503 })
    expect(getServerJobs()).toEqual([])
  })
})

describe('refreshServerJobs', () => {
  it('replaces the list and notifies only when it changed', async () => {
    const listener = vi.fn()
    subscribeServerJobs(listener)
    fetchMock.mockImplementation(() => Promise.resolve(reply({ jobs: [hubJob({ id: 'x' }), hubJob({ id: 'y' })] })))
    await refreshServerJobs()
    expect(lastCall()).toMatchObject({ url: '/api/v1/transfers', method: 'GET' })
    expect(getServerJobs().map((j) => j.id)).toEqual(['x', 'y'])
    const first = getServerJobs()
    await refreshServerJobs()
    expect(getServerJobs()).toBe(first)
    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('keeps the old list when the poll fails', async () => {
    fetchMock.mockResolvedValueOnce(reply({ jobs: [hubJob()] }))
    await refreshServerJobs()
    fetchMock.mockRejectedValueOnce(new TypeError('offline'))
    await expect(refreshServerJobs()).resolves.toBeUndefined()
    expect(getServerJobs()).toHaveLength(1)
  })

  it('shares one request between overlapping calls, then asks once more', async () => {
    let release!: (r: Response) => void
    fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (release = r)))
    fetchMock.mockResolvedValueOnce(reply({ jobs: [hubJob({ id: 'second' })] }))
    const a = refreshServerJobs()
    const b = refreshServerJobs()
    expect(fetchMock).toHaveBeenCalledTimes(1)
    release(reply({ jobs: [hubJob({ id: 'first' })] }))
    await Promise.all([a, b])
    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(getServerJobs().map((j) => j.id)).toEqual(['second'])
  })

  it("doesn't let a poll that started before an answer undo that answer", async () => {
    let release!: (r: Response) => void
    fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (release = r)))
    const polled = refreshServerJobs()
    fetchMock.mockResolvedValueOnce(reply(hubJob({ id: 'made' }), 201))
    await createTransfer({ kind: 'copy', source_node: 'a', sources: ['/x'], dest_node: 'b', dest_dir: '/' })
    // The late poll doesn't list the new job yet; the follow-up poll does.
    fetchMock.mockResolvedValueOnce(reply({ jobs: [hubJob({ id: 'made' })] }))
    release(reply({ jobs: [] }))
    await polled
    expect(getServerJobs().map((j) => j.id)).toEqual(['made'])
    expect(fetchMock).toHaveBeenCalledTimes(3)
  })

  it('forgets the list on reset and unsubscribes listeners', async () => {
    const listener = vi.fn()
    const off = subscribeServerJobs(listener)
    fetchMock.mockResolvedValueOnce(reply({ jobs: [hubJob()] }))
    await refreshServerJobs()
    off()
    resetServerJobs()
    expect(getServerJobs()).toEqual([])
    expect(listener).toHaveBeenCalledTimes(1)
  })
})
