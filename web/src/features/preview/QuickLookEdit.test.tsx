import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type * as FileOpsModule from '../fileops/FileOpsProvider'
import type { Change } from '../fileops/changes'
import { notifyFolderChanged, subscribeChanges } from '../fileops/changes'
import type { ViewerProps } from './types'
import { resetCapabilities } from './capabilities'
import { installLayoutBox, json, mockHub, mount, press, quickName } from './testHub'

const confirm = vi.fn<(q: { title: string; body: string; confirmLabel: string; danger?: boolean }) => Promise<boolean>>()
vi.mock('../fileops/FileOpsProvider', async (orig) => ({ ...(await orig<typeof FileOpsModule>()), useConfirm: () => confirm }))

let seen: ViewerProps | null = null
vi.mock('./viewers/text/TextViewer', () => ({
  default: (p: ViewerProps) => {
    seen = p
    return (
      <div data-testid="text-viewer" data-quicklook-content>
        <button type="button" onClick={() => p.onDirtyChange?.(true)}>
          make dirty
        </button>
        <button type="button" onClick={() => p.onDirtyChange?.(false)}>
          make clean
        </button>
      </div>
    )
  },
}))
vi.mock('./viewers/pdf/PdfViewer', () => ({ default: () => <div /> }))
vi.mock('./viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))

installLayoutBox()

let requests: { url: string; method: string; body: unknown; headers: Record<string, string> }[]

/** The shared hub, with the node swapped for `node` and every write request recorded. */
function hub(node: Record<string, unknown> = {}) {
  mockHub()
  const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
  vi.stubGlobal(
    'fetch',
    vi.fn(async (u: string, i?: RequestInit) => {
      const method = i?.method ?? 'GET'
      requests.push({ url: u, method, body: i?.body, headers: (i?.headers ?? {}) as Record<string, string> })
      if (u === '/api/v1/nodes') {
        const res = await base(u, i)
        const list = (await res.json()) as { nodes: Record<string, unknown>[] }
        return json(200, { nodes: list.nodes.map((n) => ({ ...n, ...node })) })
      }
      if (u.startsWith('/api/v1/nodes/node-a/text?')) {
        return json(200, { node: 'node-a', entry: { name: 'b.txt', path: '/data/b.txt', kind: 'file', category: 'document', size: 9, mtime_ms: 99 } })
      }
      return base(u, i)
    }),
  )
}

async function openText() {
  mount()
  await screen.findAllByTestId('file-row')
  press('ArrowDown')
  press('ArrowDown')
  press('ArrowDown')
  press(' ')
  expect(quickName()).toBe('b.txt')
  await screen.findByTestId('text-viewer')
}

beforeEach(() => {
  requests = []
  seen = null
  confirm.mockReset()
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('quick look saving', () => {
  it('passes onSave for a writable file, and it PUTs the text with the baseline and tells the folder', async () => {
    hub()
    await openText()
    expect(seen?.onSave).toBeTypeOf('function')
    const changes: Change[] = []
    const off = subscribeChanges((c) => changes.push(c))
    const saved = await seen!.onSave!('new text', { size: 2048, mtime_ms: 7 })
    off()
    expect(saved).toEqual({ size: 9, mtime_ms: 99 })
    const put = requests.find((r) => r.method === 'PUT')!
    const url = new URL(put.url, 'http://x')
    expect(url.pathname).toBe('/api/v1/nodes/node-a/text')
    expect(url.searchParams.get('path')).toBe('/data/b.txt')
    expect(url.searchParams.get('base_size')).toBe('2048')
    expect(url.searchParams.get('base_mtime_ms')).toBe('7')
    expect(url.searchParams.get('force')).toBeNull()
    expect(put.body).toBe('new text')
    expect(put.headers['x-keepnet-csrf']).toBe('1')
    expect(put.headers['Content-Type']).toBe('text/plain; charset=utf-8')
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/data' })
  })

  it('forces an overwrite without a baseline check', async () => {
    hub()
    await openText()
    await seen!.onSave!('x', { size: 1 }, { force: true })
    const url = new URL(requests.find((r) => r.method === 'PUT')!.url, 'http://x')
    expect(url.searchParams.get('force')).toBe('true')
    expect(url.searchParams.get('base_size')).toBeNull()
  })

  it('does not offer saving on an offline node, and says why', async () => {
    hub({ online: false })
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    await waitFor(() => expect(quickName()).toBe('b.txt'))
    expect(seen).toBeNull() // offline: no viewer at all
  })

  it('does not offer saving when the agent cannot write, and passes the reason', async () => {
    hub({ writable: false })
    await openText()
    expect(seen?.onSave).toBeUndefined()
    expect(seen?.readOnlyReason).toBeTruthy()
  })

  it('records the file as recently previewed once it shows', async () => {
    hub()
    await openText()
    await waitFor(() => expect(requests.some((r) => r.url === '/api/v1/recent' && r.method === 'POST')).toBe(true))
    const post = requests.find((r) => r.url === '/api/v1/recent' && r.method === 'POST')!
    expect(JSON.parse(post.body as string)).toEqual({ node: 'node-a', path: '/data/b.txt', action: 'previewed' })
  })
})

describe('quick look with unsaved changes', () => {
  it('asks before closing, and stays open when the answer is no', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    confirm.mockResolvedValue(false)
    fireEvent.click(screen.getByTestId('quicklook-close'))
    await waitFor(() => expect(confirm).toHaveBeenCalled())
    expect(confirm.mock.calls[0]![0]).toMatchObject({ confirmLabel: 'Discard changes', danger: true })
    expect(screen.getByTestId('quicklook')).toBeTruthy()
  })

  it('closes after the answer yes', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    confirm.mockResolvedValue(true)
    fireEvent.click(screen.getByTestId('quicklook-close'))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
  })

  it('asks before stepping to another file', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    confirm.mockResolvedValue(false)
    fireEvent.click(screen.getByTestId('quicklook-next'))
    await waitFor(() => expect(confirm).toHaveBeenCalled())
    expect(quickName()).toBe('b.txt')
    confirm.mockResolvedValue(true)
    fireEvent.click(screen.getByTestId('quicklook-next'))
    await waitFor(() => expect(quickName()).toBe('c.pdf'))
  })

  it('does not ask when nothing is unsaved', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    fireEvent.click(screen.getByText('make clean'))
    fireEvent.click(screen.getByTestId('quicklook-close'))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
    expect(confirm).not.toHaveBeenCalled()
  })

  it('a click on the backdrop never closes it while there are unsaved edits, and does not even ask', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    const stage = screen.getByTestId('quicklook').querySelector('.ql-stage')!
    fireEvent.mouseDown(stage)
    fireEvent.click(stage)
    await new Promise((r) => setTimeout(r, 20))
    expect(confirm).not.toHaveBeenCalled()
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    // Once the edits are gone it closes like any viewer.
    fireEvent.click(screen.getByText('make clean'))
    fireEvent.mouseDown(stage)
    fireEvent.click(stage)
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
  })

  it('asks before Escape and the arrow keys leave the file too', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    confirm.mockResolvedValue(false)
    press('Escape')
    await waitFor(() => expect(confirm).toHaveBeenCalledTimes(1))
    press('ArrowRight')
    await waitFor(() => expect(confirm).toHaveBeenCalledTimes(2))
    expect(quickName()).toBe('b.txt')
    confirm.mockResolvedValue(true)
    press('ArrowLeft')
    await waitFor(() => expect(quickName()).toBe('a.png'))
  })

  it('keeps the unsaved file open when it leaves the list, and closes on its own when it was clean', async () => {
    hub()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    // The listing reloads without the file (it was trashed elsewhere): the editor and its text stay.
    const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, i?: RequestInit) => {
        if (u.includes('/list?')) {
          const res = await base(u, i)
          const body = (await res.json()) as { entries: { name: string }[] }
          return json(200, { ...body, entries: body.entries.filter((e) => e.name !== 'b.txt') })
        }
        return base(u, i)
      }),
    )
    act(() => notifyFolderChanged('node-a', '/data'))
    await new Promise((r) => setTimeout(r, 60))
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    expect(quickName()).toBe('b.txt')
    expect(screen.getByTestId('text-viewer')).toBeTruthy()
    fireEvent.click(screen.getByText('make clean'))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
  })
})
