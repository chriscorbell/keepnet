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
  pin: (node: string, path: string, kind?: 'dir' | 'file') => latest.api!.pin(node, path, kind),
  toggle: (node: string, path: string, kind?: 'dir' | 'file') => latest.api!.toggle(node, path, kind),
  unpin: (id: number) => latest.api!.unpin(id),
  findPin: (node: string, path: string) => latest.api!.findPin(node, path),
}
const out = () => screen.getAllByTestId('out')[0]!.textContent

let calls: { url: string; method: string; body: unknown }[]
let failDelete = false
let failCreate = false
/** When set, the hub holds its answer to a create until this resolves. */
let gate: Promise<void> | null = null

beforeEach(() => {
  calls = []
  failDelete = false
  failCreate = false
  gate = null
  notices.error.mockReset()
  resetPins()
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
      calls.push({ url, method, body })
      if (url === '/api/v1/pins' && method === 'GET') return json(200, { pins: [pin(1, 'node-a', '/docs'), pin(2, 'node-a', '/photos')] })
      if (url === '/api/v1/pins' && method === 'POST') {
        if (gate) await gate
        if (failCreate) return json(500, { error: { code: 'internal', message: 'no' } })
        return json(200, { ...pin(3, body.node, body.path), kind: body.kind ?? 'dir', category: body.kind === 'file' ? 'document' : 'folder' })
      }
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

  it('stars a folder (sending its kind), and starring it again changes nothing', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.pin('node-b', '/x'))
    expect(out()).toBe('ready:1,2,3')
    expect(calls.find((c) => c.method === 'POST')!.body).toEqual({ node: 'node-b', path: '/x', kind: 'dir' })
    await act(() => api.pin('node-b', '/x'))
    expect(calls.filter((c) => c.method === 'POST')).toHaveLength(1)
  })

  it('stars a file with kind file, and the stored star keeps what the hub says', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.pin('node-b', '/x/report.pdf', 'file'))
    expect(calls.find((c) => c.method === 'POST')!.body).toEqual({ node: 'node-b', path: '/x/report.pdf', kind: 'file' })
    expect(api.findPin('node-b', '/x/report.pdf')).toMatchObject({ id: 3, kind: 'file', category: 'document' })
  })

  it('shows a new star at once, before the hub answers', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    let release!: () => void
    gate = new Promise<void>((resolve) => (release = resolve))
    let done!: Promise<void>
    act(() => {
      done = api.pin('node-b', '/x/report.pdf', 'file')
    })
    // A stand-in star (negative id) is there while the request is out, and a second press adds nothing.
    await waitFor(() => expect(out()).toMatch(/^ready:1,2,-\d+$/))
    const standIn = out()
    expect(api.findPin('node-b', '/x/report.pdf')).toMatchObject({ kind: 'file', name: 'report.pdf' })
    await act(() => api.pin('node-b', '/x/report.pdf', 'file'))
    expect(out()).toBe(standIn)
    await act(async () => {
      release()
      await done
    })
    expect(out()).toBe('ready:1,2,3')
  })

  it('a second toggle before the hub has answered removes the star at once and deletes it once it exists', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    let release!: () => void
    gate = new Promise<void>((resolve) => (release = resolve))
    let first!: Promise<void>
    let second!: Promise<void>
    act(() => {
      first = api.toggle('node-b', '/x/report.pdf', 'file')
    })
    await waitFor(() => expect(out()).toMatch(/^ready:1,2,-\d+$/))
    act(() => {
      second = api.toggle('node-b', '/x/report.pdf', 'file')
    })
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(async () => {
      release()
      await Promise.all([first, second])
    })
    expect(out()).toBe('ready:1,2')
    expect(calls.find((c) => c.method === 'DELETE')!.url).toBe('/api/v1/pins/3')
  })

  it('takes a new star back and says so when the hub refuses it', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    failCreate = true
    await act(() => api.pin('node-b', '/x/report.pdf', 'file'))
    expect(out()).toBe('ready:1,2')
    expect(notices.error.mock.calls[0]![0]).toContain("Couldn't add report.pdf to Starred")
  })

  it('toggles: a star is added, and a second toggle removes it', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.toggle('node-b', '/x', 'dir'))
    expect(out()).toBe('ready:1,2,3')
    await act(() => api.toggle('node-b', '/x', 'dir'))
    expect(out()).toBe('ready:1,2')
    expect(calls.find((c) => c.method === 'DELETE')!.url).toBe('/api/v1/pins/3')
    // An existing star toggles off too.
    await act(() => api.toggle('node-a', '/docs'))
    expect(out()).toBe('ready:2')
  })

  it('removes a star at once and keeps it gone', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    await act(() => api.unpin(1))
    expect(out()).toBe('ready:2')
    expect(calls.find((c) => c.method === 'DELETE')!.url).toBe('/api/v1/pins/1')
  })

  it('puts a star back and says so when the hub refuses to remove it', async () => {
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('ready:1,2'))
    failDelete = true
    await act(() => api.unpin(1))
    expect(out()).toBe('ready:1,2')
    expect(notices.error.mock.calls[0]![0]).toContain("Couldn't remove docs from Starred")
  })
})
