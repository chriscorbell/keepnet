import { describe, expect, it } from 'vitest'
import { clickMode, emptySelection, nextIndex, reduceSelection, type SelectionAction, type SelectionState } from './selection'

const order = ['a', 'b', 'c', 'd', 'e']
const run = (actions: SelectionAction[], start: SelectionState = emptySelection) =>
  actions.reduce((s, a) => reduceSelection(s, a, order), start)
const picked = (s: SelectionState) => [...s.selected].sort()

describe('reduceSelection', () => {
  it('click replaces the selection', () => {
    const s = run([
      { type: 'click', path: 'b', mode: 'replace' },
      { type: 'click', path: 'd', mode: 'replace' },
    ])
    expect(picked(s)).toEqual(['d'])
    expect(s.anchor).toBe('d')
    expect(s.focus).toBe('d')
  })

  it('ctrl/cmd click toggles', () => {
    let s = run([
      { type: 'click', path: 'a', mode: 'replace' },
      { type: 'click', path: 'c', mode: 'toggle' },
    ])
    expect(picked(s)).toEqual(['a', 'c'])
    s = run([{ type: 'click', path: 'a', mode: 'toggle' }], s)
    expect(picked(s)).toEqual(['c'])
  })

  it('shift click selects the range from the anchor, either direction', () => {
    let s = run([
      { type: 'click', path: 'b', mode: 'replace' },
      { type: 'click', path: 'd', mode: 'range' },
    ])
    expect(picked(s)).toEqual(['b', 'c', 'd'])
    expect(s.anchor).toBe('b')
    s = run([{ type: 'click', path: 'a', mode: 'range' }], s)
    expect(picked(s)).toEqual(['a', 'b'])
  })

  it('shift click with no anchor selects just that row', () => {
    expect(picked(run([{ type: 'click', path: 'c', mode: 'range' }]))).toEqual(['c'])
  })

  it('select all and clear', () => {
    let s = run([{ type: 'selectAll' }])
    expect(picked(s)).toEqual(order)
    s = run([{ type: 'clear' }], s)
    expect(s.selected.size).toBe(0)
  })

  it('select all on an empty folder does nothing', () => {
    expect(reduceSelection(emptySelection, { type: 'selectAll' }, [])).toBe(emptySelection)
  })

  it('moveTo selects one row, or extends from the anchor with shift', () => {
    let s = run([{ type: 'moveTo', index: 1, extend: false }])
    expect(picked(s)).toEqual(['b'])
    s = run([{ type: 'moveTo', index: 3, extend: true }], s)
    expect(picked(s)).toEqual(['b', 'c', 'd'])
    expect(s.focus).toBe('d')
    s = run([{ type: 'moveTo', index: 0, extend: true }], s)
    expect(picked(s)).toEqual(['a', 'b'])
  })

  it('moveTo clamps to the list', () => {
    expect(run([{ type: 'moveTo', index: 99, extend: false }]).focus).toBe('e')
    expect(run([{ type: 'moveTo', index: -4, extend: false }]).focus).toBe('a')
  })

  it('a stale anchor (row no longer listed) falls back to the target', () => {
    const stale: SelectionState = { selected: new Set(['gone']), anchor: 'gone', focus: 'gone' }
    expect(picked(run([{ type: 'click', path: 'b', mode: 'range' }], stale))).toEqual(['b'])
  })
})

describe('nextIndex', () => {
  const list = { count: 10, columns: 1, page: 4 }
  const grid = { count: 10, columns: 3, page: 4 }

  it('moves by one in the list and ignores left/right', () => {
    expect(nextIndex('ArrowDown', 2, list)).toBe(3)
    expect(nextIndex('ArrowUp', 2, list)).toBe(1)
    expect(nextIndex('ArrowLeft', 2, list)).toBeNull()
    expect(nextIndex('ArrowRight', 2, list)).toBeNull()
  })

  it('starts at the first row when nothing has focus', () => {
    expect(nextIndex('ArrowDown', -1, list)).toBe(0)
    expect(nextIndex('ArrowUp', -1, list)).toBe(0)
  })

  it('clamps at the ends', () => {
    expect(nextIndex('ArrowUp', 0, list)).toBe(0)
    expect(nextIndex('ArrowDown', 9, list)).toBe(9)
  })

  it('moves by rows and tiles in the grid', () => {
    expect(nextIndex('ArrowDown', 1, grid)).toBe(4)
    expect(nextIndex('ArrowUp', 4, grid)).toBe(1)
    expect(nextIndex('ArrowRight', 1, grid)).toBe(2)
    expect(nextIndex('ArrowLeft', 1, grid)).toBe(0)
    expect(nextIndex('ArrowDown', 8, grid)).toBe(9)
  })

  it('handles Home, End and paging', () => {
    expect(nextIndex('Home', 5, list)).toBe(0)
    expect(nextIndex('End', 5, list)).toBe(9)
    expect(nextIndex('PageDown', 2, list)).toBe(6)
    expect(nextIndex('PageUp', 2, list)).toBe(0)
  })

  it('does nothing for an empty folder', () => {
    expect(nextIndex('ArrowDown', -1, { count: 0, columns: 1, page: 4 })).toBeNull()
  })
})

describe('clickMode', () => {
  const none = { shiftKey: false, ctrlKey: false, metaKey: false }
  it('a plain click replaces, ctrl/cmd toggles, shift ranges', () => {
    expect(clickMode(none, false)).toBe('replace')
    expect(clickMode({ ...none, ctrlKey: true }, false)).toBe('toggle')
    expect(clickMode({ ...none, metaKey: true }, false)).toBe('toggle')
    expect(clickMode({ ...none, shiftKey: true }, false)).toBe('range')
  })
  it('in select mode every plain tap toggles', () => {
    expect(clickMode(none, true)).toBe('toggle')
    expect(clickMode({ ...none, shiftKey: true }, true)).toBe('range')
  })
  it('taps in select mode build up a selection', () => {
    const s = (['a', 'c'] as const).reduce(
      (state, path) => reduceSelection(state, { type: 'click', path, mode: clickMode(none, true) }, order),
      emptySelection,
    )
    expect(picked(s)).toEqual(['a', 'c'])
    expect(picked(reduceSelection(s, { type: 'click', path: 'a', mode: 'toggle' }, order))).toEqual(['c'])
  })
})
