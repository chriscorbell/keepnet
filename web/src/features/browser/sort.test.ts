import { describe, expect, it } from 'vitest'
import { sortEntries, toggleSort, type SortState } from './sort'
import { entry, folder } from './testData'

const names = (entries: { name: string }[]) => entries.map((e) => e.name)
const asc = (key: SortState['key']): SortState => ({ key, dir: 'asc' })
const desc = (key: SortState['key']): SortState => ({ key, dir: 'desc' })

describe('sortEntries', () => {
  const data = [
    entry('b.txt', { size: 10, mtime_ms: 300, category: 'document' }),
    folder('zeta', { mtime_ms: 100 }),
    entry('a.png', { size: 500, mtime_ms: 100, category: 'image' }),
    folder('Alpha', { mtime_ms: 200 }),
    entry('c.mp3', { size: 5, mtime_ms: 200, category: 'audio' }),
  ]

  it('puts folders first in both directions', () => {
    expect(names(sortEntries(data, asc('name')))).toEqual(['Alpha', 'zeta', 'a.png', 'b.txt', 'c.mp3'])
    expect(names(sortEntries(data, desc('name')))).toEqual(['zeta', 'Alpha', 'c.mp3', 'b.txt', 'a.png'])
  })

  it('sorts by size, keeping folders first and ordered by name', () => {
    expect(names(sortEntries(data, asc('size')))).toEqual(['Alpha', 'zeta', 'c.mp3', 'b.txt', 'a.png'])
    expect(names(sortEntries(data, desc('size')))).toEqual(['Alpha', 'zeta', 'a.png', 'b.txt', 'c.mp3'])
  })

  it('sorts by modified time', () => {
    expect(names(sortEntries(data, asc('mtime')))).toEqual(['zeta', 'Alpha', 'a.png', 'c.mp3', 'b.txt'])
    expect(names(sortEntries(data, desc('mtime')))).toEqual(['Alpha', 'zeta', 'b.txt', 'c.mp3', 'a.png'])
  })

  it('sorts by kind, then name', () => {
    expect(names(sortEntries(data, asc('kind')))).toEqual(['Alpha', 'zeta', 'c.mp3', 'b.txt', 'a.png'])
    expect(names(sortEntries(data, desc('kind')))).toEqual(['Alpha', 'zeta', 'a.png', 'b.txt', 'c.mp3'])
  })

  it('uses natural order for names and ignores case', () => {
    const files = ['file10.txt', 'File2.txt', 'file1.txt', 'file-000002.txt', 'file-000010.txt'].map((n) => entry(n))
    expect(names(sortEntries(files, asc('name')))).toEqual([
      'file-000002.txt',
      'file-000010.txt',
      'file1.txt',
      'File2.txt',
      'file10.txt',
    ])
  })

  it('treats a missing mtime as oldest and does not mutate the input', () => {
    const input = [entry('x', { mtime_ms: 5 }), entry('y')]
    const copy = [...input]
    expect(names(sortEntries(input, asc('mtime')))).toEqual(['y', 'x'])
    expect(input).toEqual(copy)
  })

  it('sorts non-folder kinds (links to nowhere) with the files', () => {
    const list = [entry('sock', { kind: 'other' }), folder('d'), entry('a')]
    expect(names(sortEntries(list, asc('name')))).toEqual(['d', 'a', 'sock'])
  })
})

describe('toggleSort', () => {
  it('flips the direction on the same column and resets on a new one', () => {
    expect(toggleSort(asc('name'), 'name')).toEqual(desc('name'))
    expect(toggleSort(desc('name'), 'name')).toEqual(asc('name'))
    expect(toggleSort(desc('name'), 'size')).toEqual(asc('size'))
  })
})
