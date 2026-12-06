import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { TransferJob } from '../../proto/generated'
import { TransferPanel } from './TransferPanel'
import { TransferProvider, useTransfers } from './TransferProvider'
import * as server from './server'
import { hubItem, hubJob } from './testData'
import type { TransferStore } from './types'

vi.mock('./server', () => ({
  getServerJobs: vi.fn(() => []),
  subscribeServerJobs: vi.fn(() => () => undefined),
  pollFailures: vi.fn(() => 0),
  refreshServerJobs: vi.fn(() => Promise.resolve()),
  resetServerJobs: vi.fn(),
  cancelTransfer: vi.fn(() => Promise.resolve()),
  pauseTransfer: vi.fn(() => Promise.resolve()),
  resumeTransfer: vi.fn(() => Promise.resolve()),
  retryTransfer: vi.fn(() => Promise.resolve()),
  deleteTransfer: vi.fn(() => Promise.resolve()),
  clearTransfers: vi.fn(() => Promise.resolve()),
}))
const mocked = vi.mocked(server)

let store!: TransferStore
function Grab() {
  const current = useTransfers().store
  useEffect(() => {
    store = current
  }, [current])
  return null
}

function show(...jobs: TransferJob[]) {
  render(
    <TransferProvider>
      <Grab />
      <TransferPanel />
    </TransferProvider>,
  )
  act(() => store.syncServerJobs(jobs))
  // Only finished jobs from the hub's history: the panel starts collapsed.
  const pill = document.querySelector<HTMLButtonElement>('.transfers-pill')
  if (pill) fireEvent.click(pill)
  return screen.getByRole('region', { name: 'Transfers' })
}

