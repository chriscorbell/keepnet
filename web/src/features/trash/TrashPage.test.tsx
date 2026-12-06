import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Change } from '../fileops/changes'
import { notifyTrashChanged, subscribeChanges } from '../fileops/changes'
import type { NodeTrash, TrashItem } from '../../proto/generated'
import TrashPage from './TrashPage'

const confirm = vi.fn<(q: { title: string; body: string; confirmLabel: string; danger?: boolean }) => Promise<boolean>>()
const notices = { error: vi.fn(), info: vi.fn() }
vi.mock('../fileops/FileOpsProvider', () => ({ useConfirm: () => confirm, useNotices: () => notices }))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const item = (name: string, over: Partial<TrashItem> = {}): TrashItem => ({
  id: `/srv/data/.keepnet-trash/100-${name}`,
  name,
  original_path: `/srv/data/docs/${name}`,
  deleted_at_ms: Date.now() - 3 * 3600_000,
  kind: 'file',
  category: 'document',
  size: 2048,
  trash_dir: '/srv/data/.keepnet-trash',
  ...over,
})

const NODES: NodeTrash[] = [
  { node: 'node-a', online: true, writable: true, items: [item('a.txt'), item('b.txt', { kind: 'dir', category: 'folder', size: 0 })] },
  { node: 'node-b', online: false, writable: true, items: [] },
  { node: 'node-c', online: true, writable: true, items: [], error: { code: 'io', message: 'The trash folder is unreadable.' } },
]

let calls: { url: string; method: string; body: unknown }[]
let trash: NodeTrash[]

function mockHub(handler?: (url: string, method: string, body: unknown) => Response | null) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined
      calls.push({ url, method, body })
      const custom = handler?.(url, method, body)
      if (custom) return custom
      if (url === '/api/v1/trash') return json(200, { nodes: trash })
      if (url.endsWith('/trash/restore')) {
        const ids = (body as { ids: string[] }).ids
        return json(200, {
          node: 'node-a',
          results: ids.map((id) => ({
            source: id,
            status: 'done',
            entry: { name: 'a.txt', path: '/srv/data/docs/a (1).txt', kind: 'file', category: 'document', size: 1 },
          })),
        })
      }
      if (url.endsWith('/trash/purge')) {
        const ids = (body as { ids: string[] }).ids
        return json(200, { node: 'node-a', results: ids.map((id) => ({ source: id, status: 'done' })) })
      }
      if (url.endsWith('/trash/empty')) return json(200, { purged: 2 })
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
}

