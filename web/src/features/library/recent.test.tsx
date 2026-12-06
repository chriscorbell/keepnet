import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { recordRecent } from './api'
import { resetRecent, useRecent } from './recent'

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

let items: unknown[]
let posts: unknown[]
let failPost = false

function Probe() {
  const r = useRecent(2)
  return <output data-testid="out">{r.items.map((i) => i.name).join(',')}</output>
}

beforeEach(() => {
  items = [{ node: 'n', path: '/a', name: 'a', category: 'other', action: 'opened', at_ms: 3 }]
  posts = []
  failPost = false
  resetRecent()
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url.startsWith('/api/v1/recent') && init?.method === 'POST') {
        posts.push(JSON.parse(init.body as string))
        return failPost ? json(500, { error: { code: 'internal', message: 'no' } }) : new Response(null, { status: 204 })
      }
      if (url.startsWith('/api/v1/recent')) return json(200, { items })
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('recent files', () => {
  it('refetches after a file is recorded, and trims to the number asked for', async () => {
    render(<Probe />)
    await waitFor(() => expect(screen.getByTestId('out').textContent).toBe('a'))
    items = [
      { node: 'n', path: '/c', name: 'c', category: 'other', action: 'previewed', at_ms: 5 },
      { node: 'n', path: '/b', name: 'b', category: 'other', action: 'previewed', at_ms: 4 },
      ...items,
    ]
    act(() => recordRecent('n', '/c', 'previewed'))
    await waitFor(() => expect(screen.getByTestId('out').textContent).toBe('c,b'))
    expect(posts).toEqual([{ node: 'n', path: '/c', action: 'previewed' }])
  })

  it('never throws, even when the hub refuses or is unreachable', async () => {
    failPost = true
    expect(() => recordRecent('n', '/a', 'opened')).not.toThrow()
    await waitFor(() => expect(posts).toHaveLength(1))
    vi.stubGlobal('fetch', vi.fn(async () => Promise.reject(new TypeError('offline'))))
    expect(() => recordRecent('n', '/a', 'opened')).not.toThrow()
    await new Promise((r) => setTimeout(r, 10))
  })
})
