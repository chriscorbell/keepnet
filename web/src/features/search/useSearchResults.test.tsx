import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { NO_FILTERS, type Filters } from './filters'
import { hit, mockHub, response } from './testing'
import { DEBOUNCE_MS, useSearchResults } from './useSearchResults'

beforeEach(() => {
  vi.useFakeTimers()
  resetPrefsForTest()
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

type Props = { text: string; filters: Filters }
const setup = (initial: Props) =>
  renderHook(({ text, filters }: Props) => useSearchResults(text, filters), { initialProps: initial })

describe('useSearchResults', () => {
  it('stays idle with nothing to search for', async () => {
    const hub = mockHub()
    const { result } = setup({ text: '  ', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(500))
    expect(result.current.idle).toBe(true)
    expect(hub.searches).toHaveLength(0)
  })

  it('debounces typing into one request', async () => {
    const hub = mockHub()
    const { rerender } = setup({ text: '', filters: { ...NO_FILTERS, kinds: ['image'] } })
    await act(() => vi.advanceTimersByTimeAsync(0))
    hub.searches.length = 0 // the filter-only search on mount

    for (const text of ['q', 'q1', 'q1 x', 'q1 r']) {
      rerender({ text, filters: { ...NO_FILTERS, kinds: ['image'] } })
      await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS - 40))
    }
    expect(hub.searches).toHaveLength(0)
    await act(() => vi.advanceTimersByTimeAsync(60))
    expect(hub.searches).toHaveLength(1)
    expect(hub.searches[0]?.url.searchParams.get('q')).toBe('q1 r')
    expect(hub.searches[0]?.url.searchParams.getAll('kind')).toEqual(['image'])
  })

  it('aborts the older request and ignores its answer even when it arrives last', async () => {
    const hub = mockHub()
    const { result, rerender } = setup({ text: 'rep', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    expect(hub.searches).toHaveLength(1)
    const older = hub.searches[0]!

    rerender({ text: 'report', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    expect(hub.searches).toHaveLength(2)
    const newer = hub.searches[1]!
    expect(older.signal?.aborted).toBe(true)
    expect(newer.signal?.aborted).toBe(false)

    await act(async () => newer.resolve(response('report', [hit('node-a', 'report.txt')])))
    expect(result.current.response?.q).toBe('report')
    expect(result.current.loading).toBe(false)

    await act(async () => older.resolve(response('rep', [hit('node-a', 'rep-old.txt')])))
    expect(result.current.response?.q).toBe('report')
    expect(result.current.response?.hits[0]?.entry.name).toBe('report.txt')
  })

  it('keeps the previous results while the next search loads', async () => {
    const hub = mockHub()
    const { result, rerender } = setup({ text: 'a1', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[0]!.resolve(response('a1', [hit('node-a', 'a1.txt')])))
    expect(result.current.loading).toBe(false)

    rerender({ text: 'a12', filters: NO_FILTERS })
    expect(result.current.loading).toBe(true)
    expect(result.current.response?.q).toBe('a1')
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[1]!.resolve(response('a12', [])))
    expect(result.current.loading).toBe(false)
    expect(result.current.response?.q).toBe('a12')
  })

  it('searches filter changes at once and forgets results when cleared', async () => {
    const hub = mockHub()
    const { result, rerender } = setup({ text: 'x1', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[0]!.resolve(response('x1', [hit('node-a', 'x1.txt')])))

    rerender({ text: 'x1', filters: { ...NO_FILTERS, nodes: ['node-b'] } })
    await act(() => vi.advanceTimersByTimeAsync(0))
    expect(hub.searches).toHaveLength(2)
    expect(hub.searches[1]?.url.searchParams.getAll('node')).toEqual(['node-b'])

    rerender({ text: '', filters: NO_FILTERS })
    expect(result.current.idle).toBe(true)
    expect(result.current.response).toBeNull()
    // A late answer to the old search can't bring results back.
    await act(async () => hub.searches[1]!.resolve(response('x1', [hit('node-b', 'x1.txt')])))
    expect(result.current.response).toBeNull()
  })

  it('reports an error for the current search and recovers on the next', async () => {
    const hub = mockHub()
    const { result, rerender } = setup({ text: 'abc', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[0]!.reject(500, 'index is busy'))
    expect(result.current.error).toBe('index is busy')
    expect(result.current.loading).toBe(false)

    rerender({ text: 'abcd', filters: NO_FILTERS })
    expect(result.current.error).toBeNull()
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[1]!.resolve(response('abcd', [])))
    expect(result.current.error).toBeNull()
    expect(result.current.response?.q).toBe('abcd')
  })

  it('forgets an error when the text is cleared, so the same search later starts fresh', async () => {
    const hub = mockHub()
    const { result, rerender } = setup({ text: 'abc', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    await act(async () => hub.searches[0]!.reject(500, 'index is busy'))
    expect(result.current.error).toBe('index is busy')

    rerender({ text: '', filters: NO_FILTERS })
    rerender({ text: 'abc', filters: NO_FILTERS })
    expect(result.current.error).toBeNull()
    expect(result.current.loading).toBe(true)
  })

  it('leaves hidden entries out, and searches again when "Show hidden files" changes', async () => {
    const hub = mockHub()
    const { rerender } = setup({ text: 'notes', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    expect(hub.searches[0]?.url.searchParams.get('exclude_hidden')).toBe('true')
    await act(async () => hub.searches[0]!.resolve(response('notes', [hit('node-a', 'notes.txt')])))

    await act(async () => resetPrefsForTest({ ...DEFAULT_PREFS, show_hidden: true }))
    await act(() => vi.advanceTimersByTimeAsync(0))
    expect(hub.searches).toHaveLength(2)
    expect(hub.searches[1]?.url.searchParams.has('exclude_hidden')).toBe(false)
    await act(async () => hub.searches[1]!.resolve(response('notes', [])))

    // A dotfile query is explicit, so hidden entries stay in whatever the preference says.
    await act(async () => resetPrefsForTest())
    rerender({ text: '.env', filters: NO_FILTERS })
    await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 1))
    expect(hub.searches[hub.searches.length - 1]?.url.searchParams.has('exclude_hidden')).toBe(false)
  })
})
