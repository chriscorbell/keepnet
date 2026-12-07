import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { FileEntry } from '../../proto/generated'
import { DetailsPane } from './DetailsPane'
import { SETTLE_MS } from './useDetails'
import { auditRow, detailsUrls, dir, file, installHub, json, node } from './testHelpers'

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const mount = (selection: FileEntry[], folder = '/srv/data', props: Partial<React.ComponentProps<typeof DetailsPane>> = {}) =>
  render(<DetailsPane node={node} folder={folder} selection={selection} onClose={() => undefined} {...props} />)

const rowsOf = () => Object.fromEntries(screen.queryAllByTestId('details-row').map((r) => [r.querySelector('dt')!.textContent, r.querySelector('dd')!.textContent]))

describe('DetailsPane: one file', () => {
  it('shows type, size, location, dates, owner and permissions', async () => {
    installHub({
      details: (path) => ({
        node: 'node-a',
        entry: file('report.pdf', { path, size: 1536 }),
        details: { owner: 'alice', group: 'staff', mode: 0o644, created_ms: 1_690_000_000_000 },
        cached: false,
      }),
    })
    mount([file('report.pdf', { category: 'document', size: 1536 })])
    expect(screen.getByTestId('details-name').textContent).toBe('report.pdf')
    await screen.findByText('alice (group staff)')
    const rows = rowsOf()
    expect(rows.Type).toBe('PDF document')
    expect(rows.Size).toBe('1.5 KB (1,536 bytes)')
    expect(rows.Owner).toBe('alice (group staff)')
    expect(rows.Permissions).toBe('rw-r--r-- (644)')
    expect(rows.Modified).toBeTruthy()
    expect(rows.Created).toBeTruthy()
    expect(rows.Items).toBeUndefined()
    const link = screen.getByRole('link', { name: /node-a\s*\/srv\/data/ })
    expect(link.getAttribute('href')).toBe('/n/node-a/srv/data')
  })

  it('hides rows the agent did not report', async () => {
    const hub = installHub({
      details: (path) => ({ node: 'node-a', entry: file('a.txt', { path }), details: { mode: 0o600 }, cached: false }),
    })
    mount([file('a.txt')])
    await screen.findByText('rw-------')
    const rows = rowsOf()
    expect(rows.Owner).toBeUndefined()
    expect(rows.Created).toBeUndefined()
    expect(detailsUrls(hub)).toEqual(['/api/v1/nodes/node-a/details?path=%2Fsrv%2Fdata%2Fa.txt'])
  })

  it('adds the read-only mark and the link target', async () => {
    installHub({
      details: (path) => ({ node: 'node-a', entry: file('l', { path, is_symlink: true, link_target: '../elsewhere' }), details: { mode: 0o444, read_only: true }, cached: false }),
    })
    mount([file('l', { is_symlink: true, link_target: '../elsewhere' })])
    await screen.findByText(/read-only/)
    expect(rowsOf()['Link to']).toBe('../elsewhere')
    expect(rowsOf().Type).toBe('Document (link)')
  })

  it('shows dimensions, duration and codecs from the media probe for a video', async () => {
    installHub({
      info: (path) => ({
        node: 'node-a',
        entry: file('clip.mp4', { path }),
        kind: 'video',
        thumbnail: true,
        media: { width: 1920, height: 1080, duration_ms: 3_723_000, video_codec: 'h264', audio_codec: 'aac', direct_play: true, transcode: true },
      }),
    })
    mount([file('clip.mp4', { category: 'video', size: 9_000_000 })])
    await screen.findByText('1920 × 1080')
    const rows = rowsOf()
    expect(rows.Duration).toBe('1:02:03')
    expect(rows.Codec).toBe('h264, aac')
  })

  it('does not probe a plain document', async () => {
    const hub = installHub()
    mount([file('a.txt')])
    await screen.findByText('alice (group staff)')
    expect(hub.urls.some((u) => u.includes('/preview/info'))).toBe(false)
  })
})

