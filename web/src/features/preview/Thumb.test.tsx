import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { entry } from '../browser/testData'
import { resetCapabilities } from './capabilities'
import { json, mockHub, mount, installLayoutBox } from './testHub'
import { FileGrid } from '../browser/FileGrid'
import { NodesProvider } from '../nodes/nodes'
import { TransferProvider } from '../transfers/TransferProvider'
import { FileOpsProvider } from '../fileops/FileOpsProvider'
import { Thumb, thumbExtensionSet, wantsThumb } from './Thumb'
import { thumbQueue } from './thumbQueue'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('../browser/testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({
  ...(await orig<object>()),
  useDropTarget: (await import('../browser/testDoubles')).useIdleDropTarget,
}))
vi.mock('../library/pins', async () => ({ usePins: (await import('../browser/testDoubles')).useIdlePins }))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('../browser/testDoubles')).FakeUploadButton }))

installLayoutBox()

beforeEach(() => {
  window.localStorage.clear()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
  thumbQueue.clear()
  let n = 0
  vi.stubGlobal('URL', Object.assign(URL, { createObjectURL: () => `blob:thumb/${++n}`, revokeObjectURL: () => undefined }))
})
afterEach(() => {
  cleanup()
  thumbQueue.clear()
  vi.unstubAllGlobals()
})

describe('wantsThumb', () => {
  const exts = thumbExtensionSet({ thumbnail_extensions: ['png', 'JPG', 'mp4'] })
  it('asks only for extensions the hub listed, case-insensitively', () => {
    expect(wantsThumb(entry('a.PNG', { size: 5 }), exts)).toBe(true)
    expect(wantsThumb(entry('a.jpg', { size: 5 }), exts)).toBe(true)
    expect(wantsThumb(entry('a.txt', { size: 5 }), exts)).toBe(false)
    expect(wantsThumb(entry('png', { size: 5 }), exts)).toBe(false)
  })
  it('skips folders, empty files, unreadable files, and everything before the capabilities load', () => {
    expect(wantsThumb(entry('d.png', { kind: 'dir', size: 0 }), exts)).toBe(false)
    expect(wantsThumb(entry('e.png', { size: 0 }), exts)).toBe(false)
    expect(wantsThumb(entry('u.png', { size: 5, unreadable: true }), exts)).toBe(false)
    expect(wantsThumb(entry('a.png', { size: 5 }), null)).toBe(false)
  })
})

describe('Thumb', () => {
  it('requests the versioned thumbnail URL and fades it in over the icon', async () => {
    const fetchMock = vi.fn((url: string) => Promise.resolve(new Response(url ? 'img' : '', { status: 200, headers: { 'content-type': 'image/webp' } })))
    vi.stubGlobal('fetch', fetchMock)
    render(<Thumb node="node-a" entry={entry('p ic.png', { size: 10, mtime_ms: 9 }, '/data')} fallback={<i data-testid="icon" />} />)
    const img = await screen.findByTestId('thumb-img')
    expect(fetchMock.mock.calls[0]![0]).toBe('/api/v1/nodes/node-a/thumb/data/p%20ic.png?v=10-9')
    expect(img.getAttribute('src')).toBe('blob:thumb/1')
    expect(screen.getByTestId('icon')).toBeTruthy()
    fireEvent.load(img)
    expect(document.querySelector('[data-thumb="loaded"]')).toBeTruthy()
  })

  it('keeps the icon when the hub can’t make a thumbnail', async () => {
    const fetchMock = vi.fn(async () => json(501, { error: { code: 'unsupported', message: 'no' } }))
    vi.stubGlobal('fetch', fetchMock)
    render(<Thumb node="node-a" entry={entry('x.png', { size: 10 }, '/data')} fallback={<i data-testid="icon" />} />)
    await waitFor(() => expect(fetchMock).toHaveBeenCalled())
    await new Promise((r) => setTimeout(r, 10))
    expect(screen.queryByTestId('thumb-img')).toBeNull()
    expect(screen.getByTestId('icon')).toBeTruthy()
  })

  it('aborts the request when the tile unmounts', async () => {
    let signal: AbortSignal | undefined
    vi.stubGlobal(
      'fetch',
      vi.fn((_u: string, init: RequestInit) => {
        signal = init.signal ?? undefined
        return new Promise<Response>(() => undefined)
      }),
    )
    const { unmount } = render(<Thumb node="node-a" entry={entry('x.png', { size: 10 }, '/data')} fallback={null} />)
    await waitFor(() => expect(signal).toBeDefined())
    unmount()
    expect(signal!.aborted).toBe(true)
  })
})

describe('grid thumbnails', () => {
  it('shows thumbnails only for the extensions the hub lists', async () => {
    const hub = mockHub()
    const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, i?: RequestInit) => {
        if (u.includes('/thumb/')) {
          hub.other.push(u)
          return new Response('img', { status: 200, headers: { 'content-type': 'image/webp' } })
        }
        return base(u, i)
      }),
    )
    resetPrefsForTest({ ...DEFAULT_PREFS, folder_views: [{ node_id: 'id-a', path: '/data', view: 'grid' }] })
    mount()
    await screen.findByTestId('file-grid')
    await waitFor(() => expect(hub.other).toHaveLength(1))
    expect(hub.other[0]).toBe('/api/v1/nodes/node-a/thumb/data/a.png?v=10-5')
    // The text file, folder and PDF keep their icons.
    expect(screen.getAllByTestId('thumb-img')).toHaveLength(1)
  })
})

describe('grid thumbnails on an offline node', () => {
  it('still asks for them, since the hub serves the ones it has cached', async () => {
    const hub = mockHub()
    const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, i?: RequestInit) => {
        if (u.includes('/thumb/')) {
          hub.other.push(u)
          return new Response('img', { status: 200, headers: { 'content-type': 'image/webp' } })
        }
        return base(u, i)
      }),
    )
    const png = entry('a.png', { size: 10, mtime_ms: 5 }, '/data')
    render(
      <NodesProvider>
        <TransferProvider>
          <FileOpsProvider>
            <FileGrid
              node="node-a"
              entries={[png]}
              selected={new Set()}
              focusPath={null}
              disabled
              onEntryClick={() => undefined}
              onEntryOpen={() => undefined}
              onEntryDragStart={() => undefined}
              onColumns={() => undefined}
            />
          </FileOpsProvider>
        </TransferProvider>
      </NodesProvider>,
    )
    await screen.findByTestId('thumb-img')
    expect(hub.other).toEqual(['/api/v1/nodes/node-a/thumb/data/a.png?v=10-5'])
  })

  it('doesn’t remember a 503 as a failure, so the thumbnail is tried again later', async () => {
    let calls = 0
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        calls++
        return calls === 1 ? json(503, { error: { code: 'node_offline', message: 'offline' } }) : new Response('img', { status: 200, headers: { 'content-type': 'image/webp' } })
      }),
    )
    const url = '/api/v1/nodes/node-a/thumb/data/a.png?v=10-5'
    const first = vi.fn()
    thumbQueue.request(url, first)
    await waitFor(() => expect(first).toHaveBeenCalledWith({ failed: true }))
    expect(thumbQueue.hasFailed(url)).toBe(false)
    const second = vi.fn()
    thumbQueue.request(url, second)
    await waitFor(() => expect(second).toHaveBeenCalledWith({ url: 'blob:thumb/1' }))
  })
})
