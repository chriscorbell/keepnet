import { EditorView } from '@codemirror/view'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { entry } from '../../../browser/testData'
import type { PreviewCapabilities, PreviewInfo } from '../../../../proto/generated'
import type { ViewerProps } from '../../types'
import TextViewer from './TextViewer'

const caps: PreviewCapabilities = {
  tools: [],
  enabled: [],
  disabled: [],
  hw_accel: 'none',
  thumbnail_extensions: [],
  thumbnail_px: 320,
  text_chunk_bytes: 524288,
  text_edit_max_bytes: 2097152,
}

const TEXT = 'first line\nsecond line\nthird line\n'

function props(over: Partial<ViewerProps> = {}): ViewerProps {
  const file = entry('notes.txt', { size: TEXT.length }, '/data')
  const info: PreviewInfo = { node: 'node-a', entry: file, kind: 'text', thumbnail: false }
  return { node: 'node-a', entry: file, info, capabilities: caps, src: '/api/v1/nodes/node-a/raw/data/notes.txt', ...over }
}

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(
      async () =>
        new Response(TEXT, { status: 206, headers: { 'content-range': `bytes 0-${TEXT.length - 1}/${TEXT.length}` } }),
    ),
  )
  // jsdom has no layout, which CodeMirror's measuring asks about.
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }) as unknown as DOMRectList
  Range.prototype.getBoundingClientRect = () => new DOMRect()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

async function open() {
  const utils = render(<TextViewer {...props()} />)
  const content = await waitFor(() => {
    const el = utils.container.querySelector<HTMLElement>('.cm-content')
    if (!el) throw new Error('editor not ready')
    return el
  })
  const view = EditorView.findFromDOM(utils.container.querySelector<HTMLElement>('.cm-editor')!)!
  return { ...utils, content, view }
}

const key = (target: Element, init: KeyboardEventInit & { keyCode?: number }) => {
  const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })
  Object.defineProperty(e, 'keyCode', { value: init.keyCode ?? 0 })
  act(() => void target.dispatchEvent(e))
  return e
}
const panelOpen = (root: ParentNode) => root.querySelector('.cm-search') !== null

describe('TextViewer', () => {
  it('is read-only without being contenteditable, and still takes focus', async () => {
    const { content, view } = await open()
    expect(content.getAttribute('contenteditable')).toBe('false')
    expect(content.getAttribute('aria-readonly')).toBe('true')
    expect(content.getAttribute('tabindex')).toBe('0')
    expect(view.state.doc.toString()).toBe(TEXT)
    // Selecting still works (copying uses the browser's own selection).
    act(() => view.dispatch({ selection: { anchor: 0, head: 5 } }))
    expect(view.state.sliceDoc(view.state.selection.main.from, view.state.selection.main.to)).toBe('first')
  })

  describe('Escape', () => {
    it('is left to quick look, even with a selection', async () => {
      const { content, view } = await open()
      act(() => view.dispatch({ selection: { anchor: 0, head: 5 } }))
      const e = key(content, { key: 'Escape', keyCode: 27 })
      expect(e.defaultPrevented).toBe(false)
      // The selection is left alone too.
      expect(view.state.selection.main.empty).toBe(false)
    })

    it('closes the search panel first when one is open', async () => {
      const { container, content } = await open()
      key(content, { key: 'f', keyCode: 70, ctrlKey: true })
      await waitFor(() => expect(panelOpen(container)).toBe(true))
      const field = container.querySelector<HTMLElement>('.cm-search input[name="search"]')!
      const e = key(field, { key: 'Escape', keyCode: 27 })
      expect(e.defaultPrevented).toBe(true)
      expect(panelOpen(container)).toBe(false)
      // With the panel gone, the next Escape is quick look's.
      const next = key(content, { key: 'Escape', keyCode: 27 })
      expect(next.defaultPrevented).toBe(false)
    })
  })

  describe('Ctrl/Cmd+F', () => {
    it('opens the viewer’s find from the file list, not the browser’s', async () => {
      const { container } = await open()
      const list = document.createElement('div')
      list.tabIndex = 0
      list.setAttribute('data-focus-scope', 'files')
      document.body.append(list)
      list.focus()
      const e = key(list, { key: 'f', ctrlKey: true })
      expect(e.defaultPrevented).toBe(true)
      await waitFor(() => expect(panelOpen(container)).toBe(true))
      list.remove()
    })

    it('leaves the browser’s find alone when focus is in some other field', async () => {
      const { container } = await open()
      const other = document.createElement('input')
      document.body.append(other)
      other.focus()
      const e = key(other, { key: 'f', metaKey: true })
      expect(e.defaultPrevented).toBe(false)
      expect(panelOpen(container)).toBe(false)
      other.remove()
    })
  })
})

describe('text viewer after the screen is gone', () => {
  it('has no editor left', async () => {
    const { unmount, container } = await open()
    unmount()
    expect(screen.queryByLabelText('File contents')).toBeNull()
    expect(container.querySelector('.cm-editor')).toBeNull()
  })
})
