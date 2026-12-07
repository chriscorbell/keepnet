import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { notifyFolderChanged } from '../fileops/changes'
import StoragePage from './StoragePage'

const notices = { error: vi.fn(), info: vi.fn() }
vi.mock('../fileops/FileOpsProvider', () => ({ useNotices: () => notices }))
const fileOps = { trash: vi.fn(async () => undefined) }
vi.mock('../fileops/useFileOps', () => ({ useFileOps: () => fileOps }))
const pinsApi = {
  pins: [] as unknown[],
  status: 'ready',
  pin: vi.fn<(node: string, path: string, kind?: string) => Promise<void>>(async () => undefined),
  unpin: vi.fn<(id: number) => Promise<void>>(async () => undefined),
  findPin: (node: string, path: string) => (starred.has(`${node}:${path}`) ? { id: 7, node, path } : undefined),
  toggle: async (node: string, path: string, kind?: string) => {
    const found = pinsApi.findPin(node, path)
    if (found) await pinsApi.unpin(found.id)
    else await pinsApi.pin(node, path, kind)
  },
}
const starred = new Set<string>()
vi.mock('../library/pins', () => ({ usePins: () => pinsApi }))
vi.mock('../preview/Thumb', () => ({
  useThumbExtensions: () => new Set(['png']),
  wantsThumb: (e: { name: string; size: number }) => e.name.endsWith('.png') && e.size > 0,
  Thumb: ({ entry }: { entry: { name: string } }) => <span data-testid="thumb">{entry.name}</span>,
}))
vi.mock('../preview/QuickLook', () => ({
  QuickLook: (p: {
    node: string
    entry: { name: string; size: number; path: string } | null
    disabled: boolean
    canPrev: boolean
    canNext: boolean
    onStep: (d: -1 | 1) => void
    onClose: () => void
    menuItems?: { action: string; label: string; reason: string | null }[]
    onMenuAction?: (entry: { name: string; path: string }, action: string) => void
    onGone?: () => void
  }) => (
    <section aria-label="Quick look" data-testid="quicklook" data-disabled={p.disabled ? 'true' : 'false'}>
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
      {p.entry === null && (
        <button type="button" onClick={p.onGone}>
          Gone
        </button>
      )}
      {p.menuItems?.map((m) => (
        <button
          key={m.action}
          type="button"
          aria-disabled={m.reason ? true : undefined}
          onClick={() => p.entry && p.onMenuAction?.({ name: p.entry.name, path: p.entry.path }, m.action)}
        >
          {`menu: ${m.label}`}
        </button>
      ))}
    </section>
  ),
}))

const volume = (label: string, mount: string, total: number, used: number) => ({
  mount_point: mount,
  label,
  fs_type: 'ext4',
  total_bytes: total,
  used_bytes: used,
  free_bytes: total - used,
  removable: false,
  read_only: false,
})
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
  volumes: [volume('/', '/', 1000, 600)],
  home_path: null,
  start_path: null,
  places: [],
  ...over,
})
let nodes: N[] = []
vi.mock('../nodes/nodes', () => ({
  useNodes: () => ({ nodes, status: 'ready', error: null, refresh: () => undefined }),
}))

const GIB = 1024 ** 3
const largeFile = (nodeName: string, path: string, size: number, over: Record<string, unknown> = {}, online = true) => ({
  node: nodeName,
  online,
  entry: {
    name: path.split('/').pop(),
    path,
    kind: 'file',
    category: path.endsWith('.png') ? 'image' : 'other',
    size,
    mtime_ms: Date.now() - 3_600_000,
    ...over,
  },
})

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

let requests: URL[]
let signals: AbortSignal[]
let respond: (url: URL) => Promise<Response> | Response
let missing: Set<string>

const PAGE1 = [largeFile('node-a', '/data/disk.img', 8 * GIB), largeFile('node-b', '/srv/movie.mkv', 4 * GIB), largeFile('node-a', '/data/pic.png', GIB)]
const PAGE2 = [largeFile('node-b', '/srv/notes.txt', 2048)]

