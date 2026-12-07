import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetPrefsForTest } from '../../app/prefs'
import { resetRecentEntries } from '../home/recentEntries'
import { resetPins } from './pins'
import StarredPage from './StarredPage'

const notices = { error: vi.fn(), info: vi.fn() }
vi.mock('../fileops/FileOpsProvider', () => ({ useNotices: () => notices }))
vi.mock('../preview/Thumb', () => ({
  useThumbExtensions: () => new Set(['png']),
  wantsThumb: (e: { name: string; size: number }) => e.name.endsWith('.png') && e.size > 0,
  Thumb: ({ entry }: { entry: { name: string } }) => <span data-testid="thumb">{entry.name}</span>,
}))
vi.mock('../preview/QuickLook', () => ({
  QuickLook: (p: {
    node: string
    entry: { name: string } | null
    canPrev: boolean
    canNext: boolean
    onStep: (d: -1 | 1) => void
    onClose: () => void
    menuItems?: { action: string; label: string }[]
    onMenuAction?: (entry: { name: string; path: string }, action: string) => void
  }) => (
    <section aria-label="Quick look" data-testid="quicklook">
      <span data-testid="ql-entry">{p.entry ? `${p.node}:${p.entry.name}` : 'none'}</span>
      <button type="button" disabled={!p.canPrev} onClick={() => p.onStep(-1)}>
        Prev
      </button>
      <button type="button" disabled={!p.canNext} onClick={() => p.onStep(1)}>
        Next
      </button>
      <button type="button" onClick={p.onClose}>
        Close
      </button>
      {p.menuItems?.map((m) => (
        <button key={m.action} type="button" onClick={() => p.entry && p.onMenuAction?.({ name: p.entry.name, path: `/${p.entry.name}` }, m.action)}>
          {`menu: ${m.label}`}
        </button>
      ))}
    </section>
  ),
}))

