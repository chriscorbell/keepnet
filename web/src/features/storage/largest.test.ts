import { describe, expect, it } from 'vitest'
import type { LargestFile } from '../../proto/generated'
import { appendUnique, largestUrl, rowKey } from './largest'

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