beforeEach(() => {
  nodes = [node('node-a'), node('node-b', { online: false, last_seen_ms: Date.now() - 3_600_000, volumes: [volume('Data', '/mnt/data', 4000, 3800)] })]
  requests = []
  signals = []
  missing = new Set()
  starred.clear()
  notices.error.mockReset()
  fileOps.trash.mockClear()
  pinsApi.pin.mockClear()
  pinsApi.unpin.mockClear()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/storage')
  respond = (url) => {
    if (url.searchParams.get('cursor') === 'next-1') return json(200, { items: PAGE2 })
    const only = url.searchParams.get('node')
    const items = only ? PAGE1.filter((i) => i.node === only) : PAGE1
    return json(200, { items, ...(only ? {} : { next_cursor: 'next-1' }) })
  }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: string, init?: RequestInit) => {
      const url = new URL(input, 'http://hub.test')
      if (url.pathname === '/api/v1/storage/largest') {
        requests.push(url)
        if (init?.signal) signals.push(init.signal)
        return respond(url)
      }
      const stat = /^\/api\/v1\/nodes\/([^/]+)\/stat$/.exec(url.pathname)
      if (stat) {
        const path = url.searchParams.get('path')!
        if (missing.has(path)) return json(404, { error: { code: 'not_found', message: 'gone' } })
        return json(200, { node: stat[1], entry: { name: path.split('/').pop(), path, kind: 'file', category: 'other', size: 1 } })
      }
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const mount = () => render(<StoragePage />)
const rows = () => screen.getAllByTestId('storage-row')
const row = (name: string) => rows().find((r) => within(r).getByTestId('storage-name').textContent === name)!
const open = (name: string) => row(name).querySelector<HTMLButtonElement>('.st-open')!
const names = () => rows().map((r) => within(r).getByTestId('storage-name').textContent)

describe('Storage volumes', () => {
  it('shows each machine with its volumes: used of total, free, and a bar', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const volumes = screen.getByTestId('storage-volumes')
    const cards = within(volumes).getAllByTestId('storage-machine-card')
    expect(cards.map((c) => c.getAttribute('data-node'))).toEqual(['node-a', 'node-b'])
    const a = within(cards[0]!).getByTestId('storage-volume')
    expect(within(a).getByTestId('storage-volume-used').textContent).toBe('600 B used of 1000 B')
    expect(within(a).getByTestId('storage-volume-free').textContent).toBe('400 B free')
    expect(within(a).getByRole('progressbar').getAttribute('aria-valuenow')).toBe('60')
    // The mount point links to the folder.
    expect(within(a).getByRole('link').getAttribute('href')).toBe('/n/node-a/')
  })

  it('turns a bar above 90% to the warning, and keeps a small one calm', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const [calm, full] = screen.getAllByTestId('storage-volume').map((v) => v.querySelector('.st-bar')!)
    expect(calm!.className).not.toContain('is-full')
    expect(full!.className).toContain('is-full')
  })

  it('says an offline machine’s numbers are the last known, and when it was last seen', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const b = screen.getAllByTestId('storage-machine-card')[1]!
    expect(b.getAttribute('data-online')).toBe('false')
    expect(within(b).getByTestId('storage-last-known').textContent).toBe('Last known · seen 1 h ago')
    expect(within(b).getByRole('link', { name: /Data/ }).getAttribute('href')).toBe('/n/node-b/mnt/data')
  })

  it('sums every volume in the summary', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const summary = screen.getByTestId('storage-summary')
    expect(summary.textContent).toContain('4.3 KB')
    expect(summary.textContent).toContain('4.9 KB')
    expect(summary.textContent).toContain('2 machines')
    expect(summary.textContent).toContain('1 offline')
  })
})

