import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { NodesProvider } from '../nodes/nodes'
import { BrowserPage } from './BrowserPage'
import { entry, folder } from './testData'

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
  ...over,
})

const files: FileEntry[] = [
  entry('b.txt', { size: 2048, category: 'document' }, '/data'),
  folder('docs', {}, '/data'),
  entry('a.png', { size: 10, category: 'image' }, '/data'),
]

function mockHub(opts: { node?: NodeSummary; list?: () => Response } = {}) {
  const requests: string[] = []
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      requests.push(String(url))
      if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return json(200, { nodes: [opts.node ?? node()] })
      if (url.includes('/list?')) {
        return opts.list?.() ?? json(200, { node: 'node-a', path: '/data', entries: files, cached: false })
      }
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  return requests
}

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
    expect(window.localStorage.getItem('keepnet:view:node-a:/data')).toBe('grid')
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
    expect(JSON.parse(window.localStorage.getItem('keepnet:sort')!)).toEqual({ key: 'size', dir: 'desc' })
  })

  it('shows an offline panel without listing the folder', async () => {
    const requests = mockHub({ node: node({ online: false, last_seen_ms: Date.now() - 3 * 3_600_000 }) })
    mount()
    const panel = await screen.findByTestId('offline-panel')
    expect(panel.textContent).toContain('node-a is offline (last seen 3 h ago). Browsing needs the node online for now.')
    expect(requests.some((u) => u.includes('/list?'))).toBe(false)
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
