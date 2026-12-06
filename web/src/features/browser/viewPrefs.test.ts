import { beforeEach, describe, expect, it } from 'vitest'
import { getViewMode, loadSort, saveSort, setViewMode, viewKey } from './viewPrefs'

beforeEach(() => window.localStorage.clear())

describe('view mode', () => {
  it('defaults to list and remembers each folder separately', () => {
    expect(getViewMode('node-a', '/docs')).toBe('list')
    setViewMode('node-a', '/docs', 'grid')
    expect(getViewMode('node-a', '/docs')).toBe('grid')
    expect(getViewMode('node-a', '/media')).toBe('list')
    expect(getViewMode('node-b', '/docs')).toBe('list')
    expect(window.localStorage.getItem('keepnet:view:node-a:/docs')).toBe('grid')
    expect(viewKey('node-a', '/docs')).toBe('keepnet:view:node-a:/docs')
  })
})

describe('sort', () => {
  it('persists globally and ignores junk', () => {
    expect(loadSort()).toEqual({ key: 'name', dir: 'asc' })
    saveSort({ key: 'size', dir: 'desc' })
    expect(loadSort()).toEqual({ key: 'size', dir: 'desc' })
    window.localStorage.setItem('keepnet:sort', '{"key":"bogus","dir":"asc"}')
    expect(loadSort()).toEqual({ key: 'name', dir: 'asc' })
    window.localStorage.setItem('keepnet:sort', 'not json')
    expect(loadSort()).toEqual({ key: 'name', dir: 'asc' })
  })
})
