import { describe, expect, it } from 'vitest'
import { newFolderName, stemRange, validateName } from './newFolder'

describe('newFolderName', () => {
  it('uses "New folder" when it is free', () => {
    expect(newFolderName([])).toBe('New folder')
    expect(newFolderName(['a', 'New folders'])).toBe('New folder')
  })

  it('picks the first free "New folder (n)"', () => {
    expect(newFolderName(['New folder'])).toBe('New folder (2)')
    expect(newFolderName(['New folder', 'New folder (2)'])).toBe('New folder (3)')
    // A gap is filled before the count goes on.
    expect(newFolderName(['New folder', 'New folder (3)'])).toBe('New folder (2)')
  })

  it('ignores case, like a case-insensitive volume would', () => {
    expect(newFolderName(['new FOLDER'])).toBe('New folder (2)')
  })
})

describe('stemRange', () => {
  it('selects before the last dot', () => {
    expect(stemRange('report.final.pdf', false)).toEqual([0, 12])
    expect(stemRange('b.txt', false)).toEqual([0, 1])
  })

  it('selects the whole name for folders, dotfiles and names without an extension', () => {
    expect(stemRange('v1.2', true)).toEqual([0, 4])
    expect(stemRange('.bashrc', false)).toEqual([0, 7])
    expect(stemRange('Makefile', false)).toEqual([0, 8])
  })
})

describe('validateName', () => {
  const siblings = ['a.txt', 'b.txt']
  it('accepts a fresh name and the unchanged one', () => {
    expect(validateName('c.txt', siblings, 'a.txt')).toBeNull()
    expect(validateName('a.txt', siblings, 'a.txt')).toBeNull()
  })
  it('refuses empty names, separators, dots and duplicates', () => {
    expect(validateName('  ', siblings, 'a.txt')).toMatch(/empty/)
    expect(validateName('x/y', siblings, 'a.txt')).toMatch(/can't contain/)
    expect(validateName('x\\y', siblings, 'a.txt')).toMatch(/can't contain/)
    expect(validateName('..', siblings, 'a.txt')).toMatch(/valid/)
    expect(validateName('b.txt', siblings, 'a.txt')).toMatch(/already exists/)
  })
})
