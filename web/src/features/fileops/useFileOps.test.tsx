import { act, cleanup, renderHook, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { BatchResponse, ConflictMode, FileEntry, ItemResult, NodeSummary, TransferJob, TrashItem } from '../../proto/generated'
import { entry, folder } from '../browser/testData'
import type { JobControls, JobInit, JobUpdate, TransferStore } from '../transfers/types'
import * as api from './api'
import { restoreTrash } from '../trash/api'
import { subscribeChanges, type Change } from './changes'
import { clearClipboard, copyToClipboard, cutToClipboard, getClipboard } from './clipboard'
import { registerUnsavedEdit } from '../../app/unsaved'
import { createTransfer } from '../transfers/server'
import { hubJob as makeHubJob } from '../transfers/testData'
import { FileOpsProvider } from './FileOpsProvider'
import { testNode } from './testNodes'
import { useFileOps } from './useFileOps'

vi.mock('./api')
vi.mock('../trash/api')
// The hub's job list, as the clipboard watches it to settle a cut that is moving.
const hubList = vi.hoisted(() => ({ jobs: [] as unknown[], listeners: new Set<() => void>() }))
vi.mock('../transfers/server', () => ({
  createTransfer: vi.fn(),
  resolveTransfer: vi.fn(),
  cancelTransfer: vi.fn(),
  getServerJobs: () => hubList.jobs,
  subscribeServerJobs: (l: () => void) => {
    hubList.listeners.add(l)
    return () => hubList.listeners.delete(l)
  },
  refreshServerJobs: () => Promise.resolve(),
  serverJobsLoaded: () => true,
}))
function setHubJobs(...jobs: unknown[]) {
  hubList.jobs = jobs
  for (const l of [...hubList.listeners]) l()
}
let nodeList: NodeSummary[] = []
vi.mock('../nodes/nodes', () => ({ getKnownNodes: () => nodeList }))

interface FakeJob {
  init: JobInit
  controls: JobControls
  updates: JobUpdate[]
  finished: { status: string; error: string | null } | null
}
const jobs: FakeJob[] = []
const store: TransferStore = {
  create: (init, controls) => {
    jobs.push({ init, controls, updates: [], finished: null })
    return String(jobs.length - 1)
  },
  update: (id, patch) => void jobs[Number(id)]!.updates.push(patch),
  finish: (id, status, error) => void (jobs[Number(id)]!.finished = { status, error: error ?? null }),
  cancel: () => undefined,
  retry: () => undefined,
  pause: () => undefined,
  resume: () => undefined,
  syncServerJobs: () => undefined,
  remove: () => undefined,
  clearFinished: () => undefined,
  subscribe: () => () => undefined,
  getSnapshot: () => [],
}
vi.mock('../transfers/TransferProvider', () => ({ useTransfers: () => ({ jobs: [], store }) }))

const changes: Change[] = []
let unsubscribe: () => void

beforeEach(() => {
  nodeList = [testNode(), testNode({ id: 'id-b', name: 'node-b', hostname: 'node-b' })]
  jobs.length = 0
  changes.length = 0
  unsubscribe = subscribeChanges((c) => changes.push(c))
})
afterEach(() => {
  unsubscribe()
  clearClipboard()
  hubList.jobs = []
  hubList.listeners.clear()
  cleanup()
  vi.resetAllMocks()
})

const wrapper = ({ children }: { children: ReactNode }) => <FileOpsProvider>{children}</FileOpsProvider>
const setup = () => renderHook(() => useFileOps(), { wrapper }).result

const a = entry('a.txt', { size: 5 }, '/srv/src')
const b = entry('b.txt', { size: 6 }, '/srv/src')
const docs = folder('docs', {}, '/srv/src')

const done = (source: string): ItemResult => ({ source, status: 'done' })
const batch = (...results: ItemResult[]): BatchResponse => ({ node: 'node-a', results })
const conflictOn = (source: string): ItemResult => ({
  source,
  status: 'conflict',
  existing: entry(source.split('/').pop()!, { size: 1 }, '/srv/dest'),
})

describe('transfer', () => {
  it('copies one item per request as a job and refreshes the destination', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) => batch(done(body.sources[0]!)))
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a, b], '/srv/dest'))

    expect(vi.mocked(api.copy).mock.calls.map((c) => [c[1].sources, c[1].dest_dir, c[1].conflict])).toEqual([
      [[a.path], '/srv/dest', 'ask'],
      [[b.path], '/srv/dest', 'ask'],
    ])
    expect(jobs[0]!.init).toMatchObject({ kind: 'copy', title: 'Copying 2 items to dest', node: 'node-a', destDir: '/srv/dest', itemsTotal: 2 })
    expect(jobs[0]!.finished).toEqual({ status: 'done', error: null })
    expect(jobs[0]!.updates.at(-1)).toMatchObject({ currentItem: null })
    expect(jobs[0]!.updates.some((u) => u.itemsDone === 2)).toBe(true)
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/dest' })
  })

  it('names a single item in the title', async () => {
    vi.mocked(api.move).mockResolvedValue(batch(done(a.path)))
    const ops = setup()
    await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
    expect(jobs[0]!.init.title).toBe('Moving “a.txt” to dest')
  })

  it('moves: refreshes the source folder too, and the whole node when a folder moved', async () => {
    vi.mocked(api.move).mockImplementation(async (_n, body) => batch(done(body.sources[0]!)))
    const ops = setup()
    await act(() => ops.current.transfer('move', 'node-a', [a, docs], '/srv/dest'))
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
    expect(changes).toContainEqual({ kind: 'node', node: 'node-a' })
  })

  it('asks about a conflict in the dialog (job waits), then resends with the answer', async () => {
    const modes: ConflictMode[] = []
    vi.mocked(api.copy).mockImplementation(async (_n, body) => {
      modes.push(body.conflict!)
      return batch(body.conflict === 'ask' ? conflictOn(body.sources[0]!) : done(body.sources[0]!))
    })
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.transfer('copy', 'node-a', [a], '/srv/dest')
    })
    const dialog = await screen.findByRole('dialog', { name: '“a.txt” already exists in dest' })
    expect(dialog).toBeTruthy()
    expect(jobs[0]!.updates.some((u) => u.status === 'waiting')).toBe(true)
    await userEvent.setup().click(screen.getByRole('button', { name: 'Keep both' }))
    await act(() => finished)
    expect(modes).toEqual(['ask', 'keep_both'])
    expect(jobs[0]!.finished?.status).toBe('done')
    expect(jobs[0]!.updates.filter((u) => u.status === 'running').length).toBeGreaterThan(1)
  })

  it('shows one conflict dialog at a time for concurrent transfers', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) =>
      batch(body.conflict === 'ask' ? conflictOn(body.sources[0]!) : done(body.sources[0]!)),
    )
    const ops = setup()
    let both: Promise<unknown>
    act(() => {
      both = Promise.all([
        ops.current.transfer('copy', 'node-a', [a], '/srv/dest'),
        ops.current.transfer('copy', 'node-a', [b], '/srv/dest'),
      ])
    })
    await screen.findByRole('dialog', { name: '“a.txt” already exists in dest' })
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    await userEvent.setup().click(screen.getByRole('button', { name: 'Skip' }))
    await screen.findByRole('dialog', { name: '“b.txt” already exists in dest' })
    await userEvent.setup().click(screen.getByRole('button', { name: 'Skip' }))
    await act(() => both)
    expect(jobs.map((j) => j.finished?.status)).toEqual(['done', 'done'])
  })

  it('Cancel in the dialog ends the job cancelled and leaves the rest', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) => batch(conflictOn(body.sources[0]!)))
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.transfer('copy', 'node-a', [a, b], '/srv/dest')
    })
    await screen.findByRole('dialog')
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
    await act(() => finished)
    expect(jobs[0]!.finished?.status).toBe('cancelled')
    expect(api.copy).toHaveBeenCalledTimes(2)
  })

  it('summarizes failures in the job and a notice that stays', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) =>
      batch(
        body.sources[0] === a.path
          ? done(a.path)
          : { source: b.path, status: 'failed', error: { code: 'permission_denied', message: 'denied' } },
      ),
    )
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a, b], '/srv/dest'))
    expect(jobs[0]!.finished?.status).toBe('done')
    expect(jobs[0]!.finished?.error).toMatch(/“b.txt” couldn't be copied/)
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('“b.txt”'))
  })

  it('fails the job when every item failed, including a request that throws', async () => {
    vi.mocked(api.copy).mockRejectedValue(new ApiError('node_offline', 503, 'offline'))
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a], '/srv/dest'))
    expect(jobs[0]!.finished?.status).toBe('failed')
    expect(jobs[0]!.finished?.error).toContain('That node is offline')
  })

  it("a cancel from the panel stops between items and doesn't send the rest", async () => {
    let release: (r: BatchResponse) => void = () => undefined
    vi.mocked(api.copy).mockImplementation(
      (_n, _body, signal) =>
        new Promise<BatchResponse>((resolve, reject) => {
          release = resolve
          signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
        }),
    )
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.transfer('copy', 'node-a', [a, b], '/srv/dest')
    })
    await waitFor(() => expect(api.copy).toHaveBeenCalledTimes(1))
    jobs[0]!.controls.cancel()
    await act(() => finished)
    expect(api.copy).toHaveBeenCalledTimes(1)
    expect(release).toBeTypeOf('function')
    // The panel's store marks the job cancelled itself; the operation doesn't finish it again.
    expect(jobs[0]!.finished).toBeNull()
  })

  it('a cancel from the panel takes an open conflict dialog away', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) => batch(conflictOn(body.sources[0]!)))
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.transfer('copy', 'node-a', [a, b], '/srv/dest')
    })
    await screen.findByRole('dialog')
    act(() => jobs[0]!.controls.cancel())
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    await act(() => finished)
    expect(api.copy).toHaveBeenCalledTimes(2)
  })

  it('does not offer Replace when copying an item into its own folder', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) => ({
      node: 'node-a',
      results: [{ source: body.sources[0]!, status: 'conflict', existing: a }],
    }))
    const ops = setup()
    act(() => void ops.current.transfer('copy', 'node-a', [a], '/srv/src'))
    await screen.findByRole('dialog')
    expect(screen.queryByRole('button', { name: 'Replace' })).toBeNull()
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
  })

  it('asks before moving the file that is open with unsaved edits, and stops on no', async () => {
    vi.mocked(api.move).mockResolvedValue(batch(done(a.path)))
    const off = registerUnsavedEdit({ node: 'node-a', path: a.path, name: a.name })
    try {
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.transfer('move', 'node-a', [a], '/srv/dest')
      })
      await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
      await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
      await act(() => finished)
      expect(api.move).not.toHaveBeenCalled()
      expect(jobs).toHaveLength(0)
    } finally {
      off()
    }
  })
})

