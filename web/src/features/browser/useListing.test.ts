import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { registerUnsavedEdit } from '../../app/unsaved'
import { useListing } from './useListing'

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

afterEach(() => vi.unstubAllGlobals())

function hub() {
  let fail = false
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => (fail ? json(500, { error: { code: 'internal', message: 'Boom.' } }) : json(200, { node: 'node-a', path: '/d', entries: [], cached: false }))),
  )
  return { failNext: () => (fail = true) }
}

describe('useListing', () => {
  it('shows an error when a reload fails', async () => {
    const h = hub()
    const { result } = renderHook(() => useListing('node-a', '/d', true))
    await waitFor(() => expect(result.current.status).toBe('ready'))
    h.failNext()
    act(() => result.current.reload())
    await waitFor(() => expect(result.current.status).toBe('error'))
  })

  it('keeps the folder on screen when a reload fails while an edit is unsaved', async () => {
    const h = hub()
    const { result } = renderHook(() => useListing('node-a', '/d', true))
    await waitFor(() => expect(result.current.status).toBe('ready'))
    const off = registerUnsavedEdit({ node: 'node-a', path: '/d/a.txt', name: 'a.txt' })
    h.failNext()
    act(() => result.current.reload())
    await waitFor(() => expect(vi.mocked(globalThis.fetch)).toHaveBeenCalledTimes(2))
    await new Promise((r) => setTimeout(r, 20))
    expect(result.current.status).toBe('ready')
    off()
  })
})
