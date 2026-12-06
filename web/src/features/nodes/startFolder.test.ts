import { describe, expect, it } from 'vitest'
import { startPathOf } from './startFolder'

const node = { id: 'n1', start_path: null, home_path: null } as const

describe('startPathOf', () => {
  it('prefers the owner override, then start_path, then home, then /', () => {
    expect(startPathOf(node, { start_folders: {} })).toBe('/')
    expect(startPathOf({ ...node, home_path: '/home/u' }, { start_folders: {} })).toBe('/home/u')
    expect(startPathOf({ ...node, home_path: '/home/u', start_path: '/data' }, { start_folders: {} })).toBe('/data')
    expect(startPathOf({ ...node, home_path: '/home/u', start_path: '/data' }, { start_folders: { n1: '/srv' } })).toBe('/srv')
    expect(startPathOf(node, { start_folders: { other: '/srv' } })).toBe('/')
  })
})