describe('paste', () => {
  it('tells the user when there is nothing to paste or it is the same folder', async () => {
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/dest' }))
    expect((await screen.findByRole('status')).textContent).toContain('Nothing to paste.')
    cutToClipboard('node-a', '/srv/src', [a])
    await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/src' }))
    expect(await screen.findByText("They're already in this folder.")).toBeTruthy()
    expect(api.move).not.toHaveBeenCalled()
  })

  it('copies without touching the clipboard', async () => {
    vi.mocked(api.copy).mockResolvedValue(batch(done(a.path)))
    copyToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/dest' }))
    expect(api.copy).toHaveBeenCalled()
    expect(getClipboard()).not.toBeNull()
  })

  it('moves a cut and clears the clipboard afterwards', async () => {
    vi.mocked(api.move).mockResolvedValue(batch(done(a.path)))
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/dest' }))
    expect(api.move).toHaveBeenCalled()
    expect(getClipboard()).toBeNull()
  })

  it('keeps a cut that failed so the user can try again', async () => {
    vi.mocked(api.move).mockResolvedValue(batch({ source: a.path, status: 'failed', error: { code: 'io', message: 'disk' } }))
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/dest' }))
    expect(getClipboard()).not.toBeNull()
  })
})

describe('trash', () => {
  it('asks before trashing the file that is open with unsaved edits', async () => {
    vi.mocked(api.trash).mockResolvedValue(batch(done(a.path)))
    const off = registerUnsavedEdit({ node: 'node-a', path: a.path, name: a.name })
    try {
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.trash('node-a', [a])
      })
      await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
      expect(api.trash).not.toHaveBeenCalled()
      await userEvent.setup().click(screen.getByRole('button', { name: 'Discard changes' }))
      await act(() => finished)
      expect(api.trash).toHaveBeenCalledTimes(1)
    } finally {
      off()
    }
  })

  it('does not ask for a different file', async () => {
    vi.mocked(api.trash).mockResolvedValue(batch(done(b.path)))
    const off = registerUnsavedEdit({ node: 'node-a', path: a.path, name: a.name })
    try {
      const ops = setup()
      await act(() => ops.current.trash('node-a', [b]))
      expect(api.trash).toHaveBeenCalledTimes(1)
    } finally {
      off()
    }
  })

  it('trashes in one request, tells the user and refreshes folder and trash', async () => {
    vi.mocked(api.trash).mockResolvedValue(batch(done(a.path), done(b.path)))
    const ops = setup()
    await act(() => ops.current.trash('node-a', [a, b]))
    expect(api.trash).toHaveBeenCalledWith('node-a', { paths: [a.path, b.path] })
    expect(await screen.findByText('Moved 2 items to the trash')).toBeTruthy()
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
    expect(changes).toContainEqual({ kind: 'trash', node: 'node-a' })
  })

  it('offers permanent deletion for items that cannot be trashed, and only deletes on yes', async () => {
    vi.mocked(api.trash).mockResolvedValue(
      batch(done(a.path), { source: b.path, status: 'failed', error: { code: 'cannot_trash', message: 'no trash' } }),
    )
    vi.mocked(api.deletePermanently).mockResolvedValue(batch(done(b.path)))
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.trash('node-a', [a, b])
    })
    const dialog = await screen.findByRole('dialog', { name: 'Delete permanently?' })
    expect(dialog.textContent).toContain('b.txt')
    expect(dialog.textContent).not.toContain('a.txt')
    await userEvent.setup().click(screen.getByRole('button', { name: 'Delete permanently' }))
    await act(() => finished)
    expect(api.deletePermanently).toHaveBeenCalledWith('node-a', { paths: [b.path] })
    expect(await screen.findByText('Moved “a.txt” to the trash, and deleted one item permanently')).toBeTruthy()
  })

  it('leaves the items alone when the user declines', async () => {
    vi.mocked(api.trash).mockResolvedValue(
      batch({ source: b.path, status: 'failed', error: { code: 'cannot_trash', message: 'no trash' } }),
    )
    const ops = setup()
    let finished: Promise<void>
    act(() => {
      finished = ops.current.trash('node-a', [b])
    })
    await screen.findByRole('dialog')
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
    await act(() => finished)
    expect(api.deletePermanently).not.toHaveBeenCalled()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('names the items that failed for other reasons', async () => {
    vi.mocked(api.trash).mockResolvedValue(
      batch(done(a.path), { source: b.path, status: 'failed', error: { code: 'permission_denied', message: 'denied' } }),
    )
    const ops = setup()
    await act(() => ops.current.trash('node-a', [a, b]))
    expect((await screen.findByRole('alert')).textContent).toContain('“b.txt” couldn\'t be moved to the trash. Permission denied')
  })

  it('shows a notice when the whole request fails', async () => {
    vi.mocked(api.trash).mockRejectedValue(new ApiError('node_offline', 503, 'offline'))
    const ops = setup()
    await act(() => ops.current.trash('node-a', [a]))
    expect((await screen.findByRole('alert')).textContent).toContain('That node is offline.')
  })
})