describe('Largest files', () => {
  it('asks the hub for the first page without hidden files while they are off, and lists rows in the order it sent', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    expect(requests).toHaveLength(1)
    expect(requests[0]!.search).toBe('?limit=50&exclude_hidden=true')
    expect(names()).toEqual(['disk.img', 'movie.mkv', 'pic.png'])
    const first = row('disk.img')
    expect(within(first).getByTestId('storage-size').textContent).toContain('8 GB')
    expect(within(first).getByTestId('storage-machine').textContent).toBe('node-a')
    expect(within(first).getByTestId('storage-folder-link').getAttribute('href')).toBe('/n/node-a/data')
  })

  it('leaves exclude_hidden out when the hidden-files pref is on', async () => {
    resetPrefsForTest({ ...DEFAULT_PREFS, show_hidden: true })
    mount()
    await screen.findAllByTestId('storage-row')
    expect(requests[0]!.search).toBe('?limit=50')
  })

  it('narrows to one machine, starts over, and aborts the request it no longer wants', async () => {
    let release: (r: Response) => void = () => undefined
    mount()
    await screen.findAllByTestId('storage-row')
    // The next answer is slow; a third choice must win over it.
    respond = (url) => (url.searchParams.get('node') === 'node-a' ? new Promise<Response>((r) => (release = r)) : json(200, { items: PAGE1.filter((i) => i.node === 'node-b') }))
    fireEvent.change(screen.getByTestId('storage-node-filter'), { target: { value: 'node-a' } })
    await waitFor(() => expect(requests).toHaveLength(2))
    expect(requests[1]!.search).toBe('?node=node-a&limit=50&exclude_hidden=true')
    expect(screen.queryAllByTestId('storage-row')).toHaveLength(0)
    fireEvent.change(screen.getByTestId('storage-node-filter'), { target: { value: 'node-b' } })
    await screen.findAllByTestId('storage-row')
    expect(signals[1]!.aborted).toBe(true)
    // The slow answer for node-a arrives late and is ignored.
    await act(async () => release(json(200, { items: PAGE1.filter((i) => i.node === 'node-a') })))
    expect(names()).toEqual(['movie.mkv'])
  })

  it('lists every machine in the filter, marking the offline one', () => {
    mount()
    const options = within(screen.getByTestId('storage-node-filter')).getAllByRole('option').map((o) => o.textContent)
    expect(options).toEqual(['All machines', 'node-a', 'node-b (offline)'])
  })

  it('loads more with the cursor and appends the rows', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.click(screen.getByTestId('storage-load-more'))
    await waitFor(() => expect(names()).toEqual(['disk.img', 'movie.mkv', 'pic.png', 'notes.txt']))
    expect(requests[1]!.searchParams.get('cursor')).toBe('next-1')
    // That was the last page.
    expect(screen.queryByTestId('storage-load-more')).toBeNull()
  })

  it('keeps the rows and offers another try when loading more fails', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    respond = () => json(500, { error: { code: 'internal', message: 'boom' } })
    fireEvent.click(screen.getByTestId('storage-load-more'))
    expect((await screen.findByRole('alert')).textContent).toContain("Couldn't load more")
    expect(rows()).toHaveLength(3)
    respond = () => json(200, { items: PAGE2 })
    fireEvent.click(screen.getByTestId('storage-load-more'))
    await waitFor(() => expect(rows()).toHaveLength(4))
  })

  it('says so when nothing is indexed', async () => {
    respond = () => json(200, { items: [] })
    mount()
    expect(await screen.findByTestId('storage-empty')).toBeTruthy()
  })

  it('shows the error with a retry', async () => {
    respond = () => json(500, { error: { code: 'internal', message: 'boom' } })
    mount()
    await screen.findByTestId('storage-error')
    respond = () => json(200, { items: PAGE1 })
    fireEvent.click(screen.getByTestId('storage-retry'))
    await screen.findAllByTestId('storage-row')
    expect(requests).toHaveLength(2)
  })

  it('dims a file on an offline machine and says why', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    expect(row('movie.mkv').className).toContain('is-dim')
    expect(within(row('movie.mkv')).getByTestId('storage-reason').title).toBe('node-b is offline')
    expect(row('disk.img').className).not.toContain('is-dim')
  })

  it('shows a star on starred files', async () => {
    starred.add('node-a:/data/disk.img')
    mount()
    await screen.findAllByTestId('storage-row')
    expect(within(row('disk.img')).getByTestId('star-badge')).toBeTruthy()
    expect(within(row('movie.mkv')).queryByTestId('star-badge')).toBeNull()
  })

  it('thumbnails images', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    expect(within(row('pic.png')).getByTestId('thumb')).toBeTruthy()
  })
})

describe('Opening a file', () => {
  it('a click selects without opening quick look', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.click(row('disk.img'))
    expect(open('disk.img').getAttribute('aria-pressed')).toBe('true')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    fireEvent.click(row('pic.png'))
    expect(open('disk.img').getAttribute('aria-pressed')).toBe('false')
    expect(open('pic.png').getAttribute('aria-pressed')).toBe('true')
  })

  it('a double-click opens quick look with the entry; stepping walks the list', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('disk.img'))
    expect((await screen.findByTestId('ql-entry')).textContent).toBe('node-a:disk.img')
    expect(screen.getByRole('button', { name: 'Prev' }).hasAttribute('disabled')).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    expect(screen.getByTestId('ql-entry').textContent).toBe('node-b:movie.mkv')
    // The machine is offline: the viewer is told.
    expect(screen.getByTestId('quicklook').getAttribute('data-disabled')).toBe('true')
    fireEvent.click(screen.getByRole('button', { name: 'Close' }))
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('Enter opens quick look and the arrow keys move the selection', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    open('disk.img').focus()
    fireEvent.keyDown(open('disk.img'), { key: 'ArrowDown' })
    expect(open('movie.mkv').getAttribute('aria-pressed')).toBe('true')
    expect(document.activeElement).toBe(open('movie.mkv'))
    fireEvent.keyDown(open('movie.mkv'), { key: 'End' })
    expect(open('pic.png').getAttribute('aria-pressed')).toBe('true')
    fireEvent.keyDown(open('pic.png'), { key: 'Enter' })
    expect((await screen.findByTestId('ql-entry')).textContent).toBe('node-a:pic.png')
  })
})

