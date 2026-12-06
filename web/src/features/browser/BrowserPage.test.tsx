import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { getPrefs, resetPrefsForTest } from '../../app/prefs'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { NodesProvider } from '../nodes/nodes'
import { BrowserPage } from './BrowserPage'
import { entry, folder } from './testData'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({
  ...(await orig<object>()),
  useDropTarget: (await import('./testDoubles')).useIdleDropTarget,
}))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))

beforeAll(() => {
  for (const [prop, value] of [
    ['clientHeight', 600],
    ['clientWidth', 800],
    ['offsetHeight', 600],
    ['offsetWidth', 800],
  ] as const) {
    Object.defineProperty(HTMLElement.prototype, prop, { configurable: true, get: () => value })
  }
})

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const node = (over: Partial<NodeSummary> = {}): NodeSummary => ({
  id: 'id-a',
  name: 'node-a',
  online: true,
  last_seen_ms: Date.now(),
  os: 'linux',
  arch: 'x86_64',
  hostname: 'host',
  agent_version: '0.1.0',
  enrolled_at_ms: 0,
  revoked: false,
  volumes: [],
  writable: true,
  read_only_paths: [],
  transfers: true,
  home_path: null,
  start_path: null,
  places: [],
  ...over,
})

const files: FileEntry[] = [
  entry('b.txt', { size: 2048, category: 'document' }, '/data'),
  folder('docs', {}, '/data'),
  entry('a.png', { size: 10, category: 'image' }, '/data'),
]

function mockHub(opts: { node?: NodeSummary; list?: () => Response } = {}) {
  const requests: string[] = []
  const state = { node: opts.node ?? node(), list: opts.list }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      requests.push(String(url))
      if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return json(200, { nodes: [state.node] })
      if (url.includes('/list?')) {
        return state.list?.() ?? json(200, { node: 'node-a', path: '/data', entries: files, cached: false })
      }
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  return Object.assign(requests, { state })
}

const cachedList = () => json(200, { node: 'node-a', path: '/data', entries: files, cached: true })

const mount = (path = '/data') =>
  render(
    <NodesProvider>
      <BrowserPage node="node-a" path={path} />
    </NodesProvider>,
  )

const rowPaths = () => screen.getAllByTestId('file-row').map((r) => r.getAttribute('data-path'))
const press = (key: string, init: KeyboardEventInit = {}) => act(() => void fireEvent.keyDown(document.body, { key, ...init }))
const selectedPaths = () =>
  screen
    .getAllByTestId('file-row')
    .filter((r) => r.getAttribute('aria-selected') === 'true')
    .map((r) => r.getAttribute('data-path'))