describe('mkdir and rename', () => {
  it('creates a folder, refreshes the parent and resolves with the entry', async () => {
    const created = folder('new', {}, '/srv/src')
    vi.mocked(api.mkdir).mockResolvedValue({ node: 'node-a', entry: created })
    const ops = setup()
    const got = await act(() => ops.current.mkdir('node-a', '/srv/src', 'new'))
    expect(api.mkdir).toHaveBeenCalledWith('node-a', { path: '/srv/src/new' })
    expect(got).toEqual(created)
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
  })

  it('joins onto the root without a double slash', async () => {
    vi.mocked(api.mkdir).mockResolvedValue({ node: 'node-a', entry: folder('x', {}, '') })
    const ops = setup()
    await act(() => ops.current.mkdir('node-a', '/', 'x'))
    expect(api.mkdir).toHaveBeenCalledWith('node-a', { path: '/x' })
  })

  it('rejects with the ApiError and shows no notice, so the inline editor can show it', async () => {
    const err = new ApiError('conflict', 409, 'exists')
    vi.mocked(api.mkdir).mockRejectedValue(err)
    vi.mocked(api.rename).mockRejectedValue(err)
    const ops = setup()
    await expect(ops.current.mkdir('node-a', '/srv/src', 'new')).rejects.toBe(err)
    await expect(ops.current.rename('node-a', a, 'b.txt')).rejects.toBe(err)
    expect(screen.queryByRole('alert')).toBeNull()
    expect(changes).toEqual([])
  })

  it('renames, refreshes the folder, and the whole node for a folder', async () => {
    vi.mocked(api.rename).mockResolvedValue({ node: 'node-a', entry: { ...docs, name: 'docs2', path: '/srv/src/docs2' } })
    const ops = setup()
    const got = await act(() => ops.current.rename('node-a', docs, 'docs2'))
    expect(api.rename).toHaveBeenCalledWith('node-a', { path: docs.path, new_name: 'docs2' })
    expect(got.name).toBe('docs2')
    expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
    expect(changes).toContainEqual({ kind: 'node', node: 'node-a' })
  })
})