describe('Row actions', () => {
  const menu = (name: string) => {
    fireEvent.click(within(row(name)).getByRole('button', { name: `Actions for ${name}` }))
    return screen.getByRole('menu', { name: `Actions for ${name}` })
  }

  it('offers quick look, show in folder, star, download and trash', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const items = within(menu('disk.img')).getAllByRole('menuitem').map((i) => i.getAttribute('aria-label'))
    expect(items).toEqual(['Quick look', 'Show in folder', 'Star', 'Download', 'Move to trash'])
  })

  it('Show in folder goes to the folder', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.click(within(menu('disk.img')).getByRole('menuitem', { name: 'Show in folder' }))
    expect(window.location.pathname).toBe('/n/node-a/data')
  })

  it('stars a file and unstars a starred one', async () => {
    starred.add('node-b:/srv/movie.mkv')
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.click(within(menu('disk.img')).getByRole('menuitem', { name: 'Star' }))
    expect(pinsApi.pin).toHaveBeenCalledWith('node-a', '/data/disk.img', 'file')
    fireEvent.click(within(menu('movie.mkv')).getByRole('menuitem', { name: 'Remove from Starred' }))
    expect(pinsApi.unpin).toHaveBeenCalledWith(7)
  })

  it('Download and Move to trash are off, with the reason, for a file on an offline machine', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    const items = within(menu('movie.mkv')).getAllByRole('menuitem')
    const download = items.find((i) => i.getAttribute('aria-label') === 'Download')!
    expect(download.getAttribute('aria-disabled')).toBe('true')
    expect(download.getAttribute('aria-description')).toBe('Machine is offline')
    fireEvent.click(items.find((i) => i.getAttribute('aria-label') === 'Move to trash')!)
    expect(fileOps.trash).not.toHaveBeenCalled()
  })

  it('moves a file to the trash through the file operations, and the row goes once the machine says it is gone', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.click(within(menu('disk.img')).getByRole('menuitem', { name: 'Move to trash' }))
    expect(fileOps.trash).toHaveBeenCalledTimes(1)
    const [trashedNode, entries] = fileOps.trash.mock.calls[0] as unknown as [string, { path: string }[]]
    expect(trashedNode).toBe('node-a')
    expect(entries.map((e) => e.path)).toEqual(['/data/disk.img'])
    // The file operation tells the page its folder changed; the machine no longer has the file.
    missing.add('/data/disk.img')
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(names()).toEqual(['movie.mkv', 'pic.png']))
    // Undo puts it back: the folder changes again and the machine has the file.
    missing.clear()
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(names()).toEqual(['disk.img', 'movie.mkv', 'pic.png']))
  })

  it('closes quick look when the file it shows is trashed', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('disk.img'))
    await screen.findByTestId('quicklook')
    missing.add('/data/disk.img')
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('none'))
    fireEvent.click(screen.getByRole('button', { name: 'Gone' }))
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('the S key stars the focused file', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.keyDown(open('pic.png'), { key: 's' })
    expect(pinsApi.pin).toHaveBeenCalledWith('node-a', '/data/pic.png', 'file')
  })
  it('a click, a double-click or a right-click outside the open menu only closes it, not the row under it', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    for (const gesture of [fireEvent.click, fireEvent.contextMenu]) {
      menu('disk.img')
      gesture(document.querySelector('.entry-menu-backdrop')!)
      expect(screen.queryByRole('menu')).toBeNull()
      expect(screen.queryByTestId('quicklook')).toBeNull()
    }
    // A double-click on the backdrop is not a double-click on the row behind it.
    menu('disk.img')
    fireEvent.doubleClick(document.querySelector('.entry-menu-backdrop')!)
    expect(screen.queryByTestId('quicklook')).toBeNull()
    fireEvent.click(document.querySelector('.entry-menu-backdrop')!)
    // Nothing was selected by any of it.
    expect(open('disk.img').getAttribute('aria-pressed')).toBe('false')
  })

  it('a right-click opens the menu at the pointer, and selects the row', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.contextMenu(row('pic.png'), { clientX: 40, clientY: 60 })
    expect(screen.getByRole('menu', { name: 'Actions for pic.png' })).toBeTruthy()
    expect(open('pic.png').getAttribute('aria-pressed')).toBe('true')
    // The same labels as the folder view.
    expect(screen.getAllByRole('menuitem').map((i) => i.getAttribute('aria-label'))).toEqual(['Quick look', 'Show in folder', 'Star', 'Download', 'Move to trash'])
  })

  it('the menu closes with Escape and gives the keyboard back to its row', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    menu('pic.png')
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Quick look' }), { key: 'Escape' })
    expect(screen.queryByRole('menu')).toBeNull()
    expect(document.activeElement).toBe(open('pic.png'))
  })

  it('a held S or Delete acts once', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.keyDown(open('disk.img'), { key: 's' })
    fireEvent.keyDown(open('disk.img'), { key: 's', repeat: true })
    fireEvent.keyDown(open('disk.img'), { key: 's', repeat: true })
    expect(pinsApi.pin).toHaveBeenCalledTimes(1)
    fireEvent.keyDown(open('disk.img'), { key: 'Delete' })
    fireEvent.keyDown(open('disk.img'), { key: 'Delete', repeat: true })
    expect(fileOps.trash).toHaveBeenCalledTimes(1)
  })
})

