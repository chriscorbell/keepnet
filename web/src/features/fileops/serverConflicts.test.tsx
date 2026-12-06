import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { ResolveTransferRequest, TransferItem, TransferJob } from '../../proto/generated'
import { entry } from '../browser/testData'
import type { ConflictChoice, ConflictInfo } from './conflictTypes'
import { FileOpsProvider } from './FileOpsProvider'
import { RETRY_ASK_MS, startServerConflicts } from './serverConflicts'

const item = (name: string, extra: Partial<TransferItem> = {}): TransferItem => ({
  source: `/srv/src/${name}`,
  name,
  kind: 'file',
  status: 'conflict',
  conflict: 'ask',
  existing: entry(name, { size: 1 }, '/srv/dest'),
  bytes_total: 10,
  bytes_done: 0,
  files_total: 1,
  files_done: 0,
  files_failed: 0,
  left_out: 0,
  ...extra,
})

const job = (id: string, items: TransferItem[], extra: Partial<TransferJob> = {}): TransferJob => ({
  id,
  kind: 'copy',
  source_node: 'node-a',
  dest_node: 'node-b',
  dest_dir: '/srv/dest',
  state: 'running',
  bytes_total: 10,
  bytes_done: 0,
  files_total: items.length,
  files_done: 0,
  items,
  created_at_ms: 0,
  updated_at_ms: 0,
  ...extra,
})

/** A fake hub list plus a resolver the test answers by hand. */
function setup(initial: TransferJob[]) {
  let jobs = initial
  const publish = (next: TransferJob[]) => {
    jobs = next
    for (const l of [...listeners]) l()
  }
  const listeners = new Set<() => void>()
  const asked: Array<{ info: ConflictInfo; signal: AbortSignal | undefined; answer: (c: ConflictChoice) => void }> = []
  const calls: Array<['resolve', string, ResolveTransferRequest] | ['cancel', string]> = []
  const errors: unknown[] = []
  const deps = {
    getJobs: () => jobs,
    subscribe: (l: () => void) => {
      listeners.add(l)
      return () => void listeners.delete(l)
    },
    resolver: (info: ConflictInfo, signal?: AbortSignal) =>
      new Promise<ConflictChoice>((resolve) => {
        asked.push({ info, signal, answer: resolve })
        signal?.addEventListener('abort', () => resolve({ mode: 'cancel' }), { once: true })
      }),
    // Like the hub: answered items leave `conflict`; a cancelled job's items are cancelled.
    resolve: vi.fn(async (id: string, req: ResolveTransferRequest) => {
      calls.push(['resolve', id, req])
      const answered = new Set(req.answers.map((a) => a.source))
      const updated = jobs.find((j) => j.id === id)!
      const next = { ...updated, items: updated.items.map((i): TransferItem => (answered.has(i.source) ? { ...i, status: 'pending' } : i)) }
      publish(jobs.map((j) => (j.id === id ? next : j)))
      return next
    }),
    cancel: vi.fn(async (id: string) => {
      calls.push(['cancel', id])
      publish(jobs.map((j) => (j.id === id ? { ...j, state: 'cancelled', items: j.items.map((i): TransferItem => ({ ...i, status: 'cancelled' })) } : j)))
    }),
    refresh: vi.fn(async () => undefined),
    onError: (e: unknown) => void errors.push(e),
  }
  const stop = startServerConflicts(deps)
  return { deps, asked, calls, errors, publish, stop }
}

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))

afterEach(cleanup)