beforeEach(() => {
  calls = []
  trash = NODES
  confirm.mockReset()
  notices.error.mockReset()
  notices.info.mockReset()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const sectionOf = (node: string) => screen.getByRole('region', { name: `Trash on ${node}` })

describe('TrashPage', () => {
  it('groups items by node and lists name, original folder, age and size', async () => {
    mockHub()
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    const rows = within(a).getAllByTestId('trash-item')
    expect(rows).toHaveLength(2)
    expect(within(rows[0]!).getByText('a.txt')).toBeTruthy()
    const where = within(rows[0]!).getByRole('link', { name: '/srv/data/docs' })
    expect(where.getAttribute('href')).toBe('/n/node-a/srv/data/docs')
    expect(within(rows[0]!).getByText('3 h ago')).toBeTruthy()
    expect(within(rows[0]!).getByText('2 KB')).toBeTruthy()
  })

  it('lists an offline node with its trash staying on the node, and disables its actions', async () => {
    mockHub()
    render(<TrashPage />)
    const b = await screen.findByRole('region', { name: 'Trash on node-b' })
    expect(within(b).getByTestId('trash-block').textContent).toContain('offline — its trash stays on the node')
    expect((within(b).getByRole('button', { name: 'Empty trash' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('shows a node whose trash could not be read, plainly', async () => {
    mockHub()
    render(<TrashPage />)
    const c = await screen.findByRole('region', { name: 'Trash on node-c' })
    expect(within(c).getByRole('alert').textContent).toContain('The trash folder is unreadable.')
  })

  it('says the trash is empty when no node has anything and none is offline', async () => {
    trash = [{ node: 'node-a', online: true, writable: true, items: [] }]
    mockHub()
    render(<TrashPage />)
    expect(await screen.findByTestId('trash-empty')).toBeTruthy()
  })

  it('restores the selected items, tells open folders, and reloads the list', async () => {
    mockHub()
    const changes: Change[] = []
    const off = subscribeChanges((c) => changes.push(c))
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select a.txt' }))
    fireEvent.click(await screen.findByRole('button', { name: /Restore/ }))
    await waitFor(() => expect(notices.info).toHaveBeenCalled())
    const call = calls.find((c) => c.url === '/api/v1/nodes/node-a/trash/restore')!
    expect(call.method).toBe('POST')
    expect(call.body).toEqual({ ids: ['/srv/data/.keepnet-trash/100-a.txt'] })
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/data/docs' })
    expect(changes).toContainEqual({ kind: 'trash', node: 'node-a' })
    expect(notices.info.mock.calls[0]![0]).toBe('Restored 1 item to its original place.')
    off()
    // The trash notification reloads the list.
    const before = calls.filter((c) => c.url === '/api/v1/trash').length
    act(() => notifyTrashChanged('node-a'))
    await waitFor(() => expect(calls.filter((c) => c.url === '/api/v1/trash').length).toBe(before + 1))
  })

  it('reports items that could not be restored', async () => {
    mockHub((url, _m, body) =>
      url.endsWith('/trash/restore')
        ? json(200, {
            node: 'node-a',
            results: (body as { ids: string[] }).ids.map((id) => ({ source: id, status: 'failed', error: { code: 'permission_denied', message: 'no' } })),
          })
        : null,
    )
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select all items on node-a' }))
    fireEvent.click(await screen.findByRole('button', { name: /Restore/ }))
    await waitFor(() => expect(notices.error).toHaveBeenCalled())
    expect(notices.error.mock.calls[0]![0]).toContain("Couldn't restore 2 items")
    expect(notices.error.mock.calls[0]![0]).toContain('a.txt: Permission denied')
    expect(notices.info).not.toHaveBeenCalled()
  })

  it('asks before deleting forever, and does nothing when declined', async () => {
    mockHub()
    confirm.mockResolvedValue(false)
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select a.txt' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Delete forever' }))
    await waitFor(() => expect(confirm).toHaveBeenCalled())
    expect(confirm.mock.calls[0]![0]).toMatchObject({ danger: true, confirmLabel: 'Delete forever' })
    expect(calls.some((c) => c.url.endsWith('/trash/purge'))).toBe(false)
  })

  it('says which items go when asking to delete forever, and how many more', async () => {
    trash = [
      {
        node: 'node-a',
        online: true,
        writable: true,
        items: ['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt'].map((n) => item(n)),
      },
    ]
    mockHub()
    confirm.mockResolvedValue(false)
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select all items on node-a' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Delete forever' }))
    await waitFor(() => expect(confirm).toHaveBeenCalled())
    expect(confirm.mock.calls[0]![0].body).toContain('“a.txt”, “b.txt”, “c.txt” and 2 more')
  })

  it('uses plural wording when several items are restored', async () => {
    trash = [{ node: 'node-a', online: true, writable: true, items: ['a.txt', 'b.txt', 'c.txt'].map((n) => item(n)) }]
    mockHub()
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select all items on node-a' }))
    fireEvent.click(await screen.findByRole('button', { name: /Restore/ }))
    await waitFor(() => expect(notices.info).toHaveBeenCalledWith('Restored 3 items to their original places.'))
  })

  it('deletes the selected items forever once confirmed', async () => {
    mockHub()
    confirm.mockResolvedValue(true)
    render(<TrashPage />)
    const a = await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(a).getByRole('checkbox', { name: 'Select a.txt' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Delete forever' }))
    await waitFor(() => expect(notices.info).toHaveBeenCalledWith('Deleted 1 item forever.'))
    expect(calls.find((c) => c.url.endsWith('/trash/purge'))!.body).toEqual({ ids: ['/srv/data/.keepnet-trash/100-a.txt'] })
  })

  it('empties one node after a confirmation that says how many items go', async () => {
    mockHub()
    confirm.mockResolvedValue(true)
    render(<TrashPage />)
    await screen.findByRole('region', { name: 'Trash on node-a' })
    fireEvent.click(within(sectionOf('node-a')).getByRole('button', { name: 'Empty trash' }))
    await waitFor(() => expect(notices.info).toHaveBeenCalled())
    expect(confirm.mock.calls[0]![0].body).toContain('2 items')
    const call = calls.find((c) => c.url === '/api/v1/nodes/node-a/trash/empty')!
    expect(call.method).toBe('POST')
  })

  it('explains a failed load and offers a retry', async () => {
    mockHub((url) => (url === '/api/v1/trash' ? json(500, { error: { code: 'internal', message: 'Boom.' } }) : null))
    render(<TrashPage />)
    expect((await screen.findByTestId('trash-error')).textContent).toContain('Boom.')
    expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy()
  })
})
