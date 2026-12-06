import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, describeError, request, setSessionLostHandler } from './client'

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

function mockFetch(res: Response | (() => Response)) {
  const fn = vi.fn(async () => (typeof res === 'function' ? res() : res))
  vi.stubGlobal('fetch', fn)
  return fn
}

afterEach(() => {
  vi.unstubAllGlobals()
  setSessionLostHandler(null)
})

describe('request', () => {
  it('adds the CSRF header to mutations but not to reads', async () => {
    const fn = mockFetch(() => json(200, {}))
    await request('/api/v1/x')
    await request('/api/v1/x', { method: 'POST', json: { a: 1 } })
    const calls = fn.mock.calls as unknown as [string, RequestInit][]
    expect((calls[0]![1].headers as Record<string, string>)['x-keepnet-csrf']).toBeUndefined()
    const post = calls[1]![1]
    expect((post.headers as Record<string, string>)['x-keepnet-csrf']).toBe('1')
    expect((post.headers as Record<string, string>)['Content-Type']).toBe('application/json')
    expect(post.body).toBe('{"a":1}')
  })

  it('sends form data without a content type', async () => {
    const fn = mockFetch(() => json(200, {}))
    const form = new FormData()
    form.append('path', 'a/b')
    await request('/api/v1/x', { method: 'POST', form })
    const init = (fn.mock.calls as unknown as [string, RequestInit][])[0]![1]
    expect((init.headers as Record<string, string>)['Content-Type']).toBeUndefined()
    expect(init.body).toBe(form)
  })

  it('returns undefined for 204', async () => {
    mockFetch(() => new Response(null, { status: 204 }))
    expect(await request('/api/v1/logout', { method: 'POST' })).toBeUndefined()
  })

  it('throws a typed ApiError from the error body', async () => {
    mockFetch(() => json(429, { error: { code: 'rate_limited', message: 'slow down', retry_after_ms: 4200 } }))
    const err = await request('/api/v1/login', { method: 'POST', anonymous: true }).catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect(err).toMatchObject({ code: 'rate_limited', status: 429, retryAfterMs: 4200, message: 'slow down' })
    expect(describeError(err)).toBe('Too many attempts. Try again in 5 s.')
  })

  it('maps non-JSON errors by status', async () => {
    mockFetch(() => new Response('<html>bad gateway</html>', { status: 502 }))
    await expect(request('/x')).rejects.toMatchObject({ code: 'internal', status: 502 })
  })

  it('reports an unreachable hub as a network error', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('failed')))
    await expect(request('/x')).rejects.toMatchObject({ code: 'network' })
  })

  it('tells the app when the session is gone, except for anonymous calls', async () => {
    const lost = vi.fn()
    setSessionLostHandler(lost)
    mockFetch(() => json(401, { error: { code: 'unauthorized', message: 'sign in' } }))
    await expect(request('/api/v1/nodes')).rejects.toMatchObject({ code: 'unauthorized' })
    expect(lost).toHaveBeenCalledTimes(1)
    await expect(request('/api/v1/login', { method: 'POST', anonymous: true })).rejects.toBeInstanceOf(ApiError)
    expect(lost).toHaveBeenCalledTimes(1)
  })

  it('treats 428 as a lost session too (the hub needs setup)', async () => {
    const lost = vi.fn()
    setSessionLostHandler(lost)
    mockFetch(() => json(428, { error: { code: 'setup_required', message: 'set up first' } }))
    await expect(request('/api/v1/nodes')).rejects.toMatchObject({ code: 'setup_required' })
    expect(lost).toHaveBeenCalled()
  })
})

describe('describeError', () => {
  it('explains the common codes plainly', () => {
    expect(describeError(new ApiError('permission_denied', 403, 'x'))).toMatch(/Permission denied/)
    expect(describeError(new ApiError('not_found', 404, 'x'))).toMatch(/Not found/)
    expect(describeError(new ApiError('node_offline', 503, 'x'))).toMatch(/offline/)
    expect(describeError(new ApiError('conflict', 409, 'That name is taken'))).toBe('That name is taken')
  })
})
