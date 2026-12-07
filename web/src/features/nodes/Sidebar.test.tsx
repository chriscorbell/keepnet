import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { resetPins } from '../library/pins'
import { resetRecent } from '../library/recent'
import { Sidebar } from './Sidebar'

const dropTargets: { node: string; dir: string }[] = []
let dropState: 'idle' | 'valid' | 'invalid' = 'idle'
vi.mock('../fileops/dnd', () => ({
  useDropTarget: (t: { node: string; dir: string } | null) => {
    if (t) dropTargets.push(t)
    return { handlers: {}, state: dropState, reason: dropState === 'invalid' ? 'Moving between nodes comes later.' : null }
  },
}))
vi.mock('../fileops/FileOpsProvider', () => ({ useNotices: () => ({ error: vi.fn(), info: vi.fn() }) }))
let sessionInfo: { version: string; sourceUrl: string | undefined } = { version: '0.1.0', sourceUrl: undefined }
vi.mock('../auth/session', () => ({ useSession: () => sessionInfo }))
vi.mock('../auth/AccountMenu', () => ({ AccountMenu: () => <div /> }))
vi.mock('../search/SearchProvider', () => ({ SearchButton: () => <button type="button">Search</button> }))
vi.mock('../browser/NewMenu', () => ({ NewButton: ({ variant }: { variant: string }) => <button type="button" data-variant={variant}>New</button> }))
const volume = (mount_point: string, over: Record<string, unknown> = {}) => ({
  mount_point,
  label: mount_point,
  fs_type: 'ext4',
  total_bytes: 100,
  free_bytes: 50,
  used_bytes: 50,
  removable: false,
  read_only: false,
  ...over,
})
const nodeList = [
  {
    id: 'a',
    name: 'node-a',
    online: true,
    last_seen_ms: 0,
    revoked: false,
    volumes: [volume('/'), volume('/mnt/storage', { label: 'storage', fs_type: 'nfs4' })],
    home_path: '/home/alice',
    start_path: '/home/alice/files',
    places: [
      { name: 'Home', path: '/home/alice', kind: 'home' },
      { name: 'Downloads', path: '/home/alice/Downloads', kind: 'downloads' },
      { name: 'Media', path: '/home/alice/media', kind: 'custom' },
    ],
  },
  { id: 'b', name: 'node-b', online: false, last_seen_ms: 0, revoked: false, volumes: [], home_path: null, start_path: null, places: [] },
]
vi.mock('./nodes', () => ({
  useNodes: () => ({ nodes: nodeList, status: 'ready', error: null, refresh: () => undefined }),
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

let pins: { id: number; node: string; path: string; name: string; kind: string; category: string; created_at_ms: number }[]
let recent: unknown[]
let deleted: string[]

beforeEach(() => {
  window.localStorage.clear()
  resetPrefsForTest()
  sessionInfo = { version: '0.1.0', sourceUrl: undefined }
  dropTargets.length = 0
  dropState = 'idle'
  deleted = []
  pins = [{ id: 1, node: 'node-a', path: '/docs/taxes', name: 'taxes', kind: 'dir', category: 'folder', created_at_ms: 1 }]
  recent = Array.from({ length: 8 }, (_, i) => ({ node: 'node-a', path: `/docs/f${i}.txt`, name: `f${i}.txt`, category: 'document', action: 'previewed', at_ms: 100 - i }))
  resetPins()
  resetRecent()
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      if (url === '/api/v1/pins' && method === 'GET') return json(200, { pins })
      if (url.startsWith('/api/v1/pins/') && method === 'DELETE') {
        deleted.push(url)
        return new Response(null, { status: 204 })
      }
      if (url === '/api/v1/recent') return json(200, { items: recent })
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const mountSidebar = (route: Parameters<typeof Sidebar>[0]['route'] = { name: 'home' }) => render(<Sidebar route={route} onClose={() => undefined} />)

describe('Sidebar library', () => {
  it('lists starred folders as links to their folder, with the node muted', async () => {
    mountSidebar()
    const list = await screen.findByTestId('sidebar-starred')
    const link = within(list).getByRole('link', { name: /taxes/ })
    expect(link.getAttribute('href')).toBe('/n/node-a/docs/taxes')
    expect(link.textContent).toContain('node-a')
  })

  it('lists a starred file as a link that opens it in its folder, and it is not a drop target', async () => {
    pins = [...pins, { id: 2, node: 'node-a', path: '/docs/report.pdf', name: 'report.pdf', kind: 'file', category: 'document', created_at_ms: 2 }]
    mountSidebar()
    const list = await screen.findByTestId('sidebar-starred')
    const link = within(list).getByRole('link', { name: /report\.pdf/ })
    expect(link.getAttribute('href')).toBe('/n/node-a/docs?open=%2Fdocs%2Freport.pdf')
    expect(dropTargets).not.toContainEqual({ node: 'node-a', dir: '/docs/report.pdf' })
    expect(screen.getByRole('button', { name: 'Remove report.pdf from Starred' })).toBeTruthy()
  })

  it('removes from Starred with the X button', async () => {
    mountSidebar()
    fireEvent.click(await screen.findByRole('button', { name: 'Remove taxes from Starred' }))
    await waitFor(() => expect(screen.queryByTestId('sidebar-starred')).toBeNull())
    expect(deleted).toEqual(['/api/v1/pins/1'])
  })

  it('shows the last six recent files, each opening the file in its folder, and a Show all link', async () => {
    mountSidebar()
    const list = await screen.findByTestId('sidebar-recent')
    expect(within(list).getAllByRole('link')).toHaveLength(6)
    expect(within(list).getByRole('link', { name: /f0\.txt/ }).getAttribute('href')).toBe('/n/node-a/docs?open=%2Fdocs%2Ff0.txt')
    expect(screen.getByRole('link', { name: 'Show all' }).getAttribute('href')).toBe('/recent')
  })

  it('hides Starred and Recent when there is nothing in them', async () => {
    pins = []
    recent = []
    mountSidebar()
    await screen.findByRole('link', { name: 'Trash' })
    expect(screen.queryByTestId('sidebar-starred')).toBeNull()
    expect(screen.queryByTestId('sidebar-recent')).toBeNull()
  })

  it('links Trash and Activity and marks the current one', async () => {
    mountSidebar({ name: 'audit' })
    expect(screen.getByRole('link', { name: 'Trash' }).getAttribute('href')).toBe('/trash')
    const activity = screen.getByRole('link', { name: 'Activity' })
    expect(activity.getAttribute('href')).toBe('/audit')
    expect(activity.getAttribute('aria-current')).toBe('page')
    expect(screen.queryByText('Coming in a later version')).toBeNull()
  })

  it('makes every node and every starred folder a drop target', async () => {
    mountSidebar()
    await screen.findByTestId('sidebar-starred')
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/home/alice/files' })
    expect(dropTargets).toContainEqual({ node: 'node-b', dir: '/' })
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/docs/taxes' })
  })

  it('makes every place a drop target too', async () => {
    mountSidebar({ name: 'browse', node: 'node-a', path: '/home/alice' })
    await screen.findByTestId('sidebar-starred')
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/home/alice/Downloads' })
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/mnt/storage' })
  })

  it('shows why a drop is refused as the title while it is invalid', async () => {
    dropState = 'invalid'
    mountSidebar()
    const nodeLink = (await screen.findAllByTestId('node-item'))[1]!
    expect(nodeLink.getAttribute('title')).toBe('Moving between nodes comes later.')
  })
})

describe('Sidebar source link', () => {
  it('shows the version and a link to the source that opens in a new tab', () => {
    sessionInfo = { version: '0.1.0', sourceUrl: 'https://git.example.org/you/keepnet' }
    mountSidebar()
    const line = screen.getByTestId('source-line')
    expect(line.textContent).toContain('Keepnet v0.1.0')
    const link = within(line).getByRole('link', { name: 'Source code' })
    expect(link.getAttribute('href')).toBe('https://git.example.org/you/keepnet')
    expect(link.getAttribute('target')).toBe('_blank')
    expect(link.getAttribute('rel')).toBe('noopener noreferrer')
  })

  it('shows only the version when the hub has no source URL', () => {
    mountSidebar()
    expect(screen.getByTestId('source-line').textContent).toBe('Keepnet v0.1.0')
    expect(screen.queryByRole('link', { name: 'Source code' })).toBeNull()
  })
})

describe('Sidebar machines and places', () => {
  const placeLinks = () => within(screen.getByTestId('place-list')).getAllByRole('link')

  it('puts the New button at the top and calls the section Machines', () => {
    mountSidebar()
    expect(screen.getByRole('button', { name: 'New' }).getAttribute('data-variant')).toBe('sidebar')
    expect(screen.getByRole('heading', { name: 'Machines' })).toBeTruthy()
  })

  it('opens a machine at its start folder, or at its root when it has none', () => {
    mountSidebar()
    const [a, b] = screen.getAllByTestId('node-item')
    expect(a!.getAttribute('href')).toBe('/n/node-a/home/alice/files')
    expect(b!.getAttribute('href')).toBe('/n/node-b/')
  })

  it("lets the owner's own start folder win", () => {
    resetPrefsForTest({ ...DEFAULT_PREFS, start_folders: { a: '/srv/data' } })
    mountSidebar()
    expect(screen.getAllByTestId('node-item')[0]!.getAttribute('href')).toBe('/n/node-a/srv/data')
  })

  it('lists the places of the open machine: its places, then volumes other than /, shares by their own icon', () => {
    mountSidebar({ name: 'browse', node: 'node-a', path: '/home/alice/files' })
    const links = placeLinks()
    expect(links.map((l) => l.textContent)).toEqual(['Home', 'Downloads', 'Media', 'storage'])
    expect(links.map((l) => l.getAttribute('href'))).toEqual(['/n/node-a/home/alice', '/n/node-a/home/alice/Downloads', '/n/node-a/home/alice/media', '/n/node-a/mnt/storage'])
    expect(links.map((l) => l.getAttribute('data-place-kind'))).toEqual(['home', 'downloads', 'custom', 'share'])
  })

  it('marks the place that is open as current, and then not the machine', () => {
    mountSidebar({ name: 'browse', node: 'node-a', path: '/home/alice/media' })
    expect(placeLinks().filter((l) => l.getAttribute('aria-current') === 'page').map((l) => l.textContent)).toEqual(['Media'])
    expect(screen.getAllByTestId('node-item')[0]!.getAttribute('aria-current')).toBeNull()
  })

  it('marks the machine as current again when its places are collapsed', () => {
    mountSidebar({ name: 'browse', node: 'node-a', path: '/home/alice/media' })
    fireEvent.click(screen.getByRole('button', { name: 'Places on node-a' }))
    expect(screen.queryByTestId('place-list')).toBeNull()
    expect(screen.getAllByTestId('node-item')[0]!.getAttribute('aria-current')).toBe('page')
  })

  it('marks the machine as current in a folder that is not one of its places', () => {
    mountSidebar({ name: 'browse', node: 'node-a', path: '/home/alice/files' })
    expect(screen.getAllByTestId('node-item')[0]!.getAttribute('aria-current')).toBe('page')
    expect(placeLinks().some((l) => l.getAttribute('aria-current') === 'page')).toBe(false)
  })

  it('keeps other machines collapsed until they are opened, and remembers what the owner chose', () => {
    const first = mountSidebar({ name: 'browse', node: 'node-a', path: '/' })
    // node-b has nothing to expand.
    expect(screen.getAllByTestId('node-chevron')).toHaveLength(1)
    const chevron = screen.getByRole('button', { name: 'Places on node-a' })
    expect(chevron.getAttribute('aria-expanded')).toBe('true')
    fireEvent.click(chevron)
    expect(screen.queryByTestId('place-list')).toBeNull()
    expect(screen.getByRole('button', { name: 'Places on node-a' }).getAttribute('aria-expanded')).toBe('false')
    first.unmount()

    // A later visit starts the way the owner left it, even on the machine's own page.
    mountSidebar({ name: 'browse', node: 'node-a', path: '/' })
    expect(screen.queryByTestId('place-list')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Places on node-a' }))
    expect(placeLinks()).toHaveLength(4)
  })

  it('shows no places for a machine that is not open', () => {
    mountSidebar({ name: 'home' })
    expect(screen.queryByTestId('place-list')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Places on node-a' }))
    expect(placeLinks()).toHaveLength(4)
  })
})
