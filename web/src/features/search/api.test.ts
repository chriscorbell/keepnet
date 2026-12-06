import { describe, expect, it } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { searchHref, searchParams } from './api'
import { buildQuery, hasFilters, isSearchable, NO_FILTERS, RESULT_LIMIT, searchKey } from './filters'

describe('searchParams', () => {
  it('repeats node and kind and leaves unset values out', () => {
    const params = searchParams({ q: '  q1 report ', node: ['node-a', 'node-b'], kind: ['image', 'folder'], limit: 50 })
    expect(params.get('q')).toBe('q1 report')
    expect(params.getAll('node')).toEqual(['node-a', 'node-b'])
    expect(params.getAll('kind')).toEqual(['image', 'folder'])
    expect(params.has('min_size')).toBe(false)
    expect(params.get('limit')).toBe('50')
  })

  it('encodes values and keeps zero-valued numbers', () => {
    const href = searchHref({ q: 'Café & co', min_size: 0, modified_after: 5 })
    expect(href).toBe('/api/v1/search?q=Caf%C3%A9+%26+co&min_size=0&modified_after=5')
  })

  it('omits an empty query', () => {
    expect(searchHref({ q: '   ' })).toBe('/api/v1/search')
  })
})

describe('buildQuery', () => {
  const now = new Date(2026, 5, 15, 14, 30).getTime()

  it('maps node and kind filters', () => {
    const q = buildQuery('x', { ...NO_FILTERS, nodes: ['node-b'], kinds: ['video', 'audio'] }, now)
    expect(q).toMatchObject({ q: 'x', node: ['node-b'], kind: ['video', 'audio'], limit: RESULT_LIMIT })
    expect(q.min_size).toBeUndefined()
  })

  it('maps size presets and a custom range in MB', () => {
    expect(buildQuery('', { ...NO_FILTERS, size: '10m' }, now).min_size).toBe(10 * 1024 ** 2)
    expect(buildQuery('', { ...NO_FILTERS, size: '100m' }, now).min_size).toBe(100 * 1024 ** 2)
    expect(buildQuery('', { ...NO_FILTERS, size: '1g' }, now).min_size).toBe(1024 ** 3)
    const custom = buildQuery('', { ...NO_FILTERS, size: 'custom', minMb: '1.5', maxMb: '20' }, now)
    expect(custom.min_size).toBe(1.5 * 1024 ** 2)
    expect(custom.max_size).toBe(20 * 1024 ** 2)
    const blank = buildQuery('', { ...NO_FILTERS, size: 'custom', minMb: '', maxMb: 'abc' }, now)
    expect(blank.min_size).toBeUndefined()
    expect(blank.max_size).toBeUndefined()
  })

  it('maps modified presets from the given time', () => {
    const day = 24 * 3600_000
    expect(buildQuery('', { ...NO_FILTERS, modified: '7d' }, now).modified_after).toBe(now - 7 * day)
    expect(buildQuery('', { ...NO_FILTERS, modified: '30d' }, now).modified_after).toBe(now - 30 * day)
    expect(buildQuery('', { ...NO_FILTERS, modified: '1y' }, now).modified_after).toBe(now - 365 * day)
    expect(buildQuery('', { ...NO_FILTERS, modified: 'today' }, now).modified_after).toBe(new Date(2026, 5, 15).getTime())
    expect(buildQuery('', NO_FILTERS, now).modified_after).toBeUndefined()
  })

  it('treats an empty query as searchable only with a filter', () => {
    expect(isSearchable(buildQuery('  ', NO_FILTERS, now))).toBe(false)
    expect(isSearchable(buildQuery('a', NO_FILTERS, now))).toBe(true)
    expect(isSearchable(buildQuery('', { ...NO_FILTERS, kinds: ['image'] }, now))).toBe(true)
    expect(isSearchable(buildQuery('', { ...NO_FILTERS, size: 'custom' }, now))).toBe(false)
    expect(hasFilters({ ...NO_FILTERS, modified: 'today' })).toBe(true)
    expect(hasFilters(NO_FILTERS)).toBe(false)
  })

  it('keys a search by trimmed text and filters', () => {
    expect(searchKey(' a ', NO_FILTERS)).toBe(searchKey('a', NO_FILTERS))
    expect(searchKey('a', NO_FILTERS)).not.toBe(searchKey('a', { ...NO_FILTERS, kinds: ['code'] }))
  })
})

describe('hidden files', () => {
  const now = 0

  it('sends exclude_hidden unless hidden files are shown or the query names a dotfile', () => {
    expect(buildQuery('notes', NO_FILTERS, now, false).exclude_hidden).toBe(true)
    expect(buildQuery('notes', NO_FILTERS, now, true).exclude_hidden).toBeUndefined()
    expect(buildQuery('.env', NO_FILTERS, now, false).exclude_hidden).toBeUndefined()
    expect(buildQuery('report .hidden', NO_FILTERS, now, false).exclude_hidden).toBeUndefined()
    expect(buildQuery('a.b', NO_FILTERS, now, false).exclude_hidden).toBe(true)
    expect(buildQuery('', { ...NO_FILTERS, kinds: ['image'] }, now, false).exclude_hidden).toBe(true)
  })

  it('reads the owner preference when none is passed', () => {
    resetPrefsForTest({ ...DEFAULT_PREFS, show_hidden: true })
    expect(buildQuery('notes', NO_FILTERS, now).exclude_hidden).toBeUndefined()
    resetPrefsForTest()
    expect(buildQuery('notes', NO_FILTERS, now).exclude_hidden).toBe(true)
  })

  it('puts exclude_hidden in the URL', () => {
    expect(searchParams({ q: 'x', exclude_hidden: true }).get('exclude_hidden')).toBe('true')
    expect(searchParams({ q: 'x' }).has('exclude_hidden')).toBe(false)
  })

  it('changes the search key with the preference, and not for a dotfile query', () => {
    expect(searchKey('notes', NO_FILTERS, false)).not.toBe(searchKey('notes', NO_FILTERS, true))
    expect(searchKey('.env', NO_FILTERS, false)).toBe(searchKey('.env', NO_FILTERS, true))
  })
})
