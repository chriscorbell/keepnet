import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { registerUnsavedEdit, setDiscardAsker } from '../../app/unsaved'
import { resetPins } from '../library/pins'
import { resetRecent } from '../library/recent'
import { resetRecentEntries } from './recentEntries'
import { HomePage } from './HomePage'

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
    entry: { name: string; size: number } | null
    disabled: boolean
    canPrev: boolean
    canNext: boolean
    onStep: (d: -1 | 1) => void
    onClose: () => void
    menuItems?: { action: string; label: string; reason: string | null }[]
    onMenuAction?: (entry: { name: string; path: string }, action: string) => void
  }) => (
    <section aria-label="Quick look" data-testid="quicklook" data-disabled={p.disabled ? 'true' : 'false'}>
      <span data-testid="ql-entry">{p.entry ? `${p.node}:${p.entry.name}:${p.entry.size}` : 'none'}</span>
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
        <button key={m.action} type="button" aria-disabled={m.reason ? true : undefined} onClick={() => p.entry && p.onMenuAction?.({ name: p.entry.name, path: `/${p.entry.name}` }, m.action)}>
          {`menu: ${m.label}`}
        </button>
      ))}
    </section>
  ),
}))

interface N {
  id: string
  name: string
  online: boolean
  revoked: boolean
  last_seen_ms: number | null
  os: string
  arch: string
  volumes: unknown[]
  home_path: string | null
  start_path: string | null
  places: unknown[]
}
const node = (name: string, over: Partial<N> = {}): N => ({
  id: `id-${name}`,
  name,
  online: true,
  revoked: false,
  last_seen_ms: Date.now(),
  os: 'linux',
  arch: 'x86_64',
  volumes: [{ mount_point: '/', label: '/', fs_type: 'ext4', total_bytes: 1000, free_bytes: 400, used_bytes: 600, removable: false, read_only: false }],
  home_path: null,
  start_path: null,
  places: [],
  ...over,
})

