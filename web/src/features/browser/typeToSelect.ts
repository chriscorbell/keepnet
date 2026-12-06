/**
 * Type-to-select, as in Finder and Explorer: typing letters in the file list jumps to the first
 * entry whose name starts with them. Keys typed within {@link TYPE_WINDOW_MS} of each other make
 * one prefix; pressing the same letter again and again steps through the entries that start with
 * it. Pure, so it can be tested without a DOM.
 */

export const TYPE_WINDOW_MS = 1000

export interface TypeState {
  /** What has been typed so far in this burst. */
  prefix: string
  /** When the last key was typed (ms). */
  at: number
}

const base = new Intl.Collator(undefined, { sensitivity: 'base' })

/** True when `name` starts with `prefix`, ignoring case and accents. */
export function startsWithBase(name: string, prefix: string): boolean {
  return name.length >= prefix.length && base.compare(name.slice(0, prefix.length), prefix) === 0
}

/** Whether `state` still collects keys at time `now`. */
export function isTyping(state: TypeState | null, now: number): state is TypeState {
  return state !== null && now - state.at <= TYPE_WINDOW_MS
}

/** A key that types into the list: one printable character, no Ctrl, Meta or Alt. Space counts only mid-word. */
export function isTypeKey(e: { key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean }, state: TypeState | null, now: number): boolean {
  if (e.ctrlKey || e.metaKey || e.altKey) return false
  if ([...e.key].length !== 1) return false
  if (e.key === ' ') return isTyping(state, now)
  return true
}

export interface TypeResult {
  state: TypeState
  /** The entry to move to, or null when nothing matches (the cursor stays). */
  index: number | null
}

/**
 * Adds `key` to the burst and finds the entry to move to. `names` are the visible entries in
 * display order and `cursor` is the index of the entry that has the keyboard cursor (-1 for none).
 */
export function typeAhead(state: TypeState | null, key: string, now: number, names: readonly string[], cursor: number): TypeResult {
  const prefix = isTyping(state, now) ? state.prefix + key : key
  const next: TypeState = { prefix, at: now }
  const first = names.findIndex((n) => startsWithBase(n, prefix))
  if (first !== -1) return { state: next, index: first }

  // The same letter again and again ("aaa"): no name starts with that, so step through the names
  // that start with the letter, from the one after the cursor, wrapping around.
  const letter = [...prefix][0] ?? ''
  const repeated = [...prefix].length > 1 && [...prefix].every((c) => base.compare(c, letter) === 0)
  if (repeated) {
    for (let step = 1; step <= names.length; step++) {
      const i = (cursor + step + names.length) % names.length
      if (startsWithBase(names[i]!, letter)) return { state: next, index: i }
    }
  }
  return { state: next, index: null }
}