describe('startServerConflicts', () => {
  it('asks about a conflicted item with what the dialog shows', async () => {
    const t = setup([job('j1', [item('a.txt'), item('b.txt'), item('c.txt', { status: 'running' })])])
    await settle()
    expect(t.asked).toHaveLength(1)
    expect(t.asked[0]!.info).toMatchObject({
      operation: 'copy',
      node: 'node-b',
      destDir: '/srv/dest',
      name: 'a.txt',
      remaining: 1,
      incoming: { name: 'a.txt', kind: 'file', size: 10, node: 'node-a', path: '/srv/src/a.txt' },
    })
    expect(t.asked[0]!.info.existing.path).toBe('/srv/dest/a.txt')
    t.stop()
  })

  it('does nothing for jobs without conflicts', async () => {
    const t = setup([job('j1', [item('a.txt', { status: 'running' })])])
    await settle()
    expect(t.asked).toHaveLength(0)
    t.stop()
  })

  it('answers one item and asks the next question only after refreshing', async () => {
    const t = setup([job('j1', [item('a.txt'), item('b.txt')])])
    await settle()
    t.asked[0]!.answer({ mode: 'keep_both', applyToAll: false })
    await settle()
    expect(t.calls).toEqual([['resolve', 'j1', { answers: [{ source: '/srv/src/a.txt', conflict: 'keep_both' }] }]])
    expect(t.deps.refresh).toHaveBeenCalledTimes(1)
    // The hub still lists a.txt as a conflict (a stale poll): it isn't asked about twice, b.txt is next.
    expect(t.asked).toHaveLength(2)
    expect(t.asked[1]!.info.name).toBe('b.txt')
    t.stop()
  })

  it('never asks twice about an item whose answer is in flight, even when the list changes', async () => {
    const t = setup([job('j1', [item('a.txt')])])
    let release!: () => void
    t.deps.resolve.mockImplementation(() => new Promise<TransferJob>((r) => (release = () => r(job('j1', [item('a.txt', { status: 'pending' })])))))
    await settle()
    t.asked[0]!.answer({ mode: 'replace', applyToAll: false })
    await settle()
    t.publish([job('j1', [item('a.txt')], { updated_at_ms: 5 })])
    t.publish([job('j1', [item('a.txt')], { updated_at_ms: 6 })])
    await settle()
    expect(t.asked).toHaveLength(1)
    release()
    await settle()
    t.stop()
  })

  it('answers every conflicted item of the job at once for "apply to all"', async () => {
    const t = setup([job('j1', [item('a.txt'), item('b.txt'), item('c.txt')]), job('j2', [item('z.txt')])])
    await settle()
    t.asked[0]!.answer({ mode: 'skip', applyToAll: true })
    await settle()
    expect(t.calls).toEqual([
      [
        'resolve',
        'j1',
        {
          answers: [
            { source: '/srv/src/a.txt', conflict: 'skip' },
            { source: '/srv/src/b.txt', conflict: 'skip' },
            { source: '/srv/src/c.txt', conflict: 'skip' },
          ],
        },
      ],
    ])
    // The other job is a separate question.
    await settle()
    expect(t.asked.map((q) => q.info.name)).toEqual(['a.txt', 'z.txt'])
    t.stop()
  })

  it('cancels the job on Cancel and asks nothing more about it', async () => {
    const t = setup([job('j1', [item('a.txt'), item('b.txt')])])
    await settle()
    t.asked[0]!.answer({ mode: 'cancel' })
    await settle()
    expect(t.calls).toEqual([['cancel', 'j1']])
    expect(t.deps.refresh).toHaveBeenCalled()
    t.publish([job('j1', [item('a.txt', { status: 'cancelled' }), item('b.txt', { status: 'cancelled' })], { state: 'cancelled' })])
    await settle()
    expect(t.asked).toHaveLength(1)
    t.stop()
  })

  it('asks about conflicts that show up later, and about an item that comes back as a conflict', async () => {
    const t = setup([job('j1', [item('a.txt', { status: 'running' })])])
    await settle()
    expect(t.asked).toHaveLength(0)
    t.publish([job('j1', [item('a.txt')])])
    await settle()
    expect(t.asked).toHaveLength(1)
    t.asked[0]!.answer({ mode: 'replace', applyToAll: false })
    await settle()
    // Answered; the hub moves on, then the name is taken again at the last step.
    t.publish([job('j1', [item('a.txt', { status: 'running' })])])
    t.publish([job('j1', [item('a.txt')])])
    await settle()
    expect(t.asked).toHaveLength(2)
    t.stop()
  })

  it('withdraws the question when the item stops being a conflict (job cancelled elsewhere)', async () => {
    const t = setup([job('j1', [item('a.txt')])])
    await settle()
    t.publish([job('j1', [item('a.txt', { status: 'cancelled' })], { state: 'cancelled' })])
    await settle()
    expect(t.asked[0]!.signal?.aborted).toBe(true)
    // The withdrawn question is not an answer.
    expect(t.calls).toEqual([])
    t.stop()
  })

  it('reports a failed answer, does not ask again in a loop, and asks again after a pause', async () => {
    let now = 1_000_000
    const clock = vi.spyOn(Date, 'now').mockImplementation(() => now)
    try {
      const t = setup([job('j1', [item('a.txt')])])
      t.deps.resolve.mockRejectedValue(new ApiError('internal', 502, 'bad gateway'))
      await settle()
      t.asked[0]!.answer({ mode: 'skip', applyToAll: false })
      await settle()
      expect(t.errors).toHaveLength(1)
      t.publish([job('j1', [item('a.txt')], { updated_at_ms: 9 })])
      await settle()
      expect(t.asked).toHaveLength(1)
      now += RETRY_ASK_MS
      t.publish([job('j1', [item('a.txt')], { updated_at_ms: 10 })])
      await settle()
      expect(t.asked).toHaveLength(2)
      t.stop()
    } finally {
      clock.mockRestore()
    }
  })

  it('stops asking, and takes the question away, when stopped', async () => {
    const t = setup([job('j1', [item('a.txt')])])
    await settle()
    t.stop()
    expect(t.asked[0]!.signal?.aborted).toBe(true)
    t.publish([job('j2', [item('b.txt')])])
    await settle()
    expect(t.asked).toHaveLength(1)
  })
})