beforeEach(() => {
  window.localStorage.clear()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/n/node-a/data')
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('BrowserPage', () => {
  it('lists folders first, sorted, with a breadcrumb and a count', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(rowPaths()).toEqual(['/data/docs', '/data/a.png', '/data/b.txt'])
    expect(screen.getByRole('navigation', { name: 'Breadcrumb' }).textContent).toContain('node-a')
    expect(screen.getByRole('navigation', { name: 'Breadcrumb' }).textContent).toContain('data')
    expect(screen.getByTestId('item-count').textContent).toBe('3 items')
    expect(document.title).toBe('data — node-a')
  })

  it('keyboard: arrows select, shift extends, ctrl+A selects all, Escape clears', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')

    press('ArrowDown')
    expect(selectedPaths()).toEqual(['/data/docs'])
    press('ArrowDown')
    expect(selectedPaths()).toEqual(['/data/a.png'])
    press('ArrowDown', { shiftKey: true })
    expect(selectedPaths()).toEqual(['/data/a.png', '/data/b.txt'])
    press('Escape')
    expect(selectedPaths()).toEqual([])
    press('a', { ctrlKey: true })
    expect(selectedPaths()).toHaveLength(3)
    expect(screen.getByTestId('item-count').textContent).toBe('3 of 3 selected')
  })

  it('click, ctrl+click and shift+click select', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[0]!)
    expect(selectedPaths()).toEqual(['/data/docs'])
    fireEvent.click(rows[2]!, { ctrlKey: true })
    expect(selectedPaths()).toEqual(['/data/docs', '/data/b.txt'])
    // Shift ranges from the last Ctrl-clicked row (the anchor) and replaces the selection.
    fireEvent.click(rows[1]!, { shiftKey: true })
    expect(selectedPaths()).toEqual(['/data/a.png', '/data/b.txt'])
  })

  it('offers a zip link for a multi-selection and a single folder, a plain download for one file', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    expect(screen.queryByTestId('download-zip')).toBeNull()

    fireEvent.click(rows[2]!)
    expect(screen.queryByTestId('download-zip')).toBeNull()
    expect(screen.getByTestId('download-file').getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/data/b.txt?download=1')

    fireEvent.click(rows[1]!, { ctrlKey: true })
    expect(screen.getByTestId('download-zip').getAttribute('href')).toBe(
      '/api/v1/nodes/node-a/zip?path=%2Fdata%2Fa.png&path=%2Fdata%2Fb.txt&name=node-a-files.zip',
    )

    fireEvent.click(rows[0]!)
    expect(screen.getByTestId('download-zip').getAttribute('href')).toBe(
      '/api/v1/nodes/node-a/zip?path=%2Fdata%2Fdocs&name=docs.zip',
    )
  })

  it('zips the folder itself when every entry is selected', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    expect(screen.getByTestId('download-zip').getAttribute('href')).toBe('/api/v1/nodes/node-a/zip?path=%2Fdata&name=data.zip')
    expect(screen.getByTestId('download-zip').getAttribute('download')).toBe('data.zip')
  })

  it('disables the zip link with an explanation when the selection is too large', async () => {
    const big = Array.from({ length: 400 }, (_, i) => entry(`file-number-${String(i).padStart(4, '0')}.txt`, {}, '/data'))
    mockHub({ list: () => json(200, { node: 'node-a', path: '/data', entries: big, cached: false }) })
    mount()
    const rows = await screen.findAllByTestId('file-row')
    // 399 of 400 entries: no folder shortcut, and the URL is far past the limit.
    press('a', { ctrlKey: true })
    fireEvent.click(rows[0]!, { ctrlKey: true })
    expect(screen.getByTestId('item-count').textContent).toBe('399 of 400 selected')
    const zip = screen.getByTestId('download-zip')
    expect(zip.tagName).toBe('SPAN')
    expect(zip.getAttribute('aria-disabled')).toBe('true')
    expect(zip.getAttribute('title')).toMatch(/too large to zip/)
  })

  it('keeps sort headers in the tab order and returns focus to the list on arrow keys', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const header = screen.getByRole('button', { name: 'Name' })
    expect(header.tabIndex).toBe(0)
    header.focus()
    fireEvent.keyDown(header, { key: 'ArrowDown' })
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
    expect(selectedPaths()).toEqual(['/data/docs'])
  })

  it('Enter opens a folder (router), Backspace goes up', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('Enter')
    expect(window.location.pathname).toBe('/n/node-a/data/docs')
    // This page was mounted for /data (the test has no router), so Backspace goes to its parent.
    press('Backspace')
    expect(window.location.pathname).toBe('/n/node-a/')
  })

  it('ignores shortcuts while typing in an input', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const input = document.createElement('input')
    document.body.appendChild(input)
    input.focus()
    fireEvent.keyDown(input, { key: 'Backspace' })
    fireEvent.keyDown(input, { key: 'a', ctrlKey: true })
    expect(window.location.pathname).toBe('/n/node-a/data')
    expect(selectedPaths()).toEqual([])
    input.remove()
  })

  it('remembers the view per folder', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Grid view' }))
    expect(screen.getByTestId('file-grid')).toBeTruthy()
    expect(getPrefs().folder_views).toEqual([{ node_id: 'id-a', path: '/data', view: 'grid' }])
    cleanup()
    mockHub()
    mount()
    await screen.findByTestId('file-grid')
    expect(screen.getAllByTestId('file-tile')).toHaveLength(3)
  })

  it('sorts by clicking a header and persists it', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: /^Size/ }))
    expect(rowPaths()).toEqual(['/data/docs', '/data/a.png', '/data/b.txt'])
    fireEvent.click(screen.getByRole('button', { name: /^Size/ }))
    expect(rowPaths()).toEqual(['/data/docs', '/data/b.txt', '/data/a.png'])
    expect(getPrefs().sort).toEqual({ key: 'size', dir: 'desc' })
  })

  it('shows the cached index of an offline node with a banner', async () => {
    const hub = mockHub({ node: node({ online: false, last_seen_ms: Date.now() - 5 * 60_000 }), list: cachedList })
    mount()
    await screen.findAllByTestId('file-row')
    expect(hub.some((u) => u.includes('/list?'))).toBe(true)
    expect(rowPaths()).toEqual(['/data/docs', '/data/a.png', '/data/b.txt'])
    const banner = screen.getByTestId('offline-banner')
    expect(banner.textContent).toContain(
      'node-a is offline (last seen 5 min ago). Showing the cached index; it may be out of date.',
    )
    expect(document.querySelector('.folder')?.classList.contains('is-cached')).toBe(true)
    expect(document.querySelector('.browser')?.classList.contains('is-offline')).toBe(true)
  })

  it('disables downloads, zips and drag-out on a cached listing, each with its reason', async () => {
    mockHub({ node: node({ online: false }), list: cachedList })
    mount()
    const rows = await screen.findAllByTestId('file-row')
    const reason = 'node-a is offline. Downloads need the node online.'

    // Names of files are inert, with the reason attached; folders still navigate.
    const fileLink = rows[2]!.querySelector('a')!
    expect(fileLink.hasAttribute('href')).toBe(false)
    expect(fileLink.getAttribute('aria-disabled')).toBe('true')
    expect(fileLink.getAttribute('title')).toBe(reason)
    expect(fileLink.getAttribute('aria-description')).toBe(reason)
    expect(rows[0]!.querySelector('a')?.getAttribute('href')).toBe('/n/node-a/data/docs')
    expect(rows.every((r) => r.getAttribute('draggable') === 'false')).toBe(true)

    // The toolbar's download controls explain themselves too.
    fireEvent.click(rows[2]!)
    const download = screen.getByTestId('download-file')
    expect(download.tagName).toBe('SPAN')
    expect(download.getAttribute('aria-disabled')).toBe('true')
    expect(download.getAttribute('title')).toBe(reason)
    expect(download.getAttribute('aria-description')).toBe(reason)
    fireEvent.click(rows[1]!, { ctrlKey: true })
    const zip = screen.getByTestId('download-zip')
    expect(zip.getAttribute('aria-disabled')).toBe('true')
    expect(zip.getAttribute('title')).toBe(reason)
    expect(zip.hasAttribute('href')).toBe(false)

    // Opening a file (Enter) must not start a download either.
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    press('Escape')
    press('ArrowDown')
    press('ArrowDown')
    press('Enter')
    expect(click).not.toHaveBeenCalled()
  })

  it('keeps folder navigation working in the cached index', async () => {
    mockHub({ node: node({ online: false }), list: cachedList })
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('Enter')
    expect(window.location.pathname).toBe('/n/node-a/data/docs')
  })

  it('says so when an offline node has no index for the folder, with a way up', async () => {
    mockHub({
      node: node({ online: false, last_seen_ms: Date.now() - 3 * 3_600_000 }),
      list: () => json(503, { error: { code: 'node_offline', message: "node-a is offline and this folder isn't in the index" } }),
    })
    mount('/data/docs')
    const panel = await screen.findByTestId('not-in-index')
    expect(panel.textContent).toContain("node-a is offline (last seen 3 h ago), and this folder isn't in the index.")
    expect(panel.querySelector('a')?.getAttribute('href')).toBe('/n/node-a/data')
    expect(screen.queryByTestId('folder-error')).toBeNull()
  })

  it('swaps the cached listing for the live one when the node comes back', async () => {
    const hub = mockHub({ node: node({ online: false }), list: cachedList })
    mount()
    await screen.findByTestId('offline-banner')
    expect(screen.getAllByTestId('file-row')).toHaveLength(3)

    // Back online: the next node poll flips the flag, and the folder is fetched again.
    const live = [entry('b.txt', { size: 2048, category: 'document' }, '/data'), entry('new-file.txt', {}, '/data')]
    hub.state.node = node({ online: true })
    hub.state.list = () => json(200, { node: 'node-a', path: '/data', entries: live, cached: false })
    act(() => void document.dispatchEvent(new Event('visibilitychange')))

    await waitFor(() => expect(screen.queryByTestId('offline-banner')).toBeNull())
    expect(rowPaths()).toEqual(['/data/b.txt', '/data/new-file.txt'])
    expect(document.querySelector('.folder')?.classList.contains('is-cached')).toBe(false)
    // Downloads work again.
    expect(screen.getAllByTestId('file-row')[0]!.querySelector('a')?.getAttribute('href')).toContain('/raw/data/b.txt')
    expect(hub.filter((u) => u.includes('/list?'))).toHaveLength(2)
  })

  it('switches to the cached index when a live node drops', async () => {
    const hub = mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(screen.queryByTestId('offline-banner')).toBeNull()

    hub.state.node = node({ online: false })
    hub.state.list = cachedList
    act(() => void document.dispatchEvent(new Event('visibilitychange')))
    expect(await screen.findByTestId('offline-banner')).toBeTruthy()
    expect(screen.getAllByTestId('file-row')).toHaveLength(3)
  })

  it('explains errors by code', async () => {
    mockHub({
      list: () => json(403, { error: { code: 'permission_denied', message: 'os error 13' } }),
    })
    mount('/root')
    const panel = await screen.findByTestId('folder-error')
    expect(panel.textContent).toContain('Permission denied')
    expect(screen.getByTestId('folder-error-code').textContent).toBe('permission_denied')
  })

  it('says when a path is a file', async () => {
    mockHub({
      list: () => json(400, { error: { code: 'not_a_directory', message: 'not a directory' } }),
    })
    mount('/data/b.txt')
    const panel = await screen.findByTestId('folder-error')
    expect(panel.textContent).toContain('b.txt is a file')
    expect(panel.querySelector('a[download]')?.getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/data/b.txt?download=1')
  })

  it('says when the node does not exist', async () => {
    mockHub()
    render(
      <NodesProvider>
        <BrowserPage node="ghost" path="/" />
      </NodesProvider>,
    )
    await waitFor(() => expect(screen.getByTestId('node-missing')).toBeTruthy())
  })

  it('shows an empty-folder state', async () => {
    mockHub({ list: () => json(200, { node: 'node-a', path: '/data', entries: [], cached: false }) })
    mount()
    expect(await screen.findByTestId('empty-folder')).toBeTruthy()
  })
})
