import { describe, expect, it } from 'vitest'
import { newFileName, newFileSelection } from './newFile'

describe('newFileName', () => {
  it('starts with Untitled.txt', () => {
    expect(newFileName([])).toBe('Untitled.txt')
    expect(newFileName(['a.txt', 'Untitled.md'])).toBe('Untitled.txt')
  })

  it('numbers from 2 when the name is taken, ignoring case', () => {
    expect(newFileName(['Untitled.txt'])).toBe('Untitled 2.txt')
    expect(newFileName(['untitled.TXT', 'Untitled 2.txt'])).toBe('Untitled 3.txt')
    expect(newFileName(new Set(['Untitled.txt', 'Untitled 3.txt']))).toBe('Untitled 2.txt')
  })
})

describe('newFileSelection', () => {
  it('selects the stem and keeps the extension', () => {
    expect(newFileSelection('Untitled.txt')).toEqual([0, 8])
    expect(newFileSelection('Untitled 2.txt')).toEqual([0, 10])
    expect(newFileSelection('Makefile')).toEqual([0, 8])
    expect(newFileSelection('.env')).toEqual([0, 4])
  })
})
