import { describe, expect, it } from 'vitest'
import { formatRelative, formatSize } from './format'
import { parentPath, pathPrefix, pathSegments, baseName, joinPath } from './paths'
import { validateNodeName } from '../features/admin/nodeName'

describe('formatSize', () => {
  it('formats binary units', () => {
    expect(formatSize(0)).toBe('0 B')
    expect(formatSize(1023)).toBe('1023 B')
    expect(formatSize(1024)).toBe('1 KB')
    expect(formatSize(1536)).toBe('1.5 KB')
    expect(formatSize(10 * 1024 * 1024)).toBe('10 MB')
    expect(formatSize(150 * 1024 * 1024)).toBe('150 MB')
    expect(formatSize(5 * 1024 ** 4)).toBe('5 TB')
  })
})

describe('formatRelative', () => {
  const now = 1_700_000_000_000
  it('reads naturally', () => {
    expect(formatRelative(null, now)).toBe('never')
    expect(formatRelative(now - 5_000, now)).toBe('just now')
    expect(formatRelative(now - 5 * 60_000, now)).toBe('5 min ago')
    expect(formatRelative(now - 3 * 3_600_000, now)).toBe('3 h ago')
    expect(formatRelative(now - 2 * 86_400_000, now)).toBe('2 d ago')
  })
})

describe('paths', () => {
  it('splits, joins and climbs wire paths', () => {
    expect(pathSegments('/C:/Users/me')).toEqual(['C:', 'Users', 'me'])
    expect(parentPath('/C:/Users/me')).toBe('/C:/Users')
    expect(parentPath('/C:')).toBe('/')
    expect(parentPath('/')).toBe('/')
    expect(baseName('/a/b.txt')).toBe('b.txt')
    expect(joinPath('/', 'a')).toBe('/a')
    expect(joinPath('/a', 'b')).toBe('/a/b')
    expect(pathPrefix('/a/b/c', 2)).toBe('/a/b')
  })
})

describe('validateNodeName', () => {
  it('follows the hub rules', () => {
    expect(validateNodeName('node-a')).toBeNull()
    expect(validateNodeName('a')).toBeNull()
    expect(validateNodeName('')).not.toBeNull()
    expect(validateNodeName('Node')).not.toBeNull()
    expect(validateNodeName('-a')).not.toBeNull()
    expect(validateNodeName('a-')).not.toBeNull()
    expect(validateNodeName('a_b')).not.toBeNull()
    expect(validateNodeName('a'.repeat(64))).not.toBeNull()
    expect(validateNodeName('a'.repeat(63))).toBeNull()
  })
})
