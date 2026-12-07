import { describe, expect, it } from 'vitest'
import type { LargestFile, LargestFilesResponse } from '../../proto/generated'
import { appendUnique, fetchLargestPage, largestUrl, MAX_EMPTY_HOPS, rowKey } from './largest'

const file = (node: string, path: string): LargestFile => ({
  node,
  online: true,
  entry: { name: path.split('/').pop() ?? '', path, kind: 'file', category: 'other', size: 1 },
})

describe('largestUrl', () => {
  it('has no query string without parameters', () => {
    expect(largestUrl({})).toBe('/api/v1/storage/largest')
  })
  it('sends only what is set', () => {
    expect(largestUrl({ node: 'node-a', limit: 50, cursor: 'abc', exclude_hidden: true })).toBe(
      '/api/v1/storage/largest?node=node-a&limit=50&cursor=abc&exclude_hidden=true',
    )
    expect(largestUrl({ limit: 50, exclude_hidden: false })).toBe('/api/v1/storage/largest?limit=50')
  })
  it('encodes values', () => {
    expect(largestUrl({ node: 'a b&c' })).toBe('/api/v1/storage/largest?node=a+b%26c')
  })
})

describe('appendUnique', () => {
  it('appends in order and skips files already listed', () => {
    const a = file('node-a', '/a')
    const b = file('node-a', '/b')
    const c = file('node-b', '/a')
    expect(appendUnique([a, b], [b, c]).map(rowKey)).toEqual([rowKey(a), rowKey(b), rowKey(c)])
  })
})

describe('fetchLargestPage', () => {
  const one = (path: string) => ({ node: 'node-a', online: true, entry: { path } }) as unknown as LargestFile
  it('follows cursors past pages the hub ended early with no rows', async () => {
    const pages: LargestFilesResponse[] = [
      { items: [], next_cursor: 'c1' },
      { items: [], next_cursor: 'c2' },
      { items: [one('/a')], next_cursor: 'c3' },
    ]
    const seen: (string | undefined)[] = []
    const res = await fetchLargestPage({ node: null, hideHidden: true }, undefined, async (f) => {
      seen.push(f.cursor)
      return pages.shift()!
    })
    expect(seen).toEqual([undefined, 'c1', 'c2'])
    expect(res.items).toHaveLength(1)
    expect(res.next_cursor).toBe('c3')
  })

  it('gives up after a bounded number of empty pages', async () => {
    let calls = 0
    const res = await fetchLargestPage({ node: null, hideHidden: true }, undefined, async () => {
      calls++
      return { items: [], next_cursor: 'again' }
    })
    expect(calls).toBe(MAX_EMPTY_HOPS + 1)
    expect(res.next_cursor).toBe('again')
  })
})