describe('DetailsPane: images and starring', () => {
  it("shows an image's width and height from the agent", async () => {
    installHub({
      details: (path) => ({
        node: 'node-a',
        entry: file('photo.jpg', { path, category: 'image' }),
        details: { mode: 0o644, width: 4032, height: 3024 },
        cached: false,
      }),
    })
    mount([file('photo.jpg', { category: 'image' })])
    expect(await screen.findByTestId('details-dimensions')).toHaveProperty('textContent', '4032 × 3024')
  })

  it('stars and unstars the selected file', async () => {
    installHub()
    const mocked = globalThis.fetch as unknown as (input: string, init?: RequestInit) => Promise<Response>
    const posted: unknown[] = []
    const deleted: string[] = []
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: string, init?: RequestInit) => {
        const url = String(input)
        if (url === '/api/v1/pins' && (init?.method ?? 'GET') === 'GET') return json(200, { pins: [] })
        if (url === '/api/v1/pins' && init?.method === 'POST') {
          const body = JSON.parse(String(init.body)) as { node: string; path: string; kind: string }
          posted.push(body)
          return json(200, { id: 7, node: body.node, path: body.path, name: 'a.txt', kind: body.kind, category: 'document', created_at_ms: 1 })
        }
        if (url === '/api/v1/pins/7' && init?.method === 'DELETE') {
          deleted.push(url)
          return new Response(null, { status: 204 })
        }
        return mocked(input, init)
      }),
    )
    mount([file('a.txt')])
    const star = await screen.findByRole('button', { name: 'Star a.txt' })
    expect(star.getAttribute('aria-pressed')).toBe('false')
    fireEvent.click(star)
    await waitFor(() => expect(posted).toEqual([{ node: 'node-a', path: '/srv/data/a.txt', kind: 'file' }]))
    const unstar = await screen.findByRole('button', { name: 'Remove a.txt from Starred' })
    expect(unstar.getAttribute('aria-pressed')).toBe('true')
    fireEvent.click(unstar)
    await waitFor(() => expect(deleted).toEqual(['/api/v1/pins/7']))
  })
})

describe('DetailsPane: one folder', () => {
  it('shows the item count and no size', async () => {
    installHub({
      details: (path) => ({ node: 'node-a', entry: dir('photos', { path }), details: { item_count: 12, mode: 0o755 }, cached: false }),
    })
    mount([dir('photos')])
    await screen.findByText('12 items')
    const rows = rowsOf()
    expect(rows.Type).toBe('Folder')
    expect(rows.Size).toBeUndefined()
    expect(rows.Items).toBe('12 items')
  })
})

describe('DetailsPane: several items', () => {
  it('says how many are selected and adds up the files', () => {
    const hub = installHub()
    mount([file('a', { size: 1000 }), file('b', { size: 24 }), dir('c')])
    expect(screen.getByTestId('details-name').textContent).toBe('3 items selected')
    const rows = rowsOf()
    expect(rows.Contains).toBe('2 files, 1 folder')
    expect(rows['Total size']).toBe('1 KB (1,024 bytes)')
    expect(screen.getByText(/Folders aren’t counted/)).toBeTruthy()
    expect(screen.queryByRole('tab')).toBeNull()
    expect(hub.urls).toEqual([])
  })

  it('leaves out the folder note when there are only files', () => {
    installHub()
    mount([file('a'), file('b')])
    expect(screen.queryByText(/Folders aren’t counted/)).toBeNull()
  })
})

describe('DetailsPane: nothing selected', () => {
  it('describes the folder on screen', async () => {
    installHub({
      details: (path) => ({ node: 'node-a', entry: dir('data', { path, mtime_ms: 1_700_000_000_000 }, '/srv'), details: { item_count: 3, owner: 'alice' }, cached: false }),
    })
    mount([], '/srv/data')
    expect(screen.getByTestId('details-name').textContent).toBe('data')
    await screen.findByText('3 items')
    expect(rowsOf().Type).toBe('Folder')
    expect(screen.getByRole('link', { name: /\/srv/ }).getAttribute('href')).toBe('/n/node-a/srv')
  })

  it('names the machine for its root folder', () => {
    installHub()
    mount([], '/')
    expect(screen.getByTestId('details-name').textContent).toBe('node-a')
    expect(screen.queryByTestId('details-location')).toBeNull()
  })
})

