import { act, cleanup, render } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { TransferProvider, useTransfers } from './TransferProvider'
import { createTransfer, getServerJobs, refreshServerJobs, resetServerJobs } from './server'
import { hubJob } from './testData'
import type { TransferJob } from '../../proto/generated'
import type { TransferStore } from './types'

let store!: TransferStore
function Grab() {
  const t = useTransfers()
  useEffect(() => {
    store = t.store
  }, [t.store])
  return null
}

let hubJobs: TransferJob[] = []
const fetchMock = vi.fn()
const polls = () => fetchMock.mock.calls.filter(([, init]) => (init as RequestInit).method === 'GET').length

function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { value: state, configurable: true })
  document.dispatchEvent(new Event('visibilitychange'))
}

const leave = () => {
  const e = new Event('beforeunload', { cancelable: true })
  window.dispatchEvent(e)
  return e
}

async function mount() {
  render(
    <TransferProvider>
      <Grab />
    </TransferProvider>,
  )
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

beforeEach(() => {
  vi.useFakeTimers()
  hubJobs = []
  fetchMock.mockReset()
  fetchMock.mockImplementation((_url: string, init: RequestInit) =>
    Promise.resolve(new Response(init.method === 'GET' ? JSON.stringify({ jobs: hubJobs }) : JSON.stringify(hubJobs[0]), { status: 200 })),
  )
  vi.stubGlobal('fetch', fetchMock)
  setVisibility('visible')
})

afterEach(() => {
  cleanup()
  resetServerJobs()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('TransferProvider polling', () => {
  it('polls at once, then about every 15 s while no hub job is unfinished', async () => {
    hubJobs = [hubJob({ state: 'done' })]
    await mount()
    expect(polls()).toBe(1)
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-j1'])
    await advance(14_000)
    expect(polls()).toBe(1)
    await advance(1_000)
    expect(polls()).toBe(2)
    await advance(15_000)
    expect(polls()).toBe(3)
  })

  it('polls about every second while a hub job is unfinished, and slows down when it ends', async () => {
    hubJobs = [hubJob({ state: 'running' })]
    await mount()
    await advance(3_000)
    expect(polls()).toBe(4)
    hubJobs = [hubJob({ state: 'done', files_done: 1, updated_at_ms: 2 })]
    await advance(1_000)
    expect(store.getSnapshot()[0]?.status).toBe('done')
    const seen = polls()
    await advance(10_000)
    expect(polls()).toBe(seen)
    await advance(5_000)
    expect(polls()).toBe(seen + 1)
  })

  it('polls slowly while the only unfinished job is paused, every 5 s while one waits for an answer', async () => {
    hubJobs = [hubJob({ state: 'paused' })]
    await mount()
    await advance(14_000)
    expect(polls()).toBe(1)
    await advance(1_000)
    expect(polls()).toBe(2)
    hubJobs = [hubJob({ state: 'paused' }), hubJob({ id: 'j2', state: 'needs_answer' })]
    await advance(15_000)
    expect(polls()).toBe(3)
    await advance(4_999)
    expect(polls()).toBe(3)
    await advance(1)
    expect(polls()).toBe(4)
  })

  it('backs off while the hub fails, and goes back to every second once it answers', async () => {
    hubJobs = [hubJob({ state: 'running' })]
    await mount()
    expect(polls()).toBe(1)
    fetchMock.mockImplementation(() => Promise.resolve(new Response('{"code":"internal","message":"down"}', { status: 500 })))
    await advance(1_000) // fails: next in 2 s
    expect(polls()).toBe(2)
    await advance(1_999)
    expect(polls()).toBe(2)
    await advance(1) // fails: next in 4 s
    expect(polls()).toBe(3)
    await advance(3_999)
    expect(polls()).toBe(3)
    await advance(1)
    expect(polls()).toBe(4)
    for (let i = 0; i < 10; i++) await advance(60_000)
    const capped = polls()
    await advance(60_000)
    expect(polls()).toBe(capped + 1)
    fetchMock.mockImplementation(() => Promise.resolve(new Response(JSON.stringify({ jobs: hubJobs }), { status: 200 })))
    await advance(60_000)
    const ok = polls()
    await advance(1_000)
    expect(polls()).toBe(ok + 1)
  })

  it('speeds up right after a job is created', async () => {
    await mount()
    expect(polls()).toBe(1)
    hubJobs = [hubJob({ id: 'new', state: 'queued' })]
    await act(async () => {
      await createTransfer({ kind: 'copy', source_node: 'node-a', sources: ['/x'], dest_node: 'node-b', dest_dir: '/' })
    })
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-new'])
    await advance(1_000)
    expect(polls()).toBe(2)
  })

  it('restarts the wait after a refresh someone else asked for', async () => {
    await mount()
    await advance(10_000)
    hubJobs = [hubJob({ state: 'running' })]
    await act(async () => {
      await refreshServerJobs()
    })
    expect(polls()).toBe(2)
    expect(getServerJobs()).toHaveLength(1)
    await advance(1_000)
    expect(polls()).toBe(3)
  })

  it('pauses while the tab is hidden and polls once when it is visible again', async () => {
    hubJobs = [hubJob()]
    await mount()
    setVisibility('hidden')
    await advance(60_000)
    expect(polls()).toBe(1)
    await act(async () => {
      setVisibility('visible')
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(polls()).toBe(2)
    await advance(1_000)
    expect(polls()).toBe(3)
  })

  it('stops polling and forgets the jobs when it goes away', async () => {
    hubJobs = [hubJob()]
    await mount()
    cleanup()
    expect(getServerJobs()).toEqual([])
    const seen = polls()
    await advance(60_000)
    expect(polls()).toBe(seen)
  })

  it("asks before leaving the page only for this tab's own jobs", async () => {
    hubJobs = [hubJob({ state: 'running' })]
    await mount()
    expect(store.getSnapshot()).toHaveLength(1)
    expect(leave().defaultPrevented).toBe(false)
    const id = store.create({ kind: 'upload', title: 'Uploading a.txt', node: 'node-a', destDir: '/d', itemsTotal: 1 }, { cancel: vi.fn() })
    expect(leave().defaultPrevented).toBe(true)
    act(() => store.finish(id, 'done'))
    expect(leave().defaultPrevented).toBe(false)
  })
})