describe('notices', () => {
  it('info notices fade, error notices stay until dismissed', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      vi.mocked(api.trash).mockResolvedValue(
        batch(done(a.path), { source: b.path, status: 'failed', error: { code: 'io', message: 'disk' } }),
      )
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a, b]))
      expect(screen.getByRole('status')).toBeTruthy()
      expect(screen.getByRole('alert')).toBeTruthy()
      await act(() => vi.advanceTimersByTimeAsync(6000))
      expect(screen.queryByText(/to the trash$/)).toBeNull()
      expect(screen.getByRole('alert')).toBeTruthy()
      await act(async () => screen.getByRole('button', { name: 'Dismiss' }).click())
      expect(screen.queryByRole('alert')).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('between nodes', () => {
  const hubJob = { id: 'job-1' } as TransferJob
  /** The hub takes the next job as `queued`, and has it in its list (as `createTransfer` does). */
  const hubQueuesTheMove = () => {
    vi.mocked(createTransfer).mockResolvedValue(hubJob)
    setHubJobs(makeHubJob({ id: 'job-1', kind: 'move', state: 'queued' }))
  }

  it('hands a drop on another node to the hub, with no local job', async () => {
    vi.mocked(createTransfer).mockResolvedValue(hubJob)
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a, docs], '/srv/dest', 'node-b'))
    expect(createTransfer).toHaveBeenCalledWith({
      kind: 'copy',
      source_node: 'node-a',
      sources: [a.path, docs.path],
      dest_node: 'node-b',
      dest_dir: '/srv/dest',
      conflict: 'ask',
    })
    expect(jobs).toHaveLength(0)
    expect(api.copy).not.toHaveBeenCalled()
    expect(api.move).not.toHaveBeenCalled()
  })

  it('starts a hub move for a move', async () => {
    vi.mocked(createTransfer).mockResolvedValue(hubJob)
    const ops = setup()
    await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest', 'node-b'))
    expect(vi.mocked(createTransfer).mock.calls[0]![0]).toMatchObject({ kind: 'move', sources: [a.path], conflict: 'ask' })
  })

  it('keeps working on the same node when the destination node is the source node', async () => {
    vi.mocked(api.copy).mockImplementation(async (_n, body) => batch(done(body.sources[0]!)))
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a], '/srv/dest', 'node-a'))
    expect(createTransfer).not.toHaveBeenCalled()
    expect(api.copy).toHaveBeenCalled()
  })

  it("shows the hub's refusal as a notice", async () => {
    vi.mocked(createTransfer).mockRejectedValue(new ApiError('node_offline', 503, 'node-b is offline'))
    const ops = setup()
    await act(() => ops.current.transfer('copy', 'node-a', [a], '/srv/dest', 'node-b'))
    expect((await screen.findByRole('alert')).textContent).toContain("Couldn't start copying “a.txt” to node-b. That node is offline.")
  })

  it('pastes a copy into another node as a hub copy and keeps the clipboard', async () => {
    vi.mocked(createTransfer).mockResolvedValue(hubJob)
    copyToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(vi.mocked(createTransfer).mock.calls[0]![0]).toMatchObject({ kind: 'copy', source_node: 'node-a', dest_node: 'node-b', dest_dir: '/srv/dest' })
    expect(getClipboard()).not.toBeNull()
  })

  it('pastes a cut into another node as a hub move and keeps the cut until the move is done', async () => {
    hubQueuesTheMove()
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(vi.mocked(createTransfer).mock.calls[0]![0]).toMatchObject({ kind: 'move', sources: [a.path] })
    // The hub has the job, but the move hasn't happened yet: the cut stays.
    expect(getClipboard()).toMatchObject({ mode: 'cut', moving: { job: 'job-1' } })
    act(() => setHubJobs(makeHubJob({ id: 'job-1', kind: 'move', state: 'running' })))
    expect(getClipboard()).not.toBeNull()
    act(() => setHubJobs(makeHubJob({ id: 'job-1', kind: 'move', state: 'done' })))
    expect(getClipboard()).toBeNull()
  })

  it('refuses to paste the same cut again while its move is going', async () => {
    hubQueuesTheMove()
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/other' }))
    expect(await screen.findByText(/already being moved/)).toBeTruthy()
    expect(createTransfer).toHaveBeenCalledTimes(1)
  })

  it('refuses a second paste started before the hub answered the first', async () => {
    let answer: (job: TransferJob) => void = () => undefined
    vi.mocked(createTransfer).mockReturnValue(new Promise((resolve) => (answer = resolve)))
    setHubJobs(makeHubJob({ id: 'job-1', kind: 'move', state: 'queued' }))
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    let first: Promise<void> = Promise.resolve()
    act(() => {
      first = ops.current.paste({ node: 'node-b', dir: '/srv/dest' })
    })
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(createTransfer).toHaveBeenCalledTimes(1)
    await act(async () => {
      answer(hubJob)
      await first
    })
    expect(getClipboard()?.moving).toEqual({ job: 'job-1' })
  })

  it.each(['failed', 'cancelled'])('keeps the cut, ready to paste again, when the hub move %s', async (state) => {
    hubQueuesTheMove()
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    act(() => setHubJobs(makeHubJob({ id: 'job-1', kind: 'move', state: state as TransferJob['state'] })))
    expect(getClipboard()).toMatchObject({ mode: 'cut', items: [a] })
    expect(getClipboard()?.moving).toBeUndefined()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(createTransfer).toHaveBeenCalledTimes(2)
  })

  it('keeps a cut the hub refused', async () => {
    vi.mocked(createTransfer).mockRejectedValue(new ApiError('unsupported', 501, "The agent on node-b can't receive copies."))
    cutToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(getClipboard()).not.toBeNull()
  })

  it("refuses to paste into a node that is offline or can't copy between nodes, without asking the hub", async () => {
    nodeList = [testNode(), testNode({ id: 'id-b', name: 'node-b', online: false })]
    copyToClipboard('node-a', '/srv/src', [a])
    const ops = setup()
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(await screen.findByText('node-b is offline.')).toBeTruthy()
    nodeList = [testNode(), testNode({ id: 'id-b', name: 'node-b', transfers: false })]
    await act(() => ops.current.paste({ node: 'node-b', dir: '/srv/dest' }))
    expect(createTransfer).not.toHaveBeenCalled()
  })

  it("asks before moving the file that is open with unsaved edits to another node", async () => {
    vi.mocked(createTransfer).mockResolvedValue(hubJob)
    const off = registerUnsavedEdit({ node: 'node-a', path: a.path, name: a.name })
    try {
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.transfer('move', 'node-a', [a], '/srv/dest', 'node-b')
      })
      await userEvent.setup().click(await screen.findByRole('button', { name: 'Discard changes' }))
      await act(() => finished)
      expect(createTransfer).toHaveBeenCalled()
    } finally {
      off()
    }
  })
})

