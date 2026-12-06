import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useEffect } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { entry } from '../browser/testData'
import type { ConflictChoice, ConflictInfo, ConflictResolver } from './conflictTypes'
import { FileOpsProvider, useConflictResolver, useNotices } from './FileOpsProvider'

afterEach(cleanup)

const info = (name: string): ConflictInfo => ({
  operation: 'copy',
  node: 'node-a',
  destDir: '/srv/data',
  name,
  existing: entry(name, {}, '/srv/data'),
  incoming: { name, kind: 'file' },
  remaining: 0,
})

let resolver!: ConflictResolver
function Grab() {
  const current = useConflictResolver()
  useEffect(() => {
    resolver = current
  }, [current])
  return null
}

function mount() {
  render(
    <FileOpsProvider>
      <Grab />
    </FileOpsProvider>,
  )
}

describe('FileOpsProvider conflict questions', () => {
  it('takes a question off the screen when its job is cancelled, and answers cancel', async () => {
    mount()
    const ac = new AbortController()
    let answer: ConflictChoice | null = null
    act(() => void resolver(info('a.txt'), ac.signal).then((c) => (answer = c)))
    expect(await screen.findByRole('dialog', { name: '“a.txt” already exists in data' })).toBeTruthy()
    act(() => ac.abort())
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(answer).toEqual({ mode: 'cancel' })
  })

  it('drops a waiting question without disturbing the one on screen', async () => {
    mount()
    const ac = new AbortController()
    let first: ConflictChoice | null = null
    let second: ConflictChoice | null = null
    act(() => {
      void resolver(info('a.txt')).then((c) => (first = c))
      void resolver(info('b.txt'), ac.signal).then((c) => (second = c))
    })
    await screen.findByRole('dialog', { name: '“a.txt” already exists in data' })
    act(() => ac.abort())
    await waitFor(() => expect(second).toEqual({ mode: 'cancel' }))
    expect(first).toBeNull()
    expect(screen.getByRole('dialog', { name: '“a.txt” already exists in data' })).toBeTruthy()
  })

  it('answers cancel right away for a job that is already cancelled', async () => {
    mount()
    const ac = new AbortController()
    ac.abort()
    await expect(resolver(info('a.txt'), ac.signal)).resolves.toEqual({ mode: 'cancel' })
    expect(screen.queryByRole('dialog')).toBeNull()
  })
})

