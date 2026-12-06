import { describe, expect, it } from 'vitest'
import { entry, folder } from '../browser/testData'
import {
  decideDrop,
  endInternalDrag,
  getInternalDrag,
  INTERNAL_DRAG_MIME,
  isCopyModifier,
  isInternalDrag,
  startInternalDrag,
  type DropFacts,
} from './dnd'

const a = entry('a.txt', {}, '/srv/src')
const docs = folder('docs', {}, '/srv/src')

const facts = (extra: Partial<DropFacts> = {}): DropFacts => ({
  drag: { node: 'node-a', sourceDir: '/srv/src', entries: [a] },
  target: { node: 'node-a', dir: '/srv/dest' },
  targetBlock: null,
  sourceBlock: null,
  copy: false,
  ...extra,
})

describe('decideDrop', () => {
  it('ignores drops with no internal drag or no target', () => {
    expect(decideDrop(facts({ drag: null }))).toEqual({ state: 'idle' })
    expect(decideDrop(facts({ target: null }))).toEqual({ state: 'idle' })
  })

  it('accepts a move into another folder on the same node', () => {
    expect(decideDrop(facts())).toEqual({ state: 'valid' })
  })

  it('refuses another node with the reason', () => {
    expect(decideDrop(facts({ target: { node: 'node-b', dir: '/x' } }))).toEqual({
      state: 'invalid',
      reason: 'Moving between nodes arrives in a later version.',
    })
  })

  it("shows nothing when dropping into the folder the items are already in", () => {
    expect(decideDrop(facts({ target: { node: 'node-a', dir: '/srv/src' } }))).toEqual({ state: 'idle' })
  })

  it('refuses a folder dropped on itself or on something inside it', () => {
    const drag = { node: 'node-a', sourceDir: '/srv/src', entries: [docs] }
    expect(decideDrop(facts({ drag, target: { node: 'node-a', dir: '/srv/src/docs' } })).state).toBe('invalid')
    expect(decideDrop(facts({ drag, target: { node: 'node-a', dir: '/srv/src/docs/deep' } })).state).toBe('invalid')
    expect(decideDrop(facts({ drag, target: { node: 'node-a', dir: '/srv/src/docs-old' } })).state).toBe('valid')
  })

  it('shows why a read-only target refuses, and blocks moves (not copies) out of a read-only source', () => {
    expect(decideDrop(facts({ targetBlock: 'node-a is offline.' }))).toEqual({ state: 'invalid', reason: 'node-a is offline.' })
    expect(decideDrop(facts({ sourceBlock: '/srv/src is read-only.' })).state).toBe('invalid')
    expect(decideDrop(facts({ sourceBlock: '/srv/src is read-only.', copy: true }))).toEqual({ state: 'valid' })
  })
})

describe('isCopyModifier', () => {
  it('uses Alt on macOS and Ctrl elsewhere', () => {
    expect(isCopyModifier({ altKey: true, ctrlKey: false }, true)).toBe(true)
    expect(isCopyModifier({ altKey: false, ctrlKey: true }, true)).toBe(false)
    expect(isCopyModifier({ altKey: false, ctrlKey: true }, false)).toBe(true)
    expect(isCopyModifier({ altKey: true, ctrlKey: false }, false)).toBe(false)
  })
})

describe('the internal drag', () => {
  it('sets the data and remembers the drag until it ends', () => {
    const data = new Map<string, string>()
    const dt = { setData: (k: string, v: string) => data.set(k, v), effectAllowed: '' } as unknown as DataTransfer
    startInternalDrag(dt, 'node-a', '/srv/src', [a, docs])
    expect(JSON.parse(data.get(INTERNAL_DRAG_MIME)!)).toEqual({ node: 'node-a', sourceDir: '/srv/src', paths: [a.path, docs.path] })
    expect(getInternalDrag()?.entries).toHaveLength(2)
    endInternalDrag()
    expect(getInternalDrag()).toBeNull()
  })

  it('recognizes only drags that carry the Keepnet type', () => {
    expect(isInternalDrag({ types: ['Files'] } as unknown as DataTransfer)).toBe(false)
    expect(isInternalDrag({ types: ['DownloadURL', INTERNAL_DRAG_MIME] } as unknown as DataTransfer)).toBe(true)
    expect(isInternalDrag(null)).toBe(false)
  })
})
