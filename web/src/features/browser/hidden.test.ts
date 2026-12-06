import { describe, expect, it } from 'vitest'
import { isHidden, visibleEntries } from './hidden'
import { entry, folder } from './testData'

describe('isHidden', () => {
  it('is true for a hidden flag or a leading dot', () => {
    expect(isHidden(entry('.env'))).toBe(true)
    expect(isHidden(folder('.config'))).toBe(true)
    expect(isHidden(entry('a.txt', { hidden: true }))).toBe(true)
    expect(isHidden(entry('a.txt', { hidden: false }))).toBe(false)
    expect(isHidden(entry('a.txt'))).toBe(false)
    expect(isHidden(entry('notes.d.txt'))).toBe(false)
  })
})

describe('visibleEntries', () => {
  const all = [entry('a.txt'), entry('.hidden'), entry('b.txt', { hidden: true }), folder('docs')]
  it('drops hidden entries unless asked to show them', () => {
    expect(visibleEntries(all, false).map((e) => e.name)).toEqual(['a.txt', 'docs'])
    expect(visibleEntries(all, true)).toBe(all)
  })
})