beforeEach(() => vi.clearAllMocks())
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe('TransferPanel with hub jobs', () => {
  it('starts collapsed when the hub lists only finished jobs, and opens for a new one', () => {
    render(
      <TransferProvider>
        <Grab />
        <TransferPanel />
      </TransferProvider>,
    )
    act(() => store.syncServerJobs([hubJob({ state: 'done', files_done: 1, finished_at_ms: 1 })]))
    expect(document.querySelector('.transfers-pill')).not.toBeNull()
    expect(screen.getByRole('status').textContent).toBe('')
    act(() => store.syncServerJobs([hubJob({ id: 'j2', state: 'running' }), hubJob({ state: 'done', files_done: 1, finished_at_ms: 1 })]))
    expect(document.querySelector('.transfers-pill')).toBeNull()
  })

  it('shows progress, speed and time left for a running copy, with a pause button', () => {
    let now = 0
    vi.spyOn(Date, 'now').mockImplementation(() => now)
    const region = show(hubJob({ bytes_total: 40 * 1024 * 1024, bytes_done: 0, phase: 'copying', current: '/srv/data/IMG_1.jpg' }))
    now += 1000
    act(() => store.syncServerJobs([hubJob({ bytes_total: 40 * 1024 * 1024, bytes_done: 10 * 1024 * 1024, phase: 'copying', current: '/srv/data/IMG_1.jpg', updated_at_ms: 2 })]))
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-job-status')).toBe('running')
    expect(row.getAttribute('data-verification')).toBeNull()
    expect(within(row).getByText('Copying “a.txt” to node-b')).toBeTruthy()
    expect(within(row).getByRole('progressbar').getAttribute('aria-valuenow')).toBe('25')
    expect(within(row).getByText(/10 MB of 40 MB · 10 MB\/s · 3 s left/)).toBeTruthy()
    expect(within(row).getByText('IMG_1.jpg')).toBeTruthy()
    fireEvent.click(within(row).getByRole('button', { name: 'Pause Copying “a.txt” to node-b' }))
    expect(mocked.pauseTransfer).toHaveBeenCalledWith('j1')
    expect(within(row).queryByRole('button', { name: /^Resume/ })).toBeNull()
  })

  it('shows a paused job with a resume button', () => {
    const region = show(hubJob({ state: 'paused', bytes_done: 250 }))
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-job-status')).toBe('paused')
    expect(within(row).getByText('Paused · 250 B of 1000 B')).toBeTruthy()
    expect(within(row).queryByRole('button', { name: /^Pause/ })).toBeNull()
    fireEvent.click(within(row).getByRole('button', { name: 'Resume Copying “a.txt” to node-b' }))
    expect(mocked.resumeTransfer).toHaveBeenCalledWith('j1')
    // A paused job can still be cancelled.
    fireEvent.click(within(row).getByRole('button', { name: 'Cancel Copying “a.txt” to node-b' }))
    expect(mocked.cancelTransfer).toHaveBeenCalledWith('j1')
  })

  it('says which node a job waits for', () => {
    const region = show(hubJob({ state: 'waiting_node', waiting_for: 'node-b' }))
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-job-status')).toBe('waiting_node')
    expect(within(row).getByText('Waiting for node-b to come back online')).toBeTruthy()
    expect(within(row).getByRole('button', { name: /^Pause/ })).toBeTruthy()
  })

  it('says it is waiting for an answer when conflicts are left', () => {
    const region = show(hubJob({ state: 'needs_answer' }))
    expect(within(region).getByTestId('transfer-job').getAttribute('data-job-status')).toBe('waiting')
    expect(within(region).getByText('Waiting for your answer…')).toBeTruthy()
  })

  it('shows what verification is doing', () => {
    const region = show(hubJob({ phase: 'checking' }))
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-verification')).toBe('checking')
    expect(within(row).getByText('Checking what was already copied…')).toBeTruthy()
    act(() => store.syncServerJobs([hubJob({ phase: 'verifying', updated_at_ms: 2 })]))
    expect(row.getAttribute('data-verification')).toBe('verifying')
    expect(within(row).getByText('Verifying…')).toBeTruthy()
  })

  it('marks a finished copy as verified, with its notes, and lets you dismiss it', () => {
    const region = show(
      hubJob({
        kind: 'move',
        state: 'done',
        files_done: 1,
        finished_at_ms: 5,
        items: [hubItem({ status: 'done', source_kept: { code: 'cannot_trash', message: 'x' }, left_out: 1 })],
      }),
    )
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-verification')).toBe('verified')
    expect(within(row).getByText('Verified')).toBeTruthy()
    expect(within(row).getByText('Kept “a.txt” on node-a: it has no trash on its drive.')).toBeTruthy()
    expect(within(row).getByText("1 link or special file wasn't copied.")).toBeTruthy()
    fireEvent.click(within(row).getByRole('button', { name: 'Dismiss Moving “a.txt” to node-b' }))
    expect(mocked.deleteTransfer).toHaveBeenCalledWith('j1')
    expect(screen.queryByRole('region', { name: 'Transfers' })).toBeNull()
  })

  it('shows a hash mismatch as an error with a retry button', () => {
    const message = 'node-b received a different copy of a.txt than node-a sent; the bad copy was discarded.'
    const region = show(hubJob({ state: 'failed', items: [hubItem({ status: 'failed', error: { code: 'hash_mismatch', message } })] }))
    const row = within(region).getByTestId('transfer-job')
    expect(row.getAttribute('data-verification')).toBe('mismatch')
    const label = within(row).getByText('Hash mismatch')
    expect(label.closest('.transfer-verify')?.classList.contains('is-mismatch')).toBe(true)
    expect(within(row).getByText(message)).toBeTruthy()
    fireEvent.click(within(row).getByRole('button', { name: 'Retry Copying “a.txt” to node-b' }))
    expect(mocked.retryTransfer).toHaveBeenCalledWith('j1')
  })

  it('clears finished hub jobs through the hub', () => {
    const region = show(hubJob({ state: 'cancelled' }))
    fireEvent.click(within(region).getByRole('button', { name: 'Clear finished' }))
    expect(mocked.clearTransfers).toHaveBeenCalledTimes(1)
  })
})