describe('undo', () => {
  const undoButton = () => screen.queryByRole('button', { name: 'Undo' })
  const press = async () => {
    const button = await screen.findByRole('button', { name: 'Undo' })
    await act(async () => void button.click())
  }
  const trashItem = (e: FileEntry, id = `/srv/.keepnet-trash/${e.name}`): TrashItem => ({
    id,
    name: e.name,
    original_path: e.path,
    deleted_at_ms: 1,
    kind: e.kind,
    category: e.category,
    size: e.size,
    trash_dir: '/srv/.keepnet-trash',
  })
  const trashed = (e: FileEntry): ItemResult => ({ source: e.path, status: 'done', trash_item: trashItem(e) })
  /** A done move result: the entry in its new folder. */
  const movedTo = (e: FileEntry, dir: string, name = e.name): ItemResult => ({
    source: e.path,
    status: 'done',
    entry: { ...e, name, path: `${dir}/${name}` },
  })

  describe('trash', () => {
    it('offers Undo for what went to the trash, and restores it by trash id', async () => {
      vi.mocked(api.trash).mockResolvedValue(batch(trashed(a), trashed(b)))
      vi.mocked(restoreTrash).mockResolvedValue(
        batch(
          { source: trashItem(a).id, status: 'done', entry: a },
          { source: trashItem(b).id, status: 'done', entry: b },
        ),
      )
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a, b]))
      expect(screen.getByText('Moved 2 items to the trash')).toBeTruthy()
      changes.length = 0
      await press()
      expect(restoreTrash).toHaveBeenCalledWith('node-a', [trashItem(a).id, trashItem(b).id])
      expect(await screen.findByText('Restored 2 items')).toBeTruthy()
      expect(undoButton()).toBeNull()
      expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
      expect(changes).toContainEqual({ kind: 'trash', node: 'node-a' })
    })

    it('names one item, and says when the restore had to pick another name', async () => {
      vi.mocked(api.trash).mockResolvedValue(batch(trashed(a)))
      vi.mocked(restoreTrash).mockResolvedValue(
        batch({ source: trashItem(a).id, status: 'done', entry: { ...a, name: 'a (2).txt', path: '/srv/src/a (2).txt' } }),
      )
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a]))
      expect(screen.getByText('Moved “a.txt” to the trash')).toBeTruthy()
      await press()
      expect(await screen.findByText('Restored “a.txt” as “a (2).txt”')).toBeTruthy()
    })

    it('reports a partial restore as an error and still refreshes', async () => {
      vi.mocked(api.trash).mockResolvedValue(batch(trashed(a), trashed(b)))
      vi.mocked(restoreTrash).mockResolvedValue(
        batch(
          { source: trashItem(a).id, status: 'done', entry: a },
          { source: trashItem(b).id, status: 'failed', error: { code: 'not_found', message: 'gone' } },
        ),
      )
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a, b]))
      await press()
      expect((await screen.findByRole('alert')).textContent).toContain('“b.txt” couldn\'t be restored.')
      expect(screen.getByText('Restored “a.txt”')).toBeTruthy()
      expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
    })

    it('reports a restore that fails altogether', async () => {
      vi.mocked(api.trash).mockResolvedValue(batch(trashed(a)))
      vi.mocked(restoreTrash).mockRejectedValue(new ApiError('node_offline', 503, 'offline'))
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a]))
      await press()
      expect((await screen.findByRole('alert')).textContent).toContain('That node is offline.')
      expect(undoButton()).toBeNull()
    })

    it('has no Undo when everything was deleted permanently, and only restores the trashed part otherwise', async () => {
      vi.mocked(api.trash).mockResolvedValue(
        batch({ source: b.path, status: 'failed', error: { code: 'cannot_trash', message: 'no trash' } }),
      )
      vi.mocked(api.deletePermanently).mockResolvedValue(batch(done(b.path)))
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.trash('node-a', [b])
      })
      await screen.findByRole('dialog')
      await userEvent.setup().click(screen.getByRole('button', { name: 'Delete permanently' }))
      await act(() => finished)
      expect(await screen.findByText('Deleted one item permanently')).toBeTruthy()
      expect(undoButton()).toBeNull()

      cleanup()
      vi.mocked(api.trash).mockResolvedValue(
        batch(trashed(a), { source: b.path, status: 'failed', error: { code: 'cannot_trash', message: 'no trash' } }),
      )
      vi.mocked(restoreTrash).mockResolvedValue(batch({ source: trashItem(a).id, status: 'done', entry: a }))
      const again = setup()
      act(() => {
        finished = again.current.trash('node-a', [a, b])
      })
      await screen.findByRole('dialog')
      await userEvent.setup().click(screen.getByRole('button', { name: 'Delete permanently' }))
      await act(() => finished)
      await press()
      expect(restoreTrash).toHaveBeenCalledWith('node-a', [trashItem(a).id])
    })

    it('has no Undo when the node reports no trash ids', async () => {
      vi.mocked(api.trash).mockResolvedValue(batch(done(a.path)))
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a]))
      expect(screen.getByText('Moved “a.txt” to the trash')).toBeTruthy()
      expect(undoButton()).toBeNull()
    })
  })

  it('trash: keeps the Undo for what earlier batches trashed when a later batch fails', async () => {
    const many = Array.from({ length: api.MAX_BATCH_ITEMS + 1 }, (_, i) => entry(`f${i}.txt`, {}, '/srv/src'))
    vi.mocked(api.trash)
      .mockResolvedValueOnce(batch(...many.slice(0, api.MAX_BATCH_ITEMS).map(trashed)))
      .mockRejectedValueOnce(new ApiError('node_offline', 503, 'gone'))
    const ops = setup()
    await act(() => ops.current.trash('node-a', many))
    expect(screen.getByRole('alert')).toBeTruthy()
    expect(screen.getByText(`Moved ${api.MAX_BATCH_ITEMS} items to the trash`)).toBeTruthy()
    expect(undoButton()).toBeTruthy()
  })

  describe('move', () => {
    it('offers Undo that moves the items back to the folders they came from', async () => {
      const inDocs = entry('c.txt', {}, '/srv/other')
      vi.mocked(api.move).mockImplementation(async (_n, body) => {
        const source = [a, b, inDocs].find((e) => e.path === body.sources[0])
        return batch(source ? movedTo(source, body.dest_dir) : done(body.sources[0]!))
      })
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a, b, inDocs], '/srv/dest'))
      expect(screen.getByText('Moved 3 items to dest')).toBeTruthy()
      vi.mocked(api.move).mockClear()
      changes.length = 0
      await press()
      await screen.findByText('Moved 3 items back')
      expect(vi.mocked(api.move).mock.calls.map((c) => [c[1].sources, c[1].dest_dir, c[1].conflict])).toEqual([
        [['/srv/dest/a.txt'], '/srv/src', 'ask'],
        [['/srv/dest/b.txt'], '/srv/src', 'ask'],
        [['/srv/dest/c.txt'], '/srv/other', 'ask'],
      ])
      expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
      expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/other' })
      // The undo is not itself undoable.
      expect(undoButton()).toBeNull()
    })

    it('undoes only what moved: skipped and failed items are not part of it', async () => {
      vi.mocked(api.move).mockImplementation(async (_n, body) => {
        const src = body.sources[0]!
        if (src === a.path) return batch(movedTo(a, body.dest_dir))
        if (src === b.path) return batch({ source: b.path, status: 'failed', error: { code: 'io', message: 'disk' } })
        return batch(conflictOn(src))
      })
      const c = entry('c.txt', {}, '/srv/src')
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.transfer('move', 'node-a', [a, b, c], '/srv/dest')
      })
      await screen.findByRole('dialog', { name: /already exists/ })
      await userEvent.setup().click(screen.getByRole('button', { name: 'Skip' }))
      await act(() => finished)
      expect(screen.getByText('Moved “a.txt” to dest')).toBeTruthy()
      vi.mocked(api.move).mockClear()
      vi.mocked(api.move).mockImplementation(async (_n, body) => batch(movedTo(a, body.dest_dir)))
      await press()
      await screen.findByText('Moved “a.txt” back')
      expect(vi.mocked(api.move).mock.calls.map((x) => x[1].sources)).toEqual([['/srv/dest/a.txt']])
    })

    it('moves an item the move kept both ways back, then gives it its own name again', async () => {
      vi.mocked(api.move).mockResolvedValue(batch(movedTo(a, '/srv/dest', 'a (2).txt')))
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
      vi.mocked(api.move).mockClear()
      vi.mocked(api.move).mockResolvedValue(batch(done('/srv/dest/a (2).txt')))
      vi.mocked(api.rename).mockResolvedValue({ node: 'node-a', entry: a })
      await press()
      await screen.findByText('Moved “a.txt” back')
      expect(vi.mocked(api.move).mock.calls[0]![1].sources).toEqual(['/srv/dest/a (2).txt'])
      expect(vi.mocked(api.rename).mock.calls[0]![1]).toEqual({ path: '/srv/src/a (2).txt', new_name: 'a.txt' })
    })

    it('says so when the own name of a kept-both item is taken at home, and leaves it numbered', async () => {
      vi.mocked(api.move).mockResolvedValue(batch(movedTo(a, '/srv/dest', 'a (2).txt')))
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
      vi.mocked(api.move).mockResolvedValue(batch(done('/srv/dest/a (2).txt')))
      vi.mocked(api.rename).mockRejectedValue(new ApiError('conflict', 409, 'taken'))
      await press()
      expect(await screen.findByText("Couldn't undo: “a.txt” is taken now")).toBeTruthy()
    })

    it('offers no Undo for an item that replaced another (that file is in the trash)', async () => {
      vi.mocked(api.move).mockImplementation(async (_n, body) =>
        batch(body.conflict === 'ask' ? conflictOn(body.sources[0]!) : movedTo(a, body.dest_dir)),
      )
      const ops = setup()
      let finished: Promise<void>
      act(() => {
        finished = ops.current.transfer('move', 'node-a', [a], '/srv/dest')
      })
      await screen.findByRole('dialog', { name: /already exists/ })
      await userEvent.setup().click(screen.getByRole('button', { name: 'Replace' }))
      await act(() => finished)
      expect(screen.getByText('Moved “a.txt” to dest')).toBeTruthy()
      expect(undoButton()).toBeNull()
    })

    it('stops the whole undo when a conflict question in one folder is cancelled', async () => {
      const other = entry('c.txt', {}, '/srv/other')
      vi.mocked(api.move).mockImplementation(async (_n, body) => {
        const source = [a, other].find((e) => e.path === body.sources[0])!
        return batch(movedTo(source, body.dest_dir))
      })
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a, other], '/srv/dest'))
      vi.mocked(api.move).mockClear()
      vi.mocked(api.move).mockImplementation(async (_n, body) => batch(conflictOn(body.sources[0]!)))
      await press()
      await screen.findByRole('dialog', { name: /already exists/ })
      await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      // Only the first folder's item was tried; c.txt's folder was never asked about.
      expect(vi.mocked(api.move).mock.calls.map((c) => c[1].sources)).toEqual([['/srv/dest/a.txt']])
    })

    it('asks when the original name is taken now, and skipping leaves things as they are', async () => {
      vi.mocked(api.move).mockResolvedValueOnce(batch(movedTo(a, '/srv/dest')))
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
      vi.mocked(api.move).mockClear()
      vi.mocked(api.move).mockResolvedValue(batch(conflictOn('/srv/dest/a.txt')))
      await press()
      expect(await screen.findByRole('dialog', { name: /“a.txt” already exists in src/ })).toBeTruthy()
      await userEvent.setup().click(screen.getByRole('button', { name: 'Skip' }))
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      expect(vi.mocked(api.move).mock.calls.every((c) => c[1].conflict === 'ask')).toBe(true)
      expect(screen.queryByText(/back/)).toBeNull()
    })

    it('gives a cancelled move and a failed move no Undo', async () => {
      vi.mocked(api.move).mockResolvedValue(batch({ source: a.path, status: 'failed', error: { code: 'io', message: 'disk' } }))
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
      expect(undoButton()).toBeNull()
      expect(screen.queryByText(/^Moved/)).toBeNull()

      // Cancelled in the conflict dialog: item a was moved, c wasn't asked about.
      cleanup()
      const c = entry('c.txt', {}, '/srv/src')
      vi.mocked(api.move).mockImplementation(async (_n, body) =>
        batch(body.sources[0] === a.path ? movedTo(a, body.dest_dir) : conflictOn(body.sources[0]!)),
      )
      const again = setup()
      let finished: Promise<void>
      act(() => {
        finished = again.current.transfer('move', 'node-a', [a, c], '/srv/dest')
      })
      await screen.findByRole('dialog')
      await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
      await act(() => finished)
      expect(undoButton()).toBeNull()
    })

    it('shows a pasted cut within the node with Undo', async () => {
      vi.mocked(api.move).mockResolvedValue(batch(movedTo(a, '/srv/dest')))
      cutToClipboard('node-a', '/srv/src', [a])
      const ops = setup()
      await act(() => ops.current.paste({ node: 'node-a', dir: '/srv/dest' }))
      expect(screen.getByText('Moved “a.txt” to dest')).toBeTruthy()
      expect(undoButton()).toBeTruthy()
    })

    it('asks before moving back the file that is open with unsaved edits', async () => {
      vi.mocked(api.move).mockResolvedValue(batch(movedTo(a, '/srv/dest')))
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest'))
      vi.mocked(api.move).mockClear()
      const off = registerUnsavedEdit({ node: 'node-a', path: '/srv/dest/a.txt', name: 'a.txt' })
      try {
        await press()
        await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
        expect(api.move).not.toHaveBeenCalled()
        await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
        expect(api.move).not.toHaveBeenCalled()
      } finally {
        off()
      }
    })

    it('has no Undo between nodes', async () => {
      vi.mocked(createTransfer).mockResolvedValue({ id: 'job-1' } as TransferJob)
      const ops = setup()
      await act(() => ops.current.transfer('move', 'node-a', [a], '/srv/dest', 'node-b'))
      expect(undoButton()).toBeNull()
    })
  })

  describe('copy', () => {
    it('says what was copied, without Undo', async () => {
      vi.mocked(api.copy).mockImplementation(async (_n, body) => batch(done(body.sources[0]!)))
      const ops = setup()
      await act(() => ops.current.transfer('copy', 'node-a', [a, b, docs], '/srv/dest'))
      expect(screen.getByRole('status').textContent).toContain('Copied 3 items to dest')
      expect(undoButton()).toBeNull()
    })
  })

  describe('rename', () => {
    const renamed = { ...a, name: 'y.txt', path: '/srv/src/y.txt' }

    it('offers Undo that renames back and refreshes the folder', async () => {
      vi.mocked(api.rename).mockResolvedValueOnce({ node: 'node-a', entry: renamed })
      const ops = setup()
      await act(() => ops.current.rename('node-a', a, 'y.txt'))
      expect(screen.getByText('Renamed to “y.txt”')).toBeTruthy()
      vi.mocked(api.rename).mockResolvedValue({ node: 'node-a', entry: a })
      changes.length = 0
      await press()
      expect(api.rename).toHaveBeenLastCalledWith('node-a', { path: '/srv/src/y.txt', new_name: 'a.txt' })
      expect(await screen.findByText('Renamed back to “a.txt”')).toBeTruthy()
      expect(changes).toContainEqual({ kind: 'folder', node: 'node-a', dir: '/srv/src' })
      expect(undoButton()).toBeNull()
    })

    it('says so and changes nothing when the old name is taken now', async () => {
      vi.mocked(api.rename).mockResolvedValueOnce({ node: 'node-a', entry: renamed })
      const ops = setup()
      await act(() => ops.current.rename('node-a', a, 'y.txt'))
      vi.mocked(api.rename).mockRejectedValue(new ApiError('conflict', 409, 'exists'))
      changes.length = 0
      await press()
      expect((await screen.findByRole('alert')).textContent).toBe('Couldn\'t undo: “a.txt” is taken now')
      expect(changes).toEqual([])
      expect(undoButton()).toBeNull()
    })

    it('offers no Undo when the name did not change', async () => {
      vi.mocked(api.rename).mockResolvedValue({ node: 'node-a', entry: a })
      const ops = setup()
      await act(() => ops.current.rename('node-a', a, 'a.txt'))
      expect(undoButton()).toBeNull()
    })

    it('asks before renaming back the file that is open with unsaved edits', async () => {
      vi.mocked(api.rename).mockResolvedValueOnce({ node: 'node-a', entry: renamed })
      const ops = setup()
      await act(() => ops.current.rename('node-a', a, 'y.txt'))
      vi.mocked(api.rename).mockClear()
      const off = registerUnsavedEdit({ node: 'node-a', path: renamed.path, name: renamed.name })
      try {
        await press()
        await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
        await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }))
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
        expect(api.rename).not.toHaveBeenCalled()
      } finally {
        off()
      }
    })
  })

  it('keeps one undo notice: a new undoable action takes the old one away', async () => {
    vi.mocked(api.trash).mockResolvedValue(batch(trashed(a)))
    vi.mocked(api.rename).mockResolvedValue({ node: 'node-a', entry: { ...b, name: 'z.txt', path: '/srv/src/z.txt' } })
    const ops = setup()
    await act(() => ops.current.trash('node-a', [a]))
    await act(() => ops.current.rename('node-a', b, 'z.txt'))
    expect(screen.getAllByRole('button', { name: 'Undo' })).toHaveLength(1)
    expect(screen.queryByText('Moved “a.txt” to the trash')).toBeNull()
    expect(screen.getByText('Renamed to “z.txt”')).toBeTruthy()
    expect(restoreTrash).not.toHaveBeenCalled()
  })

  it('stays for about 8 seconds', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      vi.mocked(api.trash).mockResolvedValue(batch(trashed(a)))
      const ops = setup()
      await act(() => ops.current.trash('node-a', [a]))
      await act(() => vi.advanceTimersByTimeAsync(7000))
      expect(undoButton()).toBeTruthy()
      await act(() => vi.advanceTimersByTimeAsync(1500))
      expect(undoButton()).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })
})
