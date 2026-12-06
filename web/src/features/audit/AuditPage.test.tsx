import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AuditEntry } from '../../proto/generated'
import AuditPage from './AuditPage'
import { PAGE_SIZE } from './filters'

vi.mock('../nodes/nodes', () => ({
  useNodes: () => ({ nodes: [{ id: 'id-a', name: 'node-a' }, { id: 'id-b', name: 'node-b' }], status: 'ready', error: null, refresh: () => undefined }),
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const row = (id: number, over: Partial<AuditEntry> = {}): AuditEntry => ({
  id,
  at_ms: 1_700_000_000_000 + id,
  actor: 'owner',
  action: 'file.trash',
  target: 'node-a:/srv/data/docs/a.txt',
  result: 'ok',
  detail: `to trash ${id}`,
  ...over,
})

let urls: string[]
let respond: (url: string) => AuditEntry[]

beforeEach(() => {
  urls = []
  respond = () => [row(2), row(1, { action: 'file.upload', result: 'permission_denied', target: 'node-b:/x/y.bin' })]
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      urls.push(url)
      return json(200, { entries: respond(url) })
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const last = () => urls[urls.length - 1]!

describe('AuditPage', () => {
  it('lists entries with readable actions, folder links and highlighted errors', async () => {
    render(<AuditPage />)
    const rows = await screen.findAllByTestId('activity-row')
    expect(rows).toHaveLength(2)
    expect(urls[0]).toBe(`/api/v1/audit?limit=${PAGE_SIZE}`)
    expect(within(rows[0]!).getByText('Moved to trash')).toBeTruthy()
    const link = within(rows[0]!).getByRole('link', { name: 'node-a:/srv/data/docs/a.txt' })
    expect(link.getAttribute('href')).toBe('/n/node-a/srv/data/docs')
    const err = within(rows[1]!).getByText('permission_denied')
    expect(err.className).toContain('activity-error')
    expect(within(rows[0]!).getByText('OK')).toBeTruthy()
  })

  it('puts the chosen filters in the query', async () => {
    render(<AuditPage />)
    await screen.findAllByTestId('activity-row')
    fireEvent.change(screen.getByLabelText('What'), { target: { value: 'trash' } })
    await waitFor(() => expect(last()).toContain('action=trash.'))
    fireEvent.change(screen.getByLabelText('Node'), { target: { value: 'node-b' } })
    await waitFor(() => expect(last()).toContain('node=node-b'))
    fireEvent.change(screen.getByLabelText('Result'), { target: { value: 'error' } })
    await waitFor(() => expect(last()).toContain('result=error'))
    expect(last()).toContain('action=trash.')
    expect(last()).toContain('node=node-b')
  })

  it('waits for a pause in typing before searching', async () => {
    render(<AuditPage />)
    await screen.findAllByTestId('activity-row')
    const before = urls.length
    const box = screen.getByLabelText('Search')
    fireEvent.change(box, { target: { value: 'rep' } })
    fireEvent.change(box, { target: { value: 'report' } })
    expect(urls.length).toBe(before)
    await waitFor(() => expect(last()).toContain('q=report'))
    expect(urls.length).toBe(before + 1)
  })

  it('loads older entries with the last id as the cursor', async () => {
    const full = Array.from({ length: PAGE_SIZE }, (_, i) => row(200 - i))
    respond = (url) => (url.includes('before=') ? [row(100)] : full)
    render(<AuditPage />)
    await screen.findAllByTestId('activity-row')
    fireEvent.click(screen.getByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(screen.getAllByTestId('activity-row')).toHaveLength(PAGE_SIZE + 1))
    expect(last()).toContain(`before=${200 - PAGE_SIZE + 1}`)
    // The short page was the last one.
    expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull()
  })

  it('says so when nothing matches', async () => {
    respond = () => []
    render(<AuditPage />)
    expect((await screen.findByTestId('audit-empty')).textContent).toContain('Nothing recorded yet')
    fireEvent.change(screen.getByLabelText('Result'), { target: { value: 'error' } })
    await waitFor(() => expect(screen.getByTestId('audit-empty').textContent).toContain('Nothing matches'))
  })

  it('disables Load more while the filters reload', async () => {
    const full = Array.from({ length: PAGE_SIZE }, (_, i) => row(200 - i))
    respond = () => full
    let release: () => void = () => undefined
    const gate = new Promise<void>((resolve) => (release = resolve))
    const fetchMock = vi.mocked(globalThis.fetch)
    fetchMock.mockImplementation(async (url) => {
      urls.push(String(url))
      if (String(url).includes('result=error')) await gate
      return json(200, { entries: respond(String(url)) })
    })
    render(<AuditPage />)
    await screen.findAllByTestId('activity-row')
    expect((screen.getByRole('button', { name: 'Load more' }) as HTMLButtonElement).disabled).toBe(false)
    fireEvent.change(screen.getByLabelText('Result'), { target: { value: 'error' } })
    await waitFor(() => expect((screen.getByRole('button', { name: 'Load more' }) as HTMLButtonElement).disabled).toBe(true))
    release()
    await waitFor(() => expect((screen.getByRole('button', { name: 'Load more' }) as HTMLButtonElement).disabled).toBe(false))
  })
})