describe('DetailsPane: offline and older agents', () => {
  it('says so quietly when the answer came from the index', async () => {
    installHub({
      details: (path) => ({ node: 'node-a', entry: file('a.txt', { path }), details: null, cached: true }),
    })
    mount([file('a.txt')])
    expect(await screen.findByTestId('details-note')).toHaveProperty('textContent', expect.stringContaining('offline'))
    expect(rowsOf().Type).toBe('TXT document')
    expect(rowsOf().Owner).toBeUndefined()
  })

  it('says more is not available when an online agent sends no details', async () => {
    installHub({
      details: (path) => ({ node: 'node-a', entry: file('a.txt', { path }), details: null, cached: false }),
    })
    mount([file('a.txt')])
    expect((await screen.findByTestId('details-note')).textContent).toContain('aren’t available')
  })

  it('keeps the entry it has when the request fails', async () => {
    installHub({ details: () => json(503, { error: { code: 'node_offline', message: 'offline' } }) })
    mount([file('a.txt', { size: 10 })])
    expect((await screen.findByTestId('details-note')).textContent).toContain('couldn’t be loaded')
    expect(rowsOf().Size).toBe('10 B (10 bytes)')
  })
})

describe('DetailsPane: tabs', () => {
  it('has ARIA tabs that arrow keys move between', async () => {
    installHub()
    mount([file('a.txt')])
    const tabs = screen.getAllByRole('tab')
    expect(tabs.map((t) => t.textContent)).toEqual(['Details', 'Activity'])
    expect(tabs[0]!.getAttribute('aria-selected')).toBe('true')
    expect(tabs[1]!.getAttribute('tabindex')).toBe('-1')
    const panel = screen.getByRole('tabpanel')
    expect(panel.getAttribute('aria-labelledby')).toBe(tabs[0]!.id)
    tabs[0]!.focus()
    fireEvent.keyDown(tabs[0]!, { key: 'ArrowRight' })
    expect(tabs[1]!.getAttribute('aria-selected')).toBe('true')
    expect(document.activeElement).toBe(tabs[1])
    fireEvent.keyDown(tabs[1]!, { key: 'ArrowRight' })
    expect(tabs[0]!.getAttribute('aria-selected')).toBe('true')
    fireEvent.keyDown(tabs[0]!, { key: 'End' })
    expect(tabs[1]!.getAttribute('aria-selected')).toBe('true')
    fireEvent.keyDown(tabs[1]!, { key: 'Home' })
    expect(tabs[0]!.getAttribute('aria-selected')).toBe('true')
  })

  it('closes with the X', () => {
    installHub()
    const onClose = vi.fn()
    mount([file('a.txt')], '/srv/data', { onClose })
    fireEvent.click(screen.getByRole('button', { name: 'Close details' }))
    expect(onClose).toHaveBeenCalledOnce()
  })
})

