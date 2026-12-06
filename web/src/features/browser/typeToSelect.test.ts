import { describe, expect, it } from 'vitest'
import { isTypeKey, isTyping, startsWithBase, typeAhead, TYPE_WINDOW_MS, type TypeState } from './typeToSelect'

const names = ['Apple', 'avocado', 'Banana', 'berry', 'Café', 'cherry', 'docs']

describe('startsWithBase', () => {
  it('ignores case and accents', () => {
    expect(startsWithBase('Café', 'cafe')).toBe(true)
    expect(startsWithBase('Apple', 'ap')).toBe(true)
    expect(startsWithBase('Apple', 'b')).toBe(false)
    expect(startsWithBase('A', 'ab')).toBe(false)
  })
})

describe('typeAhead', () => {
  it('jumps to the first name that starts with the letter', () => {
    expect(typeAhead(null, 'b', 0, names, -1)).toEqual({ state: { prefix: 'b', at: 0 }, index: 2 })
    expect(typeAhead(null, 'D', 0, names, 0).index).toBe(6)
  })

  it('builds a prefix from keys typed within a second', () => {
    let state: TypeState | null = null
    let r = typeAhead(state, 'b', 0, names, -1)
    state = r.state
    r = typeAhead(state, 'e', 400, names, r.index ?? -1)
    expect(r.state.prefix).toBe('be')
    expect(r.index).toBe(3)
    state = r.state
    r = typeAhead(state, 'x', 800, names, 3)
    expect(r.state.prefix).toBe('bex')
    expect(r.index).toBeNull()
  })

  it('starts over after a pause', () => {
    const r = typeAhead({ prefix: 'b', at: 0 }, 'c', TYPE_WINDOW_MS + 1, names, 2)
    expect(r.state.prefix).toBe('c')
    expect(r.index).toBe(4)
  })

  it('steps through the matches when one letter is repeated', () => {
    let at = 0
    let cursor = -1
    let state: TypeState | null = null
    const seen: number[] = []
    for (let i = 0; i < 4; i++) {
      const r = typeAhead(state, 'a', (at += 200), names, cursor)
      state = r.state
      cursor = r.index ?? cursor
      seen.push(cursor)
    }
    // "a" finds Apple; "aa" and "aaa" step to avocado and back to Apple.
    expect(seen).toEqual([0, 1, 0, 1])
  })

  it('stays put when nothing matches', () => {
    expect(typeAhead(null, 'z', 0, names, 2).index).toBeNull()
    expect(typeAhead(null, 'z', 0, [], -1).index).toBeNull()
  })

  it('finds names with a typed prefix of several letters, repeated letters included', () => {
    expect(typeAhead({ prefix: 'a', at: 0 }, 'v', 100, names, 0).index).toBe(1)
    expect(typeAhead({ prefix: 'c', at: 0 }, 'a', 100, ['cat', 'caa', 'cab'], 0).index).toBe(0)
    expect(typeAhead({ prefix: 'a', at: 0 }, 'a', 100, ['alpha', 'aardvark'], 0).index).toBe(1)
  })
})

describe('isTypeKey', () => {
  const key = (k: string, extra: Partial<{ ctrlKey: boolean; metaKey: boolean; altKey: boolean }> = {}) => ({ key: k, ctrlKey: false, metaKey: false, altKey: false, ...extra })
  it('takes printable characters without Ctrl, Meta or Alt', () => {
    expect(isTypeKey(key('a'), null, 0)).toBe(true)
    expect(isTypeKey(key('A'), null, 0)).toBe(true)
    expect(isTypeKey(key('é'), null, 0)).toBe(true)
    expect(isTypeKey(key('a', { ctrlKey: true }), null, 0)).toBe(false)
    expect(isTypeKey(key('a', { metaKey: true }), null, 0)).toBe(false)
    expect(isTypeKey(key('a', { altKey: true }), null, 0)).toBe(false)
    expect(isTypeKey(key('Enter'), null, 0)).toBe(false)
    expect(isTypeKey(key('ArrowDown'), null, 0)).toBe(false)
  })
  it('lets Space type only in the middle of a word', () => {
    expect(isTypeKey(key(' '), null, 0)).toBe(false)
    expect(isTypeKey(key(' '), { prefix: 'my', at: 0 }, 500)).toBe(true)
    expect(isTypeKey(key(' '), { prefix: 'my', at: 0 }, 5000)).toBe(false)
    expect(isTyping({ prefix: 'my', at: 0 }, 1000)).toBe(true)
  })
})
