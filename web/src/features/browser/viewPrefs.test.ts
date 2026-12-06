import { beforeEach, describe, expect, it } from 'vitest'
import { DEFAULT_PREFS, getPrefs, resetPrefsForTest, setFolderView } from '../../app/prefs'
import { automaticView, resolveView, saveSort, sortOf } from './viewPrefs'
import { entry, folder } from './testData'

beforeEach(() => {
  window.localStorage.clear()
  resetPrefsForTest()
})

const media = (n: number) => Array.from({ length: n }, (_, i) => entry(`p${i}.jpg`, { category: 'image' }))
const other = (n: number) => Array.from({ length: n }, (_, i) => entry(`t${i}.txt`, { category: 'document' }))

describe('automaticView', () => {
  it('is a list for fewer than four entries, however pictorial', () => {
    expect(automaticView(media(3))).toBe('list')
    expect(automaticView([])).toBe('list')
  })

  it('is a grid at four entries when at least 60% are images or videos', () => {
    expect(automaticView([...media(3), ...other(1)])).toBe('grid')
    expect(automaticView([...media(2), ...other(2)])).toBe('list')
    // Exactly 60%: 3 of 5.
    expect(automaticView([...media(3), ...other(2)])).toBe('grid')
    expect(automaticView([...media(5), ...other(4)])).toBe('list') // 55.6%
  })

  it('counts videos and folders (folders are entries that are not media)', () => {
    const videos = [entry('a.mp4', { category: 'video' }), entry('b.mp4', { category: 'video' }), entry('c.mp4', { category: 'video' })]
    expect(automaticView([...videos, folder('x')])).toBe('grid')
    expect(automaticView([...videos, folder('x'), folder('y')])).toBe('grid')
    expect(automaticView([...videos, folder('x'), folder('y'), folder('z')])).toBe('list')
  })

  it('ignores hidden entries', () => {
    expect(automaticView([...media(3), entry('.DS_Store'), entry('.thumbs', { hidden: true })])).toBe('list')
    expect(automaticView([...media(4), entry('.DS_Store')])).toBe('grid')
  })
})

describe('resolveView', () => {
  it('prefers the folder view, then the default view, then the automatic one', () => {
    expect(resolveView(DEFAULT_PREFS, 'n1', '/a', 'grid')).toBe('grid')
    expect(resolveView({ ...DEFAULT_PREFS, default_view: 'list' }, 'n1', '/a', 'grid')).toBe('list')
    setFolderView('n1', '/a', 'grid')
    expect(resolveView({ ...getPrefs(), default_view: 'list' }, 'n1', '/a', 'list')).toBe('grid')
    expect(resolveView({ ...getPrefs(), default_view: 'list' }, 'n1', '/b', 'grid')).toBe('list')
    expect(resolveView(getPrefs(), 'n2', '/a', 'list')).toBe('list')
  })
})

describe('sort', () => {
  it('is name ascending until the owner picks another, and saves into the preferences', () => {
    expect(sortOf(getPrefs())).toEqual({ key: 'name', dir: 'asc' })
    saveSort({ key: 'size', dir: 'desc' })
    expect(getPrefs().sort).toEqual({ key: 'size', dir: 'desc' })
    expect(sortOf(getPrefs())).toEqual({ key: 'size', dir: 'desc' })
    saveSort({ key: 'name', dir: 'asc' })
    expect(getPrefs().sort).toBeNull()
  })
})