let nodes: { id: string; name: string; online: boolean; revoked: boolean }[]
vi.mock('../nodes/nodes', () => ({
  useNodes: () => ({ nodes, status: 'ready', error: null, refresh: () => undefined }),
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const pinOf = (id: number, node: string, path: string, kind: 'dir' | 'file', category = kind === 'dir' ? 'folder' : 'document') => ({
  id,
  node,
  path,
  name: path.split('/').pop(),
  kind,
  category,
  created_at_ms: id * 1000,
})

let pins: unknown[]
let missing: Set<string>
let deleted: string[]
let loadFails: boolean

beforeEach(() => {
  nodes = [
    { id: 'id-a', name: 'node-a', online: true, revoked: false },
    { id: 'id-b', name: 'node-b', online: false, revoked: false },
  ]
  pins = [
    pinOf(1, 'node-a', '/home/alice/docs', 'dir'),
    pinOf(2, 'node-a', '/home/alice/docs/report.txt', 'file'),
    pinOf(3, 'node-a', '/home/alice/pics/cat.png', 'file', 'image'),
    pinOf(4, 'node-b', '/srv/old/notes.md', 'file'),
  ]
  missing = new Set()
  deleted = []
  loadFails = false
  notices.error.mockReset()
  notices.info.mockReset()
  resetPins()
  resetRecentEntries()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/starred')
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === '/api/v1/pins' && (init?.method ?? 'GET') === 'GET') return loadFails ? json(500, { error: { code: 'internal', message: 'no' } }) : json(200, { pins })
      if (url === '/api/v1/pins' && init?.method === 'POST') {
        const body = JSON.parse(init.body as string) as { node: string; path: string; kind: 'dir' | 'file' }
        return json(200, pinOf(100, body.node, body.path, body.kind))
      }
      if (url.startsWith('/api/v1/pins/') && init?.method === 'DELETE') {
        deleted.push(url)
        return new Response(null, { status: 204 })
      }
      const stat = /^\/api\/v1\/nodes\/([^/]+)\/stat\?path=(.*)$/.exec(url)
      if (stat) {
        const path = decodeURIComponent(stat[2]!)
        if (missing.has(path)) return json(404, { error: { code: 'not_found', message: 'gone' } })
        return json(200, { node: stat[1], entry: { name: path.split('/').pop(), path, kind: 'file', category: 'document', size: 99, mtime_ms: 5 } })
      }
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const rows = () => screen.getAllByTestId('starred-row')
const row = (name: string) => rows().find((r) => r.querySelector('.starred-name')?.textContent === name)!
const open = (name: string) => row(name).querySelector<HTMLButtonElement>('.starred-open')!

describe('the Starred page', () => {
  it('lists folders and files, newest star first, each with its machine and folder', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    expect(rows().map((r) => r.querySelector('.starred-name')!.textContent)).toEqual(['notes.md', 'cat.png', 'report.txt', 'docs'])
    expect(rows().map((r) => r.getAttribute('data-kind'))).toEqual(['file', 'file', 'file', 'dir'])
    const report = row('report.txt')
    expect(within(report).getByText('node-a')).toBeTruthy()
    expect(within(report).getByTestId('starred-folder-link').getAttribute('href')).toBe('/n/node-a/home/alice/docs')
    expect(screen.getByTestId('starred-page')).toBeTruthy()
  })

  it('dims files on an offline machine, with the reason', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    expect(row('notes.md').className).toContain('is-dim')
    expect(row('notes.md').textContent).toContain('node-b is offline')
    expect(row('report.txt').className).not.toContain('is-dim')
  })

  it('a click selects without opening; a double-click on a file opens the viewer over the list', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.click(open('report.txt'))
    expect(open('report.txt').getAttribute('aria-pressed')).toBe('true')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    fireEvent.doubleClick(open('report.txt'))
    expect(await screen.findByTestId('quicklook')).toBeTruthy()
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:report.txt'))
    // The list is still there under it.
    expect(screen.getByTestId('starred-list')).toBeTruthy()
  })

  it('Enter opens a file, Escape closes the viewer and gives the row the keyboard back', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    const button = open('report.txt')
    button.focus()
    fireEvent.keyDown(button, { key: 'Enter' })
    expect(await screen.findByTestId('quicklook')).toBeTruthy()
    fireEvent.keyDown(button, { key: 'Escape' })
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('a folder navigates instead of opening the viewer', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.doubleClick(open('docs'))
    expect(window.location.pathname).toBe('/n/node-a/home/alice/docs')
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('a tap opens a file on a touch screen', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('pointer: coarse') || query.includes('max-width'),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }))
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.click(open('report.txt'))
    expect(await screen.findByTestId('quicklook')).toBeTruthy()
  })

  it('the viewer steps through the starred files only, in page order', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.doubleClick(open('cat.png'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:cat.png'))
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:report.txt'))
    // report.txt is the last file: the folder after it isn't a stop.
    expect((screen.getByRole('button', { name: 'Next' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Prev' }))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:cat.png'))
  })

  it('a file the machine no longer has says so instead of opening', async () => {
    missing.add('/home/alice/docs/report.txt')
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    await waitFor(() => expect(row('report.txt').textContent).toContain('No longer on node-a'))
    fireEvent.doubleClick(open('report.txt'))
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(notices.error).toHaveBeenCalledWith('report.txt is no longer on node-a.')
  })

  it('shows a thumbnail for an image once the machine has answered', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    expect(await within(row('cat.png')).findByTestId('thumb')).toBeTruthy()
  })

  it('the row menu has Open or Quick look, Show in folder, Download (online files) and Remove from Starred', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    const labelsOf = (name: string) => {
      fireEvent.click(within(row(name)).getByRole('button', { name: `Actions for ${name}` }))
      const items = screen.getAllByRole('menuitem').map((i) => i.textContent)
      fireEvent.click(within(row(name)).getByRole('button', { name: `Actions for ${name}` }))
      return items
    }
    expect(labelsOf('report.txt')).toEqual(['Quick look', 'Show in folder', 'Download', 'Remove from Starred'])
    expect(labelsOf('docs')).toEqual(['Open', 'Show in folder', 'Remove from Starred'])
    // Offline: no download.
    expect(labelsOf('notes.md')).toEqual(['Quick look', 'Show in folder', 'Remove from Starred'])
  })

  it('Remove from Starred takes the row away at once and tells the hub', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.click(within(row('report.txt')).getByRole('button', { name: 'Actions for report.txt' }))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Remove from Starred' }))
    await waitFor(() => expect(screen.queryByText('report.txt')).toBeNull())
    expect(deleted).toEqual(['/api/v1/pins/2'])
    expect(notices.info).toHaveBeenCalledWith('Removed “report.txt” from Starred')
  })

  it("the viewer's menu follows the star through an unstar and a new star (a new id)", async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.doubleClick(open('report.txt'))
    await screen.findByTestId('quicklook')
    fireEvent.click(await screen.findByRole('button', { name: 'menu: Remove from Starred' }))
    fireEvent.click(await screen.findByRole('button', { name: 'menu: Star' }))
    // The new star has its own id (and, until the hub answers, a stand-in one): the item is starred all the same.
    await waitFor(() => expect(screen.getByRole('button', { name: 'menu: Remove from Starred' })).toBeTruthy())
    expect(screen.queryByRole('button', { name: 'menu: Star' })).toBeNull()
  })

  it('Show in folder goes to the folder that holds a file', async () => {
    render(<StarredPage />)
    await screen.findAllByTestId('starred-row')
    fireEvent.click(within(row('report.txt')).getByRole('button', { name: 'Actions for report.txt' }))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Show in folder' }))
    expect(window.location.pathname).toBe('/n/node-a/home/alice/docs')
  })

  it('says what Starred is for when nothing is starred, and when the hub does not answer', async () => {
    pins = []
    render(<StarredPage />)
    expect(await screen.findByTestId('starred-empty')).toBeTruthy()
    cleanup()
    resetPins()
    loadFails = true
    render(<StarredPage />)
    expect(await screen.findByTestId('starred-error')).toBeTruthy()
  })
})