let nodes: N[] = []
let nodesStatus: 'loading' | 'ready' = 'ready'
vi.mock('../nodes/nodes', () => ({
  useNodes: () => ({ nodes, status: nodesStatus, error: null, refresh: () => undefined }),
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const recentItem = (node: string, path: string, over: Record<string, unknown> = {}) => ({
  node,
  path,
  name: path.split('/').pop(),
  category: 'document',
  action: 'previewed',
  at_ms: Date.now() - 60_000,
  ...over,
})

let recent: unknown[]
let pins: unknown[]
let statCalls: string[]
let missing: Set<string>

beforeEach(() => {
  nodes = [node('node-a', { start_path: '/home/alice' }), node('node-b', { online: false, last_seen_ms: Date.now() - 3_600_000 })]
  nodesStatus = 'ready'
  recent = [
    recentItem('node-a', '/home/alice/docs/report.txt'),
    recentItem('node-a', '/home/alice/pics/cat.png', { category: 'image' }),
    recentItem('node-b', '/srv/old/notes.md'),
  ]
  pins = [{ id: 1, node: 'node-a', path: '/home/alice/docs', name: 'docs', kind: 'dir', category: 'folder', created_at_ms: 1 }]
  statCalls = []
  missing = new Set()
  notices.error.mockReset()
  resetPins()
  resetRecent()
  resetRecentEntries()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/')
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      if (url === '/api/v1/pins') return json(200, { pins })
      if (url.startsWith('/api/v1/recent')) return json(200, { items: recent })
      const stat = /^\/api\/v1\/nodes\/([^/]+)\/stat\?path=(.*)$/.exec(url)
      if (stat) {
        const path = decodeURIComponent(stat[2]!)
        statCalls.push(`${stat[1]}:${path}`)
        if (missing.has(path)) return json(404, { error: { code: 'not_found', message: 'gone' } })
        return json(200, {
          node: stat[1],
          entry: { name: path.split('/').pop(), path, kind: 'file', category: path.endsWith('.png') ? 'image' : 'document', size: 1234, mtime_ms: 5 },
        })
      }
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const mount = () => render(<HomePage />)
const cards = () => screen.getAllByTestId('recent-card')
const card = (name: string) => cards().find((c) => c.textContent?.includes(name))!
const openButton = (name: string) => card(name).querySelector<HTMLButtonElement>('.rc-open')!

describe('Home', () => {
  it('shows a card per machine with status, system, and a link to its start folder', async () => {
    mount()
    const machines = screen.getAllByTestId('machine-card')
    expect(machines).toHaveLength(2)
    const a = machines[0]!
    expect(within(a).getByTestId('machine-status').textContent).toBe('Online')
    expect(a.textContent).toContain('Linux · x86_64')
    expect(within(a).getByTestId('machine-link').getAttribute('href')).toBe('/n/node-a/home/alice')
    const b = machines[1]!
    expect(b.getAttribute('data-online')).toBe('false')
    expect(within(b).getByTestId('machine-status').textContent).toMatch(/^Offline · last seen 1 h ago$/)
    expect(within(b).getByTestId('machine-link').getAttribute('href')).toBe('/n/node-b/')
    await screen.findAllByTestId('recent-card')
  })

  it("uses the owner's own start folder for a machine", async () => {
    resetPrefsForTest({ ...DEFAULT_PREFS, start_folders: { 'id-node-a': '/srv/mine' } })
    mount()
    expect(within(screen.getAllByTestId('machine-card')[0]!).getByTestId('machine-link').getAttribute('href')).toBe('/n/node-a/srv/mine')
    await screen.findAllByTestId('recent-card')
  })

  it('lists starred folders as links with their machine', async () => {
    mount()
    const pin = await screen.findByTestId('home-starred-item')
    expect(pin.getAttribute('href')).toBe('/n/node-a/home/alice/docs')
    expect(pin.textContent).toContain('docs')
    expect(pin.textContent).toContain('node-a')
  })

  it('hides the Starred section when nothing is starred', async () => {
    pins = []
    mount()
    await screen.findAllByTestId('recent-card')
    expect(screen.queryByTestId('home-starred')).toBeNull()
  })

  it('lists starred files too; a file opens in the viewer and a folder stays a link', async () => {
    pins = [
      ...(pins as unknown[]),
      { id: 2, node: 'node-a', path: '/home/alice/docs/budget.txt', name: 'budget.txt', kind: 'file', category: 'document', created_at_ms: 2 },
      { id: 3, node: 'node-a', path: '/home/alice/docs/plan.txt', name: 'plan.txt', kind: 'file', category: 'document', created_at_ms: 3 },
    ]
    mount()
    const items = await screen.findAllByTestId('home-starred-item')
    expect(items.map((i) => i.getAttribute('data-kind'))).toEqual(['dir', 'file', 'file'])
    expect(items[0]!.tagName).toBe('A')
    expect(items[1]!.tagName).toBe('BUTTON')
    expect(screen.queryByTestId('quicklook')).toBeNull()

    fireEvent.click(items[1]!)
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:budget.txt:1234'))
    expect(items[1]!.className).toContain('is-selected')
    // Stepping goes through the starred files (not the recent ones), and stops at the ends.
    expect((screen.getByRole('button', { name: 'Prev' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:plan.txt:1234'))
    expect((screen.getByRole('button', { name: 'Next' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('the viewer’s menu on a starred file offers Remove from Starred, which unstars it', async () => {
    pins = [{ id: 2, node: 'node-a', path: '/home/alice/docs/budget.txt', name: 'budget.txt', kind: 'file', category: 'document', created_at_ms: 2 }]
    const deleted: string[] = []
    const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, i?: RequestInit) => {
        if (u.startsWith('/api/v1/pins/') && i?.method === 'DELETE') {
          deleted.push(u)
          return new Response(null, { status: 204 })
        }
        return base(u, i)
      }),
    )
    mount()
    fireEvent.click(await screen.findByTestId('home-starred-item'))
    await screen.findByTestId('ql-entry')
    fireEvent.click(screen.getByRole('button', { name: 'menu: Remove from Starred' }))
    await waitFor(() => expect(deleted).toEqual(['/api/v1/pins/2']))
  })

  it('shows the add-a-node empty state when there are no machines', () => {
    nodes = []
    mount()
    expect(screen.getByTestId('home-empty').textContent).toContain('Add a node')
  })

  it('says so when nothing was opened yet', async () => {
    recent = []
    mount()
    expect(await screen.findByTestId('home-recent-empty')).toBeTruthy()
  })
})

describe('Recent files', () => {
  it('lists them newest first across machines, each with its folder and machine', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    expect(cards().map((c) => c.getAttribute('data-path'))).toEqual(['/home/alice/docs/report.txt', '/home/alice/pics/cat.png', '/srv/old/notes.md'])
    const link = within(card('report.txt')).getByRole('link', { name: 'Show report.txt in its folder' })
    expect(link.getAttribute('href')).toBe('/n/node-a/home/alice/docs')
    expect(card('report.txt').textContent).toContain('node-a')
  })

  it('stats files on online machines and shows a thumbnail once it has the entry', async () => {
    mount()
    await waitFor(() => expect(screen.getAllByTestId('thumb')).toHaveLength(1))
    expect(statCalls.sort()).toEqual(['node-a:/home/alice/docs/report.txt', 'node-a:/home/alice/pics/cat.png'])
  })

  it('dims files on an offline machine with the reason, and never asks that machine', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    const c = card('notes.md')
    expect(c.className).toContain('is-dim')
    expect(within(c).getByTestId('recent-when').textContent).toBe('node-b is offline')
    await waitFor(() => expect(statCalls.length).toBe(2))
    expect(statCalls.some((s) => s.startsWith('node-b'))).toBe(false)
  })

  it('a click selects without opening quick look', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.click(openButton('report.txt'))
    expect(openButton('report.txt').getAttribute('aria-pressed')).toBe('true')
    expect(card('report.txt').className).toContain('is-selected')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    fireEvent.click(openButton('cat.png'))
    expect(openButton('report.txt').getAttribute('aria-pressed')).toBe('false')
    expect(openButton('cat.png').getAttribute('aria-pressed')).toBe('true')
  })

  it('a double-click opens quick look with the file as the machine reports it', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('report.txt'))
    expect((await screen.findByTestId('ql-entry')).textContent).toBe('node-a:report.txt:1234')
    expect(screen.getByTestId('quicklook').getAttribute('data-disabled')).toBe('false')
  })

  it('the viewer’s menu has Show in folder and Download; Show in folder leaves for the folder', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('report.txt'))
    await screen.findByTestId('ql-entry')
    expect(screen.getByRole('button', { name: 'menu: Download' }).getAttribute('aria-disabled')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'menu: Show in folder' }))
    // The page unmounts (the viewer with it) when the route changes; nothing closes it before that.
    expect(window.location.pathname).toMatch(/^\/n\/node-a\//)
  })

  it('Show in folder with unsaved edits asks once, and the viewer stays open when the answer is no', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('report.txt'))
    await screen.findByTestId('ql-entry')
    const before = window.location.pathname
    const answers = [false, true]
    const ask = vi.fn(async () => answers.shift() ?? true)
    const removeAsker = setDiscardAsker(ask)
    const removeEdit = registerUnsavedEdit({ node: 'node-a', path: '/report.txt', name: 'report.txt' })
    try {
      fireEvent.click(screen.getByRole('button', { name: 'menu: Show in folder' }))
      await waitFor(() => expect(ask).toHaveBeenCalledTimes(1))
      await act(async () => undefined)
      expect(screen.getByTestId('quicklook')).toBeTruthy()
      expect(window.location.pathname).toBe(before)
      fireEvent.click(screen.getByRole('button', { name: 'menu: Show in folder' }))
      await waitFor(() => expect(window.location.pathname).toMatch(/^\/n\/node-a\//))
      expect(ask).toHaveBeenCalledTimes(2)
    } finally {
      removeEdit()
      removeAsker()
    }
  })

  it('an offline machine’s file can’t be downloaded from the viewer’s menu', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('notes.md'))
    await screen.findByTestId('ql-entry')
    expect(screen.getByRole('button', { name: 'menu: Download' }).getAttribute('aria-disabled')).toBe('true')
  })

  it('Enter opens quick look, and Escape closes it', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    const button = openButton('report.txt')
    button.focus()
    fireEvent.keyDown(button, { key: 'Enter' })
    expect(await screen.findByTestId('quicklook')).toBeTruthy()
    fireEvent.keyDown(button, { key: 'Escape' })
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('a tap opens quick look on a touch screen', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('pointer: coarse') || query.includes('max-width'),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }))
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.click(openButton('report.txt'))
    expect(await screen.findByTestId('quicklook')).toBeTruthy()
  })

  it('opens an offline machine file in a disabled quick look from what the list knows', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('notes.md'))
    expect((await screen.findByTestId('ql-entry')).textContent).toBe('node-b:notes.md:0')
    expect(screen.getByTestId('quicklook').getAttribute('data-disabled')).toBe('true')
  })

  it('arrow keys move the selection, and quick look follows it; the order stays put while it is open', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    const first = openButton('report.txt')
    first.focus()
    fireEvent.keyDown(first, { key: 'ArrowRight' })
    expect(openButton('cat.png').getAttribute('aria-pressed')).toBe('true')
    expect(document.activeElement).toBe(openButton('cat.png'))
    fireEvent.keyDown(openButton('cat.png'), { key: 'Enter' })
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:cat.png:1234'))
    // The list refetches after quick look records the file; its order must not shuffle under the viewer.
    recent = [recentItem('node-a', '/home/alice/pics/cat.png', { category: 'image' }), ...(recent as unknown[]).slice(0, 1), ...(recent as unknown[]).slice(2)]
    fireEvent.click(screen.getByRole('button', { name: 'Prev' }))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:report.txt:1234'))
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:cat.png:1234'))
    expect((screen.getByRole('button', { name: 'Prev' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it('Show in folder, from the link and from the menu, goes to the containing folder', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.click(within(card('report.txt')).getByTestId('recent-folder-link'))
    expect(window.location.pathname).toBe('/n/node-a/home/alice/docs')

    window.history.replaceState(null, '', '/')
    fireEvent.click(within(card('cat.png')).getByRole('button', { name: 'Actions for cat.png' }))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Show in folder' }))
    expect(window.location.pathname).toBe('/n/node-a/home/alice/pics')
  })

  it('a right-click opens the actions menu; downloads are not offered for an offline machine', async () => {
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.contextMenu(card('report.txt'))
    expect(screen.getByRole('menuitem', { name: 'Download' })).toBeTruthy()
    cleanup()
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.contextMenu(card('notes.md'))
    expect(screen.getByRole('menuitem', { name: 'Show in folder' })).toBeTruthy()
    expect(screen.queryByRole('menuitem', { name: 'Download' })).toBeNull()
  })

  it('a file the machine no longer has is dimmed, and opening it says so instead', async () => {
    missing.add('/home/alice/docs/report.txt')
    mount()
    await waitFor(() => expect(within(card('report.txt')).getByTestId('recent-when').textContent).toBe('No longer on node-a'))
    expect(card('report.txt').className).toContain('is-dim')
    await act(async () => {
      fireEvent.doubleClick(openButton('report.txt'))
    })
    expect(notices.error).toHaveBeenCalledWith('report.txt is no longer on node-a.')
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('keeps showing a file whose stat was not answered, and still opens it', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (url === '/api/v1/pins') return json(200, { pins })
        if (url.startsWith('/api/v1/recent')) return json(200, { items: recent })
        return json(500, { error: { code: 'internal', message: 'boom' } })
      }),
    )
    mount()
    await screen.findAllByTestId('recent-card')
    fireEvent.doubleClick(openButton('report.txt'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:report.txt:0'))
  })

  it('asks a machine that failed a stat once more when quick look opens, and not again on every render', async () => {
    let stats = 0
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (url === '/api/v1/pins') return json(200, { pins })
        if (url.startsWith('/api/v1/recent')) return json(200, { items: recent })
        if (url.includes('/stat?')) stats++
        return json(500, { error: { code: 'permission_denied', message: 'no' } })
      }),
    )
    mount()
    await screen.findAllByTestId('recent-card')
    await waitFor(() => expect(stats).toBe(2))
    fireEvent.doubleClick(openButton('report.txt'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:report.txt:0'))
    await new Promise((r) => setTimeout(r, 100))
    expect(stats).toBe(3)
  })

  it('stats at most four files at once, each once', async () => {
    recent = Array.from({ length: 12 }, (_, i) => recentItem('node-a', `/home/alice/f${i}.txt`))
    const asked: string[] = []
    let inFlight = 0
    let most = 0
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (url === '/api/v1/pins') return json(200, { pins })
        if (url.startsWith('/api/v1/recent')) return json(200, { items: recent })
        const stat = /\/stat\?path=(.*)$/.exec(url)
        if (!stat) return json(404, { error: { code: 'not_found', message: 'no' } })
        const path = decodeURIComponent(stat[1]!)
        asked.push(path)
        inFlight++
        most = Math.max(most, inFlight)
        await new Promise((r) => setTimeout(r, 5))
        inFlight--
        return json(200, { node: 'node-a', entry: { name: path.split('/').pop(), path, kind: 'file', category: 'document', size: 1, mtime_ms: 5 } })
      }),
    )
    mount()
    await screen.findAllByTestId('recent-card')
    await waitFor(() => expect(asked.length).toBe(12))
    await new Promise((r) => setTimeout(r, 50))
    expect(asked.length).toBe(12)
    expect(new Set(asked).size).toBe(12)
    expect(most).toBeLessThanOrEqual(4)
  })
})
