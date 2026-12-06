import { describe, expect, it } from 'vitest'
import { fileShortcut } from './shortcuts'

const k = (key: string, mods: Partial<Record<'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey', boolean>> = {}) => ({
  key,
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
})

describe('fileShortcut', () => {
  it('maps F2 and Delete', () => {
    expect(fileShortcut(k('F2'), false)).toBe('rename')
    expect(fileShortcut(k('Delete'), false)).toBe('trash')
    expect(fileShortcut(k('Delete', { shiftKey: true }), false)).toBeNull()
  })

  it('maps Cmd/Ctrl with C, X, V and Shift+N', () => {
    for (const mod of ['ctrlKey', 'metaKey'] as const) {
      expect(fileShortcut(k('c', { [mod]: true }), false)).toBe('copy')
      expect(fileShortcut(k('X', { [mod]: true }), false)).toBe('cut')
      expect(fileShortcut(k('v', { [mod]: true }), false)).toBe('paste')
      expect(fileShortcut(k('N', { [mod]: true, shiftKey: true }), false)).toBe('newFolder')
    }
  })

  it('maps Cmd/Ctrl+Enter to download, and leaves a plain or shifted Enter to the list', () => {
    expect(fileShortcut(k('Enter', { ctrlKey: true }), false)).toBe('download')
    expect(fileShortcut(k('Enter', { metaKey: true }), true)).toBe('download')
    expect(fileShortcut(k('Enter'), false)).toBeNull()
    expect(fileShortcut(k('Enter', { ctrlKey: true, shiftKey: true }), false)).toBeNull()
    expect(fileShortcut(k('Enter', { ctrlKey: true, altKey: true }), false)).toBeNull()
  })

  it('treats Cmd+Backspace as trash on macOS only', () => {
    expect(fileShortcut(k('Backspace', { metaKey: true }), true)).toBe('trash')
    expect(fileShortcut(k('Backspace', { metaKey: true }), false)).toBeNull()
    expect(fileShortcut(k('Backspace'), true)).toBeNull()
  })

  it('leaves everything else alone', () => {
    expect(fileShortcut(k('a', { ctrlKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c', { ctrlKey: true, shiftKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c', { ctrlKey: true, altKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c'), false)).toBeNull()
  })
})
