import { describe, expect, it } from 'vitest'
import { entry, folder } from '../browser/testData'
import {
  decideDrop,
  decideFileDrop,
  isFileDrag,
  endInternalDrag,
  getInternalDrag,
  INTERNAL_DRAG_MIME,
  isCopyModifier,
  isMoveModifier,
  isInternalDrag,
  nextDragDepth,
  startInternalDrag,
  type DropFacts,
} from './dnd'

const a = entry('a.txt', {}, '/srv/src')
const docs = folder('docs', {}, '/srv/src')

const facts = (extra: Partial<DropFacts> = {}): DropFacts => ({
  drag: { node: 'node-a', sourceDir: '/srv/src', entries: [a] },
  target: { node: 'node-a', dir: '/srv/dest' },
  transferBlock: null,
  targetBlock: null,
  sourceBlock: null,
  copy: false,
  move: false,
  mac: false,
  ...extra,
})

describe('decideDrop', () => {
  it('ignores drops with no internal drag or no target', () => {
    expect(decideDrop(facts({ drag: null }))).toEqual({ state: 'idle' })
    expect(decideDrop(facts({ target: null }))).toEqual({ state: 'idle' })
  })

  it('accepts a move into another folder on the same node', () => {
    expect(decideDrop(facts())).toEqual({ state: 'valid', op: 'move', label: 'Move to dest', hint: 'Hold Ctrl to copy' })
  })

  it('copies within a node with the copy modifier, and names the key per OS', () => {
    expect(decideDrop(facts({ copy: true }))).toEqual({ state: 'valid', op: 'copy', label: 'Copy to dest', hint: null })
    expect(decideDrop(facts({ mac: true }))).toMatchObject({ op: 'move', hint: 'Hold ⌥ to copy' })
    expect(decideDrop(facts({ target: { node: 'node-a', dir: '/' } }))).toMatchObject({ label: 'Move to node-a' })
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
    expect(decideDrop(facts({ sourceBlock: '/srv/src is read-only.', copy: true })).state).toBe('valid')
  })
})

describe('decideDrop between nodes', () => {
  const across = (extra: Partial<DropFacts> = {}) => facts({ target: { node: 'node-b', dir: '/srv/dest' }, ...extra })

  it('copies by default, with the hint for the move key (⌘ on macOS, Shift elsewhere)', () => {
    expect(decideDrop(across())).toEqual({ state: 'valid', op: 'copy', label: 'Copy to node-b', hint: 'Hold Shift to move' })
    expect(decideDrop(across({ mac: true }))).toEqual({ state: 'valid', op: 'copy', label: 'Copy to node-b', hint: 'Hold ⌘ to move' })
  })

  it('moves while the move modifier is held, and then needs no hint', () => {
    expect(decideDrop(across({ move: true }))).toEqual({ state: 'valid', op: 'move', label: 'Move to node-b', hint: null })
    expect(decideDrop(across({ move: true, mac: true }))).toMatchObject({ op: 'move' })
  })

  it("ignores the within-node copy modifier and doesn't treat the same path as a no-op", () => {
    expect(decideDrop(across({ copy: true, target: { node: 'node-b', dir: '/srv/src' } }))).toMatchObject({ op: 'copy' })
  })

  it('refuses with the plain reason when a node is offline or too old', () => {
    expect(decideDrop(across({ transferBlock: 'node-b is offline.' }))).toEqual({ state: 'invalid', reason: 'node-b is offline.' })
    expect(decideDrop(across({ transferBlock: "The agent on node-b can't copy between nodes. Update it." }))).toEqual({
      state: 'invalid',
      reason: "The agent on node-b can't copy between nodes. Update it.",
    })
  })

  it('refuses a target that is read-only or not writable', () => {
    expect(decideDrop(across({ targetBlock: '/srv/dest is read-only in node-b\'s agent config.' })).state).toBe('invalid')
  })

  it("blocks a move (not a copy) out of a source that can't be changed", () => {
    const sourceBlock = '/srv/src is read-only in node-a\'s agent config.'
    expect(decideDrop(across({ sourceBlock, move: true }))).toEqual({ state: 'invalid', reason: sourceBlock })
    expect(decideDrop(across({ sourceBlock })).state).toBe('valid')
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

describe('isMoveModifier', () => {
  it('uses Cmd on macOS and Shift elsewhere', () => {
    expect(isMoveModifier({ metaKey: true, shiftKey: false }, true)).toBe(true)
    expect(isMoveModifier({ metaKey: false, shiftKey: true }, true)).toBe(false)
    expect(isMoveModifier({ metaKey: false, shiftKey: true }, false)).toBe(true)
    expect(isMoveModifier({ metaKey: true, shiftKey: false }, false)).toBe(false)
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

describe('desktop file drags', () => {
  const dt = (types: string[]) => ({ types }) as unknown as DataTransfer

  it('tells a drag of files from the desktop from Keepnet items and from text', () => {
    expect(isFileDrag(dt(['Files']))).toBe(true)
    expect(isFileDrag(dt(['text/plain']))).toBe(false)
    expect(isFileDrag(dt(['Files', INTERNAL_DRAG_MIME]))).toBe(false)
    expect(isFileDrag(null)).toBe(false)
  })

  it('uploads into the hovered folder, and says which', () => {
    expect(decideFileDrop({ target: { node: 'node-a', dir: '/srv/data/photos' }, targetBlock: null })).toEqual({
      state: 'valid',
      op: 'copy',
      label: 'Upload to photos',
      hint: null,
    })
    expect(decideFileDrop({ target: { node: 'node-a', dir: '/' }, targetBlock: null })).toMatchObject({ label: 'Upload to node-a' })
  })

  it('gives the reason when the folder is read-only or its machine is offline', () => {
    expect(decideFileDrop({ target: { node: 'node-a', dir: '/srv/ro' }, targetBlock: 'node-a is offline.' })).toEqual({
      state: 'invalid',
      reason: 'node-a is offline.',
    })
  })

  it('has no opinion without a target', () => {
    expect(decideFileDrop({ target: null, targetBlock: null })).toEqual({ state: 'idle' })
  })
})

describe('nextDragDepth', () => {
  it('stays above 0 while the pointer moves between children, even when leaves report no relatedTarget', () => {
    let d = nextDragDepth(0, 'enter') // into the row
    d = nextDragDepth(d, 'enter') // into its icon
    d = nextDragDepth(d, 'leave') // out of the row element itself, relatedTarget null
    expect(d).toBe(1)
    d = nextDragDepth(d, 'enter') // into the name
    d = nextDragDepth(d, 'leave') // out of the icon
    expect(d).toBe(1)
    expect(nextDragDepth(d, 'leave')).toBe(0) // out of the row
  })

  it('ends outright when a leave says where it went and that is outside', () => {
    expect(nextDragDepth(3, 'leave', 'outside')).toBe(0)
    expect(nextDragDepth(3, 'leave', 'inside')).toBe(2)
  })

  it('never goes negative, and a dragover with no enter before it counts as inside', () => {
    expect(nextDragDepth(0, 'leave')).toBe(0)
    expect(nextDragDepth(0, 'over')).toBe(1)
    expect(nextDragDepth(2, 'over')).toBe(2)
  })
})