describe('DetailsPane: Activity', () => {
  const open = () => fireEvent.click(screen.getByRole('tab', { name: 'Activity' }))

  it('asks for the path’s own log and lists it newest first', async () => {
    const hub = installHub({
      audit: () => ({
        entries: [
          auditRow(3, { action: 'file.rename', detail: 'from old.txt' }),
          auditRow(2, { action: 'file.edit' }),
          auditRow(1, { action: 'file.upload', result: 'permission_denied' }),
        ],
      }),
    })
    mount([file('report.txt')])
    open()
    const rows = await screen.findAllByTestId('details-activity-row')
    expect(rows.map((r) => within(r).getByTitle(/^file\./).textContent)).toEqual(['Renamed', 'Edited', 'Uploaded'])
    expect(within(rows[0]!).getByText('from old.txt')).toBeTruthy()
    expect(within(rows[0]!).getByText('You')).toBeTruthy()
    expect(within(rows[2]!).getByText('Failed')).toBeTruthy()
    const audit = hub.urls.filter((u) => u.startsWith('/api/v1/audit'))
    expect(audit).toHaveLength(1)
    expect(new URL(audit[0]!, 'http://x').searchParams.get('target')).toBe('node-a:/srv/data/report.txt')
    expect(new URL(audit[0]!, 'http://x').searchParams.get('limit')).toBe('50')
  })

  it('does not ask until the tab is opened', async () => {
    const hub = installHub()
    mount([file('report.txt')])
    await screen.findByText('alice (group staff)')
    expect(hub.urls.some((u) => u.startsWith('/api/v1/audit'))).toBe(false)
  })

  it('has an empty state', async () => {
    installHub()
    mount([file('report.txt')])
    open()
    expect(await screen.findByTestId('details-activity-empty')).toBeTruthy()
  })

  it('has an error state with a retry', async () => {
    let fail = true
    installHub({
      audit: () => (fail ? json(500, { error: { code: 'internal', message: 'boom' } }) : { entries: [auditRow(1)] }),
    })
    mount([file('report.txt')])
    open()
    expect(await screen.findByTestId('details-activity-error')).toBeTruthy()
    fail = false
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findAllByTestId('details-activity-row')).toHaveLength(1)
  })

  it('loads more when a full page came back', async () => {
    const page = (from: number, n: number) => Array.from({ length: n }, (_, i) => auditRow(from - i))
    const hub = installHub({
      audit: (u) => ({ entries: u.searchParams.get('before') ? page(50, 3) : page(100, 50) }),
    })
    mount([file('report.txt')])
    open()
    await screen.findAllByTestId('details-activity-row')
    expect(screen.getAllByTestId('details-activity-row')).toHaveLength(50)
    fireEvent.click(screen.getByTestId('details-activity-more'))
    await waitFor(() => expect(screen.getAllByTestId('details-activity-row')).toHaveLength(53))
    expect(screen.queryByTestId('details-activity-more')).toBeNull()
    const more = hub.urls.filter((u) => u.includes('before='))
    expect(new URL(more[0]!, 'http://x').searchParams.get('before')).toBe('51')
  })

  it('keeps focus on Load more while the next page loads', async () => {
    const page = (from: number, n: number) => Array.from({ length: n }, (_, i) => auditRow(from - i))
    let release: () => void = () => undefined
    installHub({
      audit: (u) => {
        if (!u.searchParams.get('before')) return { entries: page(100, 50) }
        return new Promise<Response>((resolve) => (release = () => resolve(json(200, { entries: page(50, 3) }))))
      },
    })
    mount([file('report.txt')])
    open()
    await screen.findAllByTestId('details-activity-row')
    const more = screen.getByTestId('details-activity-more')
    more.focus()
    fireEvent.click(more)
    expect(more.getAttribute('aria-disabled')).toBe('true')
    expect(document.activeElement).toBe(more)
    release()
    await waitFor(() => expect(screen.getAllByTestId('details-activity-row')).toHaveLength(53))
  })

  it('shows what happened inside a folder with the path below it', async () => {
    installHub({ audit: () => ({ entries: [auditRow(1, { target: 'node-a:/srv/data/sub/a.txt', action: 'file.trash' })] }) })
    mount([], '/srv/data')
    open()
    const row = await screen.findByTestId('details-activity-row')
    expect(within(row).getByText('sub/a.txt')).toBeTruthy()
    expect(within(row).getByText('Moved to trash')).toBeTruthy()
  })

  it('names a row whose target is elsewhere (the old name of a renamed item) by its name alone', async () => {
    installHub({ audit: () => ({ entries: [auditRow(1, { target: 'node-a:/srv/data/old name.txt', detail: 'to new.txt' })] }) })
    mount([file('new.txt')])
    open()
    const row = await screen.findByTestId('details-activity-row')
    expect(within(row).getByText('old name.txt')).toBeTruthy()
    expect(within(row).queryByText('node-a:/srv/data/old name.txt')).toBeNull()
  })

  const copyRow = auditRow(1, {
    action: 'transfer.copy',
    target: 'node-a:/srv/data/a.txt -> node-b:/srv/backup',
  })

  it("says where a copied file went on the source's own Activity", async () => {
    installHub({ audit: () => ({ entries: [copyRow] }) })
    mount([file('a.txt')])
    open()
    const row = await screen.findByTestId('details-activity-row')
    expect(within(row).getByText('to node-b:/srv/backup')).toBeTruthy()
  })

  it("names a transfer by its source in a folder's Activity, not by its destination", async () => {
    installHub({
      audit: () => ({
        entries: [auditRow(1, { action: 'transfer.move', target: 'node-a:/srv/data/sub/a.txt -> node-b:/srv/backup' })],
      }),
    })
    mount([], '/srv/data')
    open()
    const row = await screen.findByTestId('details-activity-row')
    expect(within(row).getByText('sub/a.txt')).toBeTruthy()
    expect(within(row).queryByText(/node-b/)).toBeNull()
  })

  it('says where a transfer came from on the Activity of what it brought, even at the same path', async () => {
    // Mirrored layouts: node-b's /srv/data/a.txt arrived from node-a's /srv/data/a.txt.
    installHub({ audit: () => ({ entries: [auditRow(1, { action: 'transfer.copy', target: 'node-b:/srv/data/a.txt -> node-a:/srv/data' })] }) })
    mount([file('a.txt')])
    open()
    const row = await screen.findByTestId('details-activity-row')
    expect(within(row).getByText('from node-b:/srv/data/a.txt')).toBeTruthy()
    expect(within(row).queryByText(/^to /)).toBeNull()
  })

  it('stays on the Activity tab when the selection changes', async () => {
    const hub = installHub()
    const { rerender } = mount([file('a.txt')])
    open()
    await screen.findByTestId('details-activity-empty')
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[file('b.txt')]} onClose={() => undefined} />)
    await waitFor(() => expect(hub.urls.filter((u) => u.startsWith('/api/v1/audit'))).toHaveLength(2))
    expect(screen.getByRole('tab', { name: 'Activity' }).getAttribute('aria-selected')).toBe('true')
  })
})

