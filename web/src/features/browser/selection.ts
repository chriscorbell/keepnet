/** Pure selection logic for the file views. Entries are identified by wire path. */

export interface SelectionState {
  selected: ReadonlySet<string>
  /** Where a Shift-range starts. */
  anchor: string | null
  /** The keyboard cursor. */
  focus: string | null
}

export const emptySelection: SelectionState = { selected: new Set(), anchor: null, focus: null }

export type SelectionAction =
  | { type: 'click'; path: string; mode: 'replace' | 'toggle' | 'range' }
  | { type: 'selectAll' }
  | { type: 'clear' }
  | { type: 'moveTo'; index: number; extend: boolean }

function range(order: readonly string[], a: number, b: number): Set<string> {
  const [from, to] = a <= b ? [a, b] : [b, a]
  return new Set(order.slice(from, to + 1))
}

export function reduceSelection(
  state: SelectionState,
  action: SelectionAction,
  order: readonly string[],
): SelectionState {
  switch (action.type) {
    case 'click': {
      const { path, mode } = action
      if (mode === 'toggle') {
        const selected = new Set(state.selected)
        if (selected.has(path)) selected.delete(path)
        else selected.add(path)
        return { selected, anchor: path, focus: path }
      }
      if (mode === 'range') {
        const anchorIndex = state.anchor === null ? -1 : order.indexOf(state.anchor)
        const target = order.indexOf(path)
        if (anchorIndex === -1 || target === -1) return { selected: new Set([path]), anchor: path, focus: path }
        return { selected: range(order, anchorIndex, target), anchor: state.anchor, focus: path }
      }
      return { selected: new Set([path]), anchor: path, focus: path }
    }
    case 'selectAll': {
      if (order.length === 0) return state
      return {
        selected: new Set(order),
        anchor: state.anchor ?? order[0] ?? null,
        focus: state.focus ?? order[0] ?? null,
      }
    }
    case 'clear':
      return { selected: new Set(), anchor: null, focus: state.focus }
    case 'moveTo': {
      if (order.length === 0) return state
      const index = Math.max(0, Math.min(order.length - 1, action.index))
      const path = order[index]
      if (path === undefined) return state
      if (!action.extend) return { selected: new Set([path]), anchor: path, focus: path }
      const anchorIndex = state.anchor === null ? -1 : order.indexOf(state.anchor)
      const from = anchorIndex === -1 ? (state.focus === null ? index : order.indexOf(state.focus)) : anchorIndex
      const anchor = order[from === -1 ? index : from] ?? path
      return { selected: range(order, from === -1 ? index : from, index), anchor, focus: path }
    }
  }
}

export type NavKey = 'ArrowUp' | 'ArrowDown' | 'ArrowLeft' | 'ArrowRight' | 'Home' | 'End' | 'PageUp' | 'PageDown'

export const NAV_KEYS: ReadonlySet<string> = new Set<NavKey>([
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
  'Home',
  'End',
  'PageUp',
  'PageDown',
])

/**
 * Where the keyboard cursor goes next, or null when the key does nothing in this layout.
 * `columns` is 1 for the list; the grid passes its column count (Left/Right only apply there).
 * `current` is -1 when nothing has focus yet.
 */
export function nextIndex(
  key: NavKey,
  current: number,
  opts: { count: number; columns: number; page: number },
): number | null {
  const { count, columns, page } = opts
  if (count === 0) return null
  const clamp = (n: number) => Math.max(0, Math.min(count - 1, n))
  const from = current === -1 ? null : current
  switch (key) {
    case 'ArrowDown':
      return from === null ? 0 : clamp(from + columns)
    case 'ArrowUp':
      return from === null ? 0 : clamp(from - columns)
    case 'ArrowRight':
      return columns > 1 ? (from === null ? 0 : clamp(from + 1)) : null
    case 'ArrowLeft':
      return columns > 1 ? (from === null ? 0 : clamp(from - 1)) : null
    case 'Home':
      return 0
    case 'End':
      return count - 1
    case 'PageDown':
      return from === null ? clamp(page - 1) : clamp(from + page)
    case 'PageUp':
      return from === null ? 0 : clamp(from - page)
  }
}

/**
 * How a click or tap on an entry changes the selection. Select mode (the touch way to select
 * several) makes every tap a toggle; otherwise Shift extends a range and Ctrl/Cmd toggles.
 */
export function clickMode(
  mods: { shiftKey: boolean; ctrlKey: boolean; metaKey: boolean },
  selectMode: boolean,
): 'replace' | 'toggle' | 'range' {
  if (selectMode) return mods.shiftKey ? 'range' : 'toggle'
  return mods.shiftKey ? 'range' : mods.ctrlKey || mods.metaKey ? 'toggle' : 'replace'
}
