import { act, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { entry, folder } from '../browser/testData'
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

const a = entry('a.txt', {}, '/srv/data')
const docs = folder('docs', {}, '/srv/data')
const copyOf = (items = [a], sourceDir = '/srv/data'): ClipboardState => ({ mode: 'copy', node: 'node-a', sourceDir, items })
const cutOf = (items = [a], sourceDir = '/srv/data'): ClipboardState => ({ mode: 'cut', node: 'node-a', sourceDir, items })

describe('pasteDecision', () => {
  it('has nothing to paste from an empty clipboard', () => {
    expect(pasteDecision(null, { node: 'node-a', dir: '/x' })).toEqual({ ok: false, reason: 'Nothing to paste.' })
  })

  it('copies a copy and moves a cut into another folder', () => {
    expect(pasteDecision(copyOf(), { node: 'node-a', dir: '/srv/other' })).toEqual({ ok: true, op: 'copy' })
    expect(pasteDecision(cutOf(), { node: 'node-a', dir: '/srv/other' })).toEqual({ ok: true, op: 'move' })
  })

  it('says cross-node pastes arrive later', () => {
    expect(pasteDecision(copyOf(), { node: 'node-b', dir: '/x' })).toEqual({
      ok: false,
      reason: 'Copying between nodes arrives in a later version.',
    })
  })

  it('refuses to cut into the folder the items are already in, but copies there (keep both)', () => {
    expect(pasteDecision(cutOf(), { node: 'node-a', dir: '/srv/data' })).toEqual({
      ok: false,
      reason: "They're already in this folder.",
    })
    expect(pasteDecision(copyOf(), { node: 'node-a', dir: '/srv/data' })).toEqual({ ok: true, op: 'copy' })
  })

  it('refuses a folder pasted into itself or below itself, copy or cut', () => {
    for (const make of [copyOf, cutOf]) {
      expect(pasteDecision(make([docs]), { node: 'node-a', dir: '/srv/data/docs' }).ok).toBe(false)
      expect(pasteDecision(make([docs]), { node: 'node-a', dir: '/srv/data/docs/deep/er' }).ok).toBe(false)
    }
  })

  it("doesn't mistake a sibling with a similar name for a descendant", () => {
    expect(pasteDecision(copyOf([docs]), { node: 'node-a', dir: '/srv/data/docs-old' })).toEqual({ ok: true, op: 'copy' })
  })

  it("lets a file's path match a folder target by name only when it's a folder", () => {
    expect(pasteDecision(copyOf([entry('x', {}, '/srv/data')]), { node: 'node-a', dir: '/srv/data/x' }).ok).toBe(true)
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
