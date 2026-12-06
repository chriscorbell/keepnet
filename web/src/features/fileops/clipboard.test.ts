import { act, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { entry, folder } from '../browser/testData'
import { testNode } from './testNodes'
import {
  clearClipboard,
  copyToClipboard,
  cutToClipboard,
  getClipboard,
  pasteDecision,
  useClipboard,
  type ClipboardState,
} from './clipboard'

afterEach(clearClipboard)

const nodeA = testNode()
const nodeB = testNode({ id: 'id-b', name: 'node-b', hostname: 'node-b' })
const nodes = [nodeA, nodeB]
const a = entry('a.txt', {}, '/srv/data')
const docs = folder('docs', {}, '/srv/data')
const copyOf = (items = [a], sourceDir = '/srv/data'): ClipboardState => ({ mode: 'copy', node: 'node-a', sourceDir, items })
const cutOf = (items = [a], sourceDir = '/srv/data'): ClipboardState => ({ mode: 'cut', node: 'node-a', sourceDir, items })

describe('pasteDecision', () => {
  it('has nothing to paste from an empty clipboard', () => {
    expect(pasteDecision(null, { node: 'node-a', dir: '/x' }, nodes)).toEqual({ ok: false, reason: 'Nothing to paste.' })
  })

  it('copies a copy and moves a cut into another folder', () => {
    expect(pasteDecision(copyOf(), { node: 'node-a', dir: '/srv/other' }, nodes)).toEqual({ ok: true, op: 'copy' })
    expect(pasteDecision(cutOf(), { node: 'node-a', dir: '/srv/other' }, nodes)).toEqual({ ok: true, op: 'move' })
  })

  describe('between nodes', () => {
    const into = { node: 'node-b', dir: '/srv/dest' }

    it('copies a copy and moves a cut when both nodes can take part', () => {
      expect(pasteDecision(copyOf(), into, nodes)).toEqual({ ok: true, op: 'copy' })
      expect(pasteDecision(cutOf(), into, nodes)).toEqual({ ok: true, op: 'move' })
    })

    it('allows pasting at the same path on the other node, and a folder with the same name', () => {
      expect(pasteDecision(cutOf([docs]), { node: 'node-b', dir: '/srv/data' }, nodes)).toEqual({ ok: true, op: 'move' })
      expect(pasteDecision(copyOf([docs]), { node: 'node-b', dir: '/srv/data/docs' }, nodes)).toEqual({ ok: true, op: 'copy' })
    })

    it('says which node is offline, source first', () => {
      expect(pasteDecision(copyOf(), into, [nodeA, testNode({ name: 'node-b', online: false })])).toEqual({
        ok: false,
        reason: 'node-b is offline.',
      })
      expect(pasteDecision(copyOf(), into, [testNode({ online: false }), nodeB])).toEqual({ ok: false, reason: 'node-a is offline.' })
    })

    it("asks to update an agent that can't copy between nodes (source or target)", () => {
      expect(pasteDecision(copyOf(), into, [nodeA, testNode({ name: 'node-b', transfers: false })])).toEqual({
        ok: false,
        reason: "The agent on node-b can't copy between nodes. Update it.",
      })
      expect(pasteDecision(cutOf(), into, [testNode({ transfers: false }), nodeB])).toEqual({
        ok: false,
        reason: "The agent on node-a can't copy between nodes. Update it.",
      })
    })

    it('refuses a target that is not writable or sits under a read-only path', () => {
      expect(pasteDecision(copyOf(), into, [nodeA, testNode({ name: 'node-b', writable: false })]).ok).toBe(false)
      const readOnly = testNode({ name: 'node-b', read_only_paths: ['/srv/dest'] })
      expect(pasteDecision(copyOf(), into, [nodeA, readOnly])).toEqual({
        ok: false,
        reason: "/srv/dest is read-only in node-b's agent config.",
      })
    })

    it("lets a copy come out of a read-only source but not a cut", () => {
      const readOnlySource = testNode({ read_only_paths: ['/srv/data'] })
      expect(pasteDecision(copyOf(), into, [readOnlySource, nodeB])).toEqual({ ok: true, op: 'copy' })
      expect(pasteDecision(cutOf(), into, [readOnlySource, nodeB])).toEqual({
        ok: false,
        reason: "/srv/data is read-only in node-a's agent config.",
      })
    })

    it('needs to know both nodes', () => {
      expect(pasteDecision(copyOf(), into, [nodeA])).toEqual({ ok: false, reason: 'Unknown node.' })
    })
  })

  it('refuses to cut into the folder the items are already in, but copies there (keep both)', () => {
    expect(pasteDecision(cutOf(), { node: 'node-a', dir: '/srv/data' }, nodes)).toEqual({
      ok: false,
      reason: "They're already in this folder.",
    })
    expect(pasteDecision(copyOf(), { node: 'node-a', dir: '/srv/data' }, nodes)).toEqual({ ok: true, op: 'copy' })
  })

  it('refuses a folder pasted into itself or below itself, copy or cut', () => {
    for (const make of [copyOf, cutOf]) {
      expect(pasteDecision(make([docs]), { node: 'node-a', dir: '/srv/data/docs' }, nodes).ok).toBe(false)
      expect(pasteDecision(make([docs]), { node: 'node-a', dir: '/srv/data/docs/deep/er' }, nodes).ok).toBe(false)
    }
  })

  it("doesn't mistake a sibling with a similar name for a descendant", () => {
    expect(pasteDecision(copyOf([docs]), { node: 'node-a', dir: '/srv/data/docs-old' }, nodes)).toEqual({ ok: true, op: 'copy' })
  })

  it("lets a file's path match a folder target by name only when it's a folder", () => {
    expect(pasteDecision(copyOf([entry('x', {}, '/srv/data')]), { node: 'node-a', dir: '/srv/data/x' }, nodes).ok).toBe(true)
  })
})

describe('the clipboard store', () => {
  it('holds one thing at a time; copy replaces cut and clear empties it', () => {
    expect(getClipboard()).toBeNull()
    copyToClipboard('node-a', '/srv/data', [a])
    expect(getClipboard()).toMatchObject({ mode: 'copy', node: 'node-a', sourceDir: '/srv/data' })
    cutToClipboard('node-a', '/srv/data', [a, docs])
    expect(getClipboard()?.mode).toBe('cut')
    expect(getClipboard()?.items).toHaveLength(2)
    clearClipboard()
    expect(getClipboard()).toBeNull()
  })

  it('copying nothing clears it', () => {
    copyToClipboard('node-a', '/srv/data', [a])
    copyToClipboard('node-a', '/srv/data', [])
    expect(getClipboard()).toBeNull()
  })

  it('updates components that use it, with no provider', () => {
    const { result } = renderHook(() => useClipboard())
    expect(result.current.clip).toBeNull()
    act(() => result.current.copy('node-a', '/srv/data', [a]))
    expect(result.current.clip?.items).toEqual([a])
    act(() => result.current.cut('node-a', '/srv/data', [docs]))
    expect(result.current.clip?.mode).toBe('cut')
    act(() => result.current.clear())
    expect(result.current.clip).toBeNull()
  })
})