// The whole thing with the real dialog, through the provider.
const serverMock = vi.hoisted(() => {
  const state = { jobs: [] as unknown[], listeners: new Set<() => void>() }
  return state
})
vi.mock('../transfers/server', () => ({
  createTransfer: vi.fn(),
  resolveTransfer: vi.fn(async () => ({ items: [] })),
  cancelTransfer: vi.fn(async () => ({})),
  getServerJobs: () => serverMock.jobs,
  subscribeServerJobs: (l: () => void) => {
    serverMock.listeners.add(l)
    return () => void serverMock.listeners.delete(l)
  },
  pollFailures: vi.fn(() => 0),
  serverJobsLoaded: () => true,
  refreshServerJobs: vi.fn(async () => undefined),
}))

describe('ServerConflicts in the provider', () => {
  beforeEach(() => {
    serverMock.jobs = []
  })

  it('shows the conflict dialog for a hub job, one at a time, and sends the answer', async () => {
    const { resolveTransfer } = await import('../transfers/server')
    serverMock.jobs = [job('j1', [item('a.txt'), item('b.txt')])]
    render(<FileOpsProvider>{null}</FileOpsProvider>)
    expect(await screen.findByRole('dialog', { name: '“a.txt” already exists in dest' })).toBeTruthy()
    expect(screen.getAllByRole('dialog')).toHaveLength(1)
    await userEvent.setup().click(screen.getByRole('checkbox'))
    await userEvent.setup().click(screen.getByRole('button', { name: 'Keep both' }))
    await waitFor(() =>
      expect(resolveTransfer).toHaveBeenCalledWith('j1', {
        answers: [
          { source: '/srv/src/a.txt', conflict: 'keep_both' },
          { source: '/srv/src/b.txt', conflict: 'keep_both' },
        ],
      }),
    )
  })
})
