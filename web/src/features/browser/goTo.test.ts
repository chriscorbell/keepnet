import { describe, expect, it } from 'vitest'
import { completionText, normalizeGoToPath, splitForCompletion, suggestFolders } from './goTo'
import { entry, folder } from './testData'

describe('normalizeGoToPath', () => {
  it('makes a canonical wire path', () => {
    expect(normalizeGoToPath('/home/alice')).toBe('/home/alice')
    expect(normalizeGoToPath('  home/alice/  ')).toBe('/home/alice')
    expect(normalizeGoToPath('//home///alice//docs/')).toBe('/home/alice/docs')
    expect(normalizeGoToPath('/home/./alice/../bob')).toBe('/home/bob')
    expect(normalizeGoToPath('/..')).toBe('/')
    expect(normalizeGoToPath('')).toBe('/')
    expect(normalizeGoToPath('/')).toBe('/')
  })

  it('takes Windows paths', () => {
    expect(normalizeGoToPath('C:\\Users\\alice')).toBe('/C:/Users/alice')
    expect(normalizeGoToPath('/C:/Users/alice/')).toBe('/C:/Users/alice')
    expect(normalizeGoToPath('c:\\users\\alice')).toBe('/C:/users/alice')
    expect(normalizeGoToPath('\\\\server\\share\\x')).toBe('/UNC/server/share/x')
    expect(normalizeGoToPath('/UNC/server/share/')).toBe('/UNC/server/share')
  })

  it('expands ~ to the home folder when the machine has one', () => {
    expect(normalizeGoToPath('~', '/home/alice')).toBe('/home/alice')
    expect(normalizeGoToPath('~/docs', '/home/alice')).toBe('/home/alice/docs')
    expect(normalizeGoToPath('~/docs', null)).toBe('/~/docs')
    expect(normalizeGoToPath('~bob', '/home/alice')).toBe('/~bob')
  })
})

describe('splitForCompletion', () => {
  it('splits at the last slash', () => {
    expect(splitForCompletion('/home/al')).toEqual({ parent: '/home', prefix: 'al' })
    expect(splitForCompletion('/home/alice/')).toEqual({ parent: '/home/alice', prefix: '' })
    expect(splitForCompletion('/ho')).toEqual({ parent: '/', prefix: 'ho' })
    expect(splitForCompletion('/')).toEqual({ parent: '/', prefix: '' })
    expect(splitForCompletion('ho')).toEqual({ parent: '/', prefix: 'ho' })
    expect(splitForCompletion('~/do', '/home/alice')).toEqual({ parent: '/home/alice', prefix: 'do' })
  })
})

describe('suggestFolders', () => {
  const list = [folder('docs'), folder('Downloads'), folder('.config'), entry('dock.txt'), folder('music'), folder('Docs 2')]
  it('lists matching folders in name order, never files', () => {
    expect(suggestFolders(list, 'do', false).map((e) => e.name)).toEqual(['docs', 'Docs 2', 'Downloads'])
    expect(suggestFolders(list, '', false).map((e) => e.name)).toEqual(['docs', 'Docs 2', 'Downloads', 'music'])
  })
  it('leaves hidden folders out unless they are shown or the prefix starts with a dot', () => {
    expect(suggestFolders(list, '', true).map((e) => e.name)).toContain('.config')
    expect(suggestFolders(list, '.', false).map((e) => e.name)).toEqual(['.config'])
    expect(suggestFolders(list, '', false).map((e) => e.name)).not.toContain('.config')
  })
})

describe('completionText', () => {
  it('ends with a slash', () => {
    expect(completionText({ path: '/home/alice/docs' })).toBe('/home/alice/docs/')
    expect(completionText({ path: '/' })).toBe('/')
  })
})
