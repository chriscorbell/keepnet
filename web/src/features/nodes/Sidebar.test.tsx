import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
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
vi.mock('./nodes', () => ({
  useNodes: () => ({
    nodes: [
      { id: 'a', name: 'node-a', online: true, last_seen_ms: 0, revoked: false, volumes: [] },
      { id: 'b', name: 'node-b', online: false, last_seen_ms: 0, revoked: false, volumes: [] },
    ],
    status: 'ready',
    error: null,
    refresh: () => undefined,
  }),
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

let pins: { id: number; node: string; path: string; name: string; created_at_ms: number }[]
let recent: unknown[]
let deleted: string[]

beforeEach(() => {
  sessionInfo = { version: '0.1.0', sourceUrl: undefined }
  dropTargets.length = 0
  dropState = 'idle'
  deleted = []
  pins = [{ id: 1, node: 'node-a', path: '/docs/taxes', name: 'taxes', created_at_ms: 1 }]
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
  it('lists pinned folders as links to their folder, with the node muted', async () => {
    mountSidebar()
    const list = await screen.findByTestId('sidebar-pins')
    const link = within(list).getByRole('link', { name: /taxes/ })
    expect(link.getAttribute('href')).toBe('/n/node-a/docs/taxes')
    expect(link.textContent).toContain('node-a')
  })

  it('unpins from the X button', async () => {
    mountSidebar()
    fireEvent.click(await screen.findByRole('button', { name: 'Unpin taxes' }))
    await waitFor(() => expect(screen.queryByTestId('sidebar-pins')).toBeNull())
    expect(deleted).toEqual(['/api/v1/pins/1'])
  })

  it('shows the last six recent files, each linking to its folder, and a Show all link', async () => {
    mountSidebar()
    const list = await screen.findByTestId('sidebar-recent')
    expect(within(list).getAllByRole('link')).toHaveLength(6)
    expect(within(list).getByRole('link', { name: /f0\.txt/ }).getAttribute('href')).toBe('/n/node-a/docs')
    expect(screen.getByRole('link', { name: 'Show all' }).getAttribute('href')).toBe('/recent')
  })

  it('hides Pinned and Recent when there is nothing in them', async () => {
    pins = []
    recent = []
    mountSidebar()
    await screen.findByRole('link', { name: 'Trash' })
    expect(screen.queryByTestId('sidebar-pins')).toBeNull()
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

  it('makes every node and every pin a drop target', async () => {
    mountSidebar()
    await screen.findByTestId('sidebar-pins')
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/' })
    expect(dropTargets).toContainEqual({ node: 'node-b', dir: '/' })
    expect(dropTargets).toContainEqual({ node: 'node-a', dir: '/docs/taxes' })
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