describe('DetailsPane: requests', () => {
  it('waits for the selection to settle: arrowing through rows asks once', async () => {
    const hub = installHub()
    const { rerender } = mount([file('a.txt')])
    for (const n of ['b.txt', 'c.txt', 'd.txt']) {
      rerender(<DetailsPane node={node} folder="/srv/data" selection={[file(n)]} onClose={() => undefined} />)
    }
    await screen.findByText('alice (group staff)')
    expect(detailsUrls(hub)).toEqual(['/api/v1/nodes/node-a/details?path=%2Fsrv%2Fdata%2Fd.txt'])
  })

  it('does not ask before the pause', () => {
    vi.useFakeTimers()
    try {
      const hub = installHub()
      mount([file('a.txt')])
      vi.advanceTimersByTime(SETTLE_MS - 10)
      expect(detailsUrls(hub)).toEqual([])
      vi.advanceTimersByTime(20)
      expect(detailsUrls(hub)).toHaveLength(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('aborts the request in flight when the selection moves on', async () => {
    const hub = installHub({ details: () => new Promise<never>(() => undefined) })
    const { rerender } = mount([file('a.txt')])
    await waitFor(() => expect(detailsUrls(hub)).toHaveLength(1))
    const first = hub.signals.get(detailsUrls(hub)[0]!)!
    expect(first.aborted).toBe(false)
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[file('b.txt')]} onClose={() => undefined} />)
    expect(first.aborted).toBe(true)
  })

  it('reuses an answer it already has for a path', async () => {
    const hub = installHub()
    const { rerender } = mount([file('a.txt')])
    await screen.findByText('alice (group staff)')
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[file('b.txt')]} onClose={() => undefined} />)
    await waitFor(() => expect(detailsUrls(hub)).toHaveLength(2))
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[file('a.txt')]} onClose={() => undefined} />)
    // The cached answer shows at once and nothing is asked again.
    expect(rowsOf().Owner).toBe('alice (group staff)')
    await new Promise((r) => setTimeout(r, SETTLE_MS + 50))
    expect(detailsUrls(hub)).toHaveLength(2)
  })

  it('does not keep an answer from the index: back online, it asks the machine again', async () => {
    let offline = true
    const hub = installHub({
      details: (path) =>
        offline
          ? { node: 'node-a', entry: file('a.txt', { path }), details: null, cached: true }
          : { node: 'node-a', entry: file('a.txt', { path }), details: { owner: 'alice' }, cached: false },
    })
    const away = { ...node, online: false }
    const { rerender } = render(<DetailsPane node={away} folder="/srv/data" selection={[file('a.txt')]} onClose={() => undefined} />)
    await screen.findByTestId('details-note')
    offline = false
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[file('a.txt')]} onClose={() => undefined} />)
    await screen.findByText('alice')
    expect(detailsUrls(hub)).toHaveLength(2)
  })

  it('asks for the folder again when its listing changes', async () => {
    let count = 3
    const hub = installHub({
      details: (path) => ({ node: 'node-a', entry: dir('data', { path }, '/srv'), details: { item_count: count }, cached: false }),
    })
    const { rerender } = mount([], '/srv/data', { revision: '3' })
    await screen.findByText('3 items')
    count = 4
    rerender(<DetailsPane node={node} folder="/srv/data" selection={[]} onClose={() => undefined} revision="4" />)
    await screen.findByText('4 items')
    expect(detailsUrls(hub)).toHaveLength(2)
  })
})
