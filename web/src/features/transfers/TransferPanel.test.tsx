import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { formatEta, jobDetail, overallPercent } from './format'
import { TransferPanel } from './TransferPanel'
import { TransferProvider, useTransfers } from './TransferProvider'
import type { Job, JobInit, TransferStore } from './types'

afterEach(cleanup)

let store!: TransferStore
function Grab() {
  const current = useTransfers().store
  useEffect(() => {
    store = current
  }, [current])
  return null
}

function renderPanel() {
  render(
    <TransferProvider>
      <Grab />
      <TransferPanel />
    </TransferProvider>,
  )
}

const init = (over: Partial<JobInit> = {}): JobInit => ({
  kind: 'upload',
  title: 'Uploading 2 files to photos',
  node: 'node-a',
  destDir: '/srv/data/photos',
  bytesTotal: 40 * 1024 * 1024,
  itemsTotal: 2,
  ...over,
})

describe('TransferPanel', () => {
  it('renders nothing without jobs', () => {
    renderPanel()
    expect(screen.queryByRole('region', { name: 'Transfers' })).toBeNull()
  })

  it('opens when a job is added and shows progress, detail and the current item', () => {
    renderPanel()
    const cancel = vi.fn()
    act(() => {
      const id = store.create(init(), { cancel })
      store.update(id, { status: 'running', bytesDone: 10 * 1024 * 1024, currentItem: 'IMG_0001.jpg', itemsDone: 1 })
    })
    const region = screen.getByRole('region', { name: 'Transfers' })
    expect(within(region).getByText('Uploading 2 files to photos')).toBeTruthy()
    expect(within(region).getByRole('progressbar', { name: 'Uploading 2 files to photos' }).getAttribute('aria-valuenow')).toBe('25')
    expect(within(region).getByText(/10 MB of 40 MB/)).toBeTruthy()
    expect(within(region).getByText('IMG_0001.jpg')).toBeTruthy()
    fireEvent.click(within(region).getByRole('button', { name: 'Cancel Uploading 2 files to photos' }))
    expect(cancel).toHaveBeenCalledTimes(1)
    expect(store.getSnapshot()[0]?.status).toBe('cancelled')
    expect(screen.getByRole('status').textContent).toBe('Cancelled: Uploading 2 files to photos')
  })

  it('collapses to a pill, and a new job opens it again', () => {
    renderPanel()
    act(() => {
      const id = store.create(init(), { cancel: vi.fn() })
      store.update(id, { status: 'running', bytesDone: 18 * 1024 * 1024 })
    })
    fireEvent.click(screen.getByRole('button', { name: 'Collapse transfers' }))
    const pill = screen.getByRole('button', { name: /1 transfer · 45%/ })
    expect(screen.queryByTestId('transfer-job')).toBeNull()
    fireEvent.click(pill)
    expect(screen.getAllByTestId('transfer-job')).toHaveLength(1)
    fireEvent.click(screen.getByRole('button', { name: 'Collapse transfers' }))
    act(() => {
      store.create(init({ title: 'Second' }), { cancel: vi.fn() })
    })
    expect(screen.getAllByTestId('transfer-job')).toHaveLength(2)
  })

  it('shows errors in words, retries, dismisses and clears finished jobs', () => {
    renderPanel()
    const retry = vi.fn()
    act(() => {
      const a = store.create(init({ title: 'Failing' }), { cancel: vi.fn(), retry })
      store.update(a, { status: 'running', itemsFailed: 1 })
      store.finish(a, 'failed', 'The disk is full.')
      const b = store.create(init({ title: 'Finished' }), { cancel: vi.fn() })
      store.finish(b, 'done')
    })
    expect(screen.getByText('The disk is full.')).toBeTruthy()
    expect(screen.getByRole('status').textContent).toContain('Finished: Finished')
    fireEvent.click(screen.getByRole('button', { name: 'Retry Failing' }))
    expect(retry).toHaveBeenCalledTimes(1)
    act(() => store.finish(store.getSnapshot().find((j) => j.title === 'Failing')!.id, 'failed', 'again'))
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss Failing' }))
    expect(screen.queryByText('Failing')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Clear finished' }))
    expect(screen.queryByRole('region', { name: 'Transfers' })).toBeNull()
  })

  it('uses items when there is no byte total', () => {
    renderPanel()
    act(() => {
      const id = store.create(init({ kind: 'copy', title: 'Copying 4 items', bytesTotal: null, itemsTotal: 4 }), { cancel: vi.fn() })
      store.update(id, { status: 'running', itemsDone: 1 })
    })
    expect(screen.getByText('1 of 4 items')).toBeTruthy()
    expect(screen.getByRole('progressbar').getAttribute('aria-valuenow')).toBe('25')
  })
})

describe('format', () => {
  it('words the time left', () => {
    expect(formatEta(8)).toBe('8 s left')
    expect(formatEta(125)).toBe('2 min left')
    expect(formatEta(4000)).toBe('1 h 7 min left')
  })

  it('writes the detail line', () => {
    const job = { status: 'running', bytesDone: 12.3 * 1024 * 1024, bytesTotal: 40 * 1024 * 1024, speedBps: 5.2 * 1024 * 1024, etaSeconds: 8, itemsTotal: 1, itemsDone: 0, itemsFailed: 0, itemsSkipped: 0 } as Job
    expect(jobDetail(job)).toBe('12.3 MB of 40 MB · 5.2 MB/s · 8 s left')
    expect(jobDetail({ ...job, status: 'waiting' })).toBe('Waiting for your answer…')
  })

  it('averages the progress of active jobs for the pill', () => {
    const j = (done: number, total: number) => ({ status: 'running', bytesDone: done, bytesTotal: total, itemsDone: 0, itemsTotal: 1 }) as Job
    expect(overallPercent([j(50, 100), j(0, 100)])).toBe(25)
    expect(overallPercent([])).toBeNull()
  })
})
