import { useEffect } from 'react'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Pin } from '../../proto/generated'
import { resetPins, usePins, type PinsApi } from './pins'

const notices = { error: vi.fn(), info: vi.fn() }
vi.mock('../fileops/FileOpsProvider', () => ({ useNotices: () => notices }))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const pin = (id: number, node: string, path: string): Pin => ({
  id,
  node,
  path,
  name: path.split('/').pop() || node,
  kind: 'dir',
  category: 'folder',
  created_at_ms: id,
})

const latest: { api: PinsApi | null } = { api: null }
function Probe() {
  const value = usePins()
  useEffect(() => {
    latest.api = value
  })
  return <output data-testid="out">{`${value.status}:${value.pins.map((p) => p.id).join(',')}`}</output>
}
const api = {
  pin: (node: string, path: string) => latest.api!.pin(node, path),
  unpin: (id: number) => latest.api!.unpin(id),
  findPin: (node: string, path: string) => latest.api!.findPin(node, path),
}
const out = () => screen.getAllByTestId('out')[0]!.textContent

let calls: { url: string; method: string; body: unknown }[]
let failDelete = false

beforeEach(() => {
  calls = []
  failDelete = false
  notices.error.mockReset()
  resetPins()
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
      calls.push({ url, method, body })
      if (url === '/api/v1/pins' && method === 'GET') return json(200, { pins: [pin(1, 'node-a', '/docs'), pin(2, 'node-a', '/photos')] })
      if (url === '/api/v1/pins' && method === 'POST') return json(200, pin(3, body.node, body.path))
      if (url.startsWith('/api/v1/pins/') && method === 'DELETE') {
        return failDelete ? json(500, { error: { code: 'internal', message: 'no' } }) : new Response(null, { status: 204 })
      }
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('usePins', () => {
  it('loads the pins once, however many components use them', async () => {
    render(
      <>
        <Probe />
        <Probe />
      </>,
    )
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    expect(calls.filter((c) => c.method === 'GET')).toHaveLength(1)
  })

  it('finds a pin by node and path', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    expect(api.findPin('node-a', '/docs')?.id).toBe(1)
    expect(api.findPin('node-a', '/nope')).toBeUndefined()
    expect(api.findPin('node-b', '/docs')).toBeUndefined()
  })

  it('pins a folder, and pinning it again changes nothing', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.pin('node-b', '/x'))
    expect(out()).toBe('ready:1,2,3')
    expect(calls.find((c) => c.method === 'POST')!.body).toEqual({ node: 'node-b', path: '/x' })
    await act(() => api.pin('node-b', '/x'))
    expect(calls.filter((c) => c.method === 'POST')).toHaveLength(1)
  })

  it('unpins at once and keeps it gone', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.unpin(1))
    expect(out()).toBe('ready:2')
    expect(calls.find((c) => c.method === 'DELETE')!.url).toBe('/api/v1/pins/1')
  })

  it('puts a pin back and says so when the hub refuses to remove it', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    failDelete = true
    await act(() => api.unpin(1))
    expect(out()).toBe('ready:1,2')
    expect(notices.error.mock.calls[0]![0]).toContain("Couldn't unpin docs")
  })
})