describe('The viewer', () => {
  const statCalls = () => (fetch as unknown as { mock: { calls: [string][] } }).mock.calls.filter(([u]) => /\/stat\?/.test(u)).length

  it('asks the machine about the file before showing it, and shows what the machine says', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('disk.img'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:disk.img'))
    expect(statCalls()).toBe(1)
  })

  it('does not ask an offline machine, and shows the index entry', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('movie.mkv'))
    expect(screen.getByTestId('ql-entry').textContent).toBe('node-b:movie.mkv')
    expect(statCalls()).toBe(0)
  })

  it('a file the machine no longer has says so, closes the viewer and leaves the list', async () => {
    missing.add('/data/disk.img')
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('disk.img'))
    await waitFor(() => expect(notices.error).toHaveBeenCalledWith('disk.img is no longer on node-a.'))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
    expect(names()).not.toContain('disk.img')
    // The keyboard lands on a row, not on the page.
    await waitFor(() => expect(document.activeElement?.classList.contains('st-open')).toBe(true))
  })

  it('when the file it shows vanishes, closing it gives the keyboard back to the list', async () => {
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('pic.png'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:pic.png'))
    missing.add('/data/pic.png')
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('none'))
    fireEvent.click(screen.getByRole('button', { name: 'Gone' }))
    expect(screen.queryByTestId('quicklook')).toBeNull()
    // The viewer was near the end of the list, so the next page came in behind it: the row at its place takes the keyboard.
    await waitFor(() => expect(document.activeElement).toBe(open('notes.txt')))
  })

  it('Next goes past the last loaded row when another page exists, waiting for it', async () => {
    let release: (r: Response) => void = () => undefined
    respond = (url) =>
      url.searchParams.get('cursor') === 'next-1'
        ? new Promise<Response>((r) => (release = r))
        : json(200, { items: PAGE1, next_cursor: 'next-1' })
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('pic.png'))
    await screen.findByTestId('quicklook')
    const next = screen.getByRole('button', { name: 'Next' }) as HTMLButtonElement
    expect(next.disabled).toBe(false)
    fireEvent.click(next)
    await act(async () => release(json(200, { items: PAGE2 })))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-b:notes.txt'))
    // That was the last page and the last row.
    expect((screen.getByRole('button', { name: 'Next' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it("its menu has Star, and Remove from Starred for a starred file", async () => {
    starred.add('node-a:/data/disk.img')
    mount()
    await screen.findAllByTestId('storage-row')
    fireEvent.doubleClick(row('disk.img'))
    await waitFor(() => expect(screen.getByTestId('ql-entry').textContent).toBe('node-a:disk.img'))
    fireEvent.click(screen.getByRole('button', { name: 'menu: Remove from Starred' }))
    expect(pinsApi.unpin).toHaveBeenCalledWith(7)
  })
})