describe('notices with an action', () => {
  let notices!: ReturnType<typeof useNotices>
  function GrabNotices() {
    const current = useNotices()
    useEffect(() => {
      notices = current
    }, [current])
    return null
  }
  const mountNotices = () =>
    render(
      <FileOpsProvider>
        <GrabNotices />
      </FileOpsProvider>,
    )
  const timed = async (body: () => Promise<void>) => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      await body()
    } finally {
      vi.useRealTimers()
    }
  }

  it('keeps working for plain callers', () => {
    mountNotices()
    act(() => {
      notices.info('Plain')
      notices.error('Broken')
    })
    // The stack is the live region; info notices are announced through it, errors are alerts.
    expect(screen.getByRole('status').contains(screen.getByText('Plain'))).toBe(true)
    expect(screen.getByRole('alert').textContent).toBe('Broken')
    expect(screen.queryByRole('button', { name: 'Undo' })).toBeNull()
  })

  it('shows a status with a focusable Undo button and a dismiss button', () => {
    mountNotices()
    act(() => notices.info('Moved “a” to the trash', { action: { label: 'Undo', run: () => undefined } }))
    const status = screen.getByRole('status')
    const undo = screen.getByRole('button', { name: 'Undo' })
    expect(status.contains(undo)).toBe(true)
    expect(status.contains(screen.getByRole('button', { name: 'Dismiss' }))).toBe(true)
    undo.focus()
    expect(document.activeElement).toBe(undo)
  })

  it('stays for 8 seconds, then goes away', async () => {
    await timed(async () => {
      mountNotices()
      act(() => notices.info('Done', { action: { label: 'Undo', run: () => undefined } }))
      await act(() => vi.advanceTimersByTimeAsync(7900))
      expect(screen.getByRole('button', { name: 'Undo' })).toBeTruthy()
      await act(() => vi.advanceTimersByTimeAsync(200))
      expect(screen.queryByRole('button', { name: 'Undo' })).toBeNull()
    })
  })

  it('honors durationMs', async () => {
    await timed(async () => {
      mountNotices()
      act(() => notices.info('Done', { durationMs: 1000 }))
      await act(() => vi.advanceTimersByTimeAsync(1100))
      expect(screen.queryByText('Done')).toBeNull()
    })
  })

  it('pauses the timer while hovered and goes on with the time that was left', async () => {
    await timed(async () => {
      mountNotices()
      act(() => notices.info('Done', { action: { label: 'Undo', run: () => undefined } }))
      await act(() => vi.advanceTimersByTimeAsync(6000))
      const status = screen.getByText('Done').closest('.notice')!
      fireEvent.pointerEnter(status)
      await act(() => vi.advanceTimersByTimeAsync(20_000))
      expect(screen.getByRole('button', { name: 'Undo' })).toBeTruthy()
      fireEvent.pointerLeave(status)
      await act(() => vi.advanceTimersByTimeAsync(1500))
      expect(screen.getByRole('button', { name: 'Undo' })).toBeTruthy()
      await act(() => vi.advanceTimersByTimeAsync(700))
      expect(screen.queryByRole('button', { name: 'Undo' })).toBeNull()
    })
  })

  it('pauses the timer while a button inside has the focus', async () => {
    await timed(async () => {
      mountNotices()
      act(() => notices.info('Done', { action: { label: 'Undo', run: () => undefined } }))
      const undo = screen.getByRole('button', { name: 'Undo' })
      await act(async () => undo.focus())
      await act(() => vi.advanceTimersByTimeAsync(30_000))
      expect(screen.getByRole('button', { name: 'Undo' })).toBeTruthy()
      // Moving the focus between the two buttons of the notice doesn't count as leaving it.
      await act(async () => screen.getByRole('button', { name: 'Dismiss' }).focus())
      await act(() => vi.advanceTimersByTimeAsync(30_000))
      expect(screen.getByRole('button', { name: 'Undo' })).toBeTruthy()
      await act(async () => (document.activeElement as HTMLElement).blur())
      await act(() => vi.advanceTimersByTimeAsync(8100))
      expect(screen.queryByRole('button', { name: 'Undo' })).toBeNull()
    })
  })

  it('runs the action once however often Undo is pressed, disables the button meanwhile and removes the notice', async () => {
    mountNotices()
    let finish!: () => void
    const run = vi.fn(() => new Promise<void>((resolve) => (finish = resolve)))
    act(() => notices.info('Done', { action: { label: 'Undo', run } }))
    const undo = screen.getByRole('button', { name: 'Undo' })
    await act(async () => {
      undo.click()
      undo.click()
      undo.click()
    })
    expect(run).toHaveBeenCalledTimes(1)
    expect((undo as HTMLButtonElement).disabled).toBe(true)
    expect(screen.getByText('Done')).toBeTruthy()
    await act(async () => finish())
    expect(screen.queryByText('Done')).toBeNull()
    expect(run).toHaveBeenCalledTimes(1)
  })

  it('does not time out while the action runs', async () => {
    await timed(async () => {
      mountNotices()
      let finish!: () => void
      act(() => notices.info('Done', { action: { label: 'Undo', run: () => new Promise<void>((r) => (finish = r)) } }))
      await act(async () => screen.getByRole('button', { name: 'Undo' }).click())
      await act(() => vi.advanceTimersByTimeAsync(30_000))
      expect(screen.getByText('Done')).toBeTruthy()
      await act(async () => finish())
      expect(screen.queryByText('Done')).toBeNull()
    })
  })

  it('gives focus back to where the keyboard came from after Undo', async () => {
    render(
      <FileOpsProvider>
        <GrabNotices />
        <button type="button">Before</button>
      </FileOpsProvider>,
    )
    act(() => notices.info('Done', { action: { label: 'Undo', run: () => undefined } }))
    const before = screen.getByRole('button', { name: 'Before' })
    before.focus()
    await userEvent.setup().tab()
    // The stack comes after the button in the page, so Tab lands on Undo.
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Undo' }))
    await userEvent.setup().keyboard('{Enter}')
    await waitFor(() => expect(document.activeElement).toBe(before))
  })

  it('removes the notice even when the action throws', async () => {
    mountNotices()
    act(() =>
      notices.info('Done', {
        action: {
          label: 'Undo',
          run: async () => {
            throw new Error('boom')
          },
        },
      }),
    )
    // The caller's action reports its own errors; a stray throw must not leave the notice stuck.
    const log = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    await act(async () => screen.getByRole('button', { name: 'Undo' }).click())
    log.mockRestore()
    expect(screen.queryByText('Done')).toBeNull()
  })

  it('shows one undo notice at a time: a new one replaces the old, other notices stay', () => {
    mountNotices()
    const first = vi.fn()
    const second = vi.fn()
    act(() => {
      notices.error('Something failed')
      notices.info('First', { action: { label: 'Undo', run: first } })
      notices.info('Plain')
      notices.info('Second', { action: { label: 'Undo', run: second } })
    })
    expect(screen.queryByText('First')).toBeNull()
    expect(screen.getByText('Second')).toBeTruthy()
    expect(screen.getByText('Plain')).toBeTruthy()
    expect(screen.getByRole('alert').textContent).toBe('Something failed')
    expect(screen.getAllByRole('button', { name: 'Undo' })).toHaveLength(1)
    act(() => screen.getByRole('button', { name: 'Undo' }).click())
    expect(first).not.toHaveBeenCalled()
    expect(second).toHaveBeenCalledTimes(1)
  })
})
