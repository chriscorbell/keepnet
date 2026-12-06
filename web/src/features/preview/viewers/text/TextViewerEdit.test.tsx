import { EditorView } from '@codemirror/view'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../../../api/client'
import type { PreviewCapabilities, PreviewInfo } from '../../../../proto/generated'
import { entry } from '../../../browser/testData'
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

let body: string | Uint8Array = 'first line\nsecond line\n'
const sizeOf = () => (typeof body === 'string' ? new TextEncoder().encode(body).length : body.length)

type SaveFn = NonNullable<ViewerProps['onSave']>
const onSave = vi.fn<SaveFn>()
const onDirtyChange = vi.fn<(d: boolean) => void>()

function props(over: Partial<ViewerProps> = {}): ViewerProps {
  const file = entry('notes.txt', { size: sizeOf(), mtime_ms: 1000 }, '/data')
  const info: PreviewInfo = { node: 'node-a', entry: file, kind: 'text', thumbnail: false }
  return { node: 'node-a', entry: file, info, capabilities: caps, src: '/api/v1/nodes/node-a/raw/data/notes.txt', onSave, onDirtyChange, ...over }
}

beforeEach(() => {
  body = 'first line\nsecond line\n'
  onSave.mockReset()
  onDirtyChange.mockReset()
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      if (String(url).startsWith('/api/v1/nodes/node-a/stat')) {
        return new Response(JSON.stringify({ node: 'node-a', entry: { name: 'notes.txt', path: '/data/notes.txt', kind: 'file', category: 'document', size: 77, mtime_ms: 4000 } }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      const bytes = typeof body === 'string' ? new TextEncoder().encode(body) : body
      return new Response(bytes as BodyInit, { status: 206, headers: { 'content-range': `bytes 0-${bytes.length - 1}/${bytes.length}` } })
    }),
  )
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }) as unknown as DOMRectList
  Range.prototype.getBoundingClientRect = () => new DOMRect()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

async function open(over: Partial<ViewerProps> = {}) {
  const utils = render(<TextViewer {...props(over)} />)
  await waitFor(() => {
    if (!utils.container.querySelector('.cm-content')) throw new Error('editor not ready')
  })
  const view = EditorView.findFromDOM(utils.container.querySelector<HTMLElement>('.cm-editor')!)!
  return { ...utils, view }
}
const type = (view: EditorView, text: string) => act(() => view.dispatch({ changes: { from: 0, insert: text } }))
const btn = (name: string) => screen.getByRole('button', { name }) as HTMLButtonElement
const stale = () => new ApiError('stale', 412, 'stale')

describe('editing', () => {
  it('is editable once the whole file is loaded, with a save bar that starts clean', async () => {
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    expect(view.contentDOM.getAttribute('contenteditable')).toBe('true')
    expect(screen.getByText('No changes')).toBeTruthy()
    expect(btn('Save').disabled).toBe(true)
    expect(btn('Discard').disabled).toBe(true)
  })

  it('keeps the text and turns Save off, with the reason, when saving becomes impossible', async () => {
    const { view, rerender } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'hello ')
    await screen.findByText('Unsaved changes')
    rerender(<TextViewer {...props({ saveBlockedReason: 'node-a is offline.' })} />)
    expect(await screen.findByTestId('text-save-blocked')).toHaveProperty('textContent', 'node-a is offline.')
    expect(btn('Save').disabled).toBe(true)
    expect(btn('Save').title).toBe('node-a is offline.')
    expect(view.state.doc.toString().startsWith('hello first line')).toBe(true)
    // Ctrl+S doesn't try either.
    fireEvent.keyDown(view.contentDOM, { key: 's', ctrlKey: true })
    expect(onSave).not.toHaveBeenCalled()
    rerender(<TextViewer {...props({ saveBlockedReason: null })} />)
    await waitFor(() => expect(btn('Save').disabled).toBe(false))
  })

  it('tracks unsaved changes and tells the caller', async () => {
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'hello ')
    expect(await screen.findByText('Unsaved changes')).toBeTruthy()
    expect(onDirtyChange).toHaveBeenLastCalledWith(true)
    expect(btn('Save').disabled).toBe(false)
    // Typing the change away again is clean.
    act(() => view.dispatch({ changes: { from: 0, to: 6, insert: '' } }))
    await screen.findByText('No changes')
    expect(onDirtyChange).toHaveBeenLastCalledWith(false)
  })

  it('saves with the size and mtime it loaded, then uses the answer as the new baseline', async () => {
    onSave.mockResolvedValue({ size: 40, mtime_ms: 2000 })
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'hello ')
    fireEvent.click(btn('Save'))
    await screen.findByText('No changes')
    expect(onSave).toHaveBeenCalledTimes(1)
    expect(onSave.mock.calls[0]![0]).toBe('hello first line\nsecond line\n')
    expect(onSave.mock.calls[0]![1]).toEqual({ size: 23, mtime_ms: 1000 })
    expect(onSave.mock.calls[0]![2]).toEqual({ force: false })
    // The next save is checked against what the last one produced.
    type(view, 'again ')
    fireEvent.click(btn('Save'))
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(2))
    expect(onSave.mock.calls[1]![1]).toEqual({ size: 40, mtime_ms: 2000 })
  })

  it('saves with Ctrl+S inside the editor', async () => {
    onSave.mockResolvedValue({ size: 30, mtime_ms: 2000 })
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'x')
    const e = new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true, cancelable: true })
    Object.defineProperty(e, 'keyCode', { value: 83 })
    act(() => void view.contentDOM.dispatchEvent(e))
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1))
    expect(e.defaultPrevented).toBe(true)
  })

  it('shows a spinner while saving', async () => {
    let finish!: (b: { size: number }) => void
    onSave.mockReturnValue(new Promise((r) => (finish = r)))
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'x')
    fireEvent.click(btn('Save'))
    expect(await screen.findByText('Saving…')).toBeTruthy()
    expect(screen.getByRole('status', { name: 'Saving' })).toBeTruthy()
    expect((screen.getByRole('button', { name: /Save/ }) as HTMLButtonElement).disabled).toBe(true)
    await act(async () => finish({ size: 5 }))
    await screen.findByText('No changes')
  })

  it('discards edits back to the last saved text', async () => {
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'oops ')
    fireEvent.click(btn('Discard'))
    await screen.findByText('No changes')
    expect(view.state.doc.toString()).toBe('first line\nsecond line\n')
    expect(onSave).not.toHaveBeenCalled()
  })

  describe('when the file changed on disk', () => {
    it('explains, and Overwrite saves again with force', async () => {
      onSave.mockRejectedValueOnce(stale()).mockResolvedValueOnce({ size: 50, mtime_ms: 3000 })
      const { view } = await open()
      await screen.findByTestId('text-savebar')
      type(view, 'mine ')
      fireEvent.click(btn('Save'))
      const alert = await screen.findByTestId('text-stale')
      expect(alert.textContent).toContain('This file changed on disk after you opened it.')
      expect(screen.getByText('Unsaved changes')).toBeTruthy()
      fireEvent.click(btn('Overwrite'))
      await waitFor(() => expect(onSave).toHaveBeenCalledTimes(2))
      expect(onSave.mock.calls[1]![2]).toEqual({ force: true })
      expect(onSave.mock.calls[1]![0]).toBe('mine first line\nsecond line\n')
      await waitFor(() => expect(screen.queryByTestId('text-stale')).toBeNull())
      expect(screen.getByText('No changes')).toBeTruthy()
    })

    it('Reload from disk drops my edits, re-reads the file and takes the file’s new baseline', async () => {
      onSave.mockRejectedValueOnce(stale()).mockResolvedValueOnce({ size: 90, mtime_ms: 5000 })
      const { view } = await open()
      await screen.findByTestId('text-savebar')
      type(view, 'mine ')
      fireEvent.click(btn('Save'))
      await screen.findByTestId('text-stale')
      body = 'changed elsewhere\n'
      fireEvent.click(btn('Reload from disk'))
      await waitFor(() => expect(screen.queryByTestId('text-stale')).toBeNull())
      await waitFor(() => {
        const v = EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!
        expect(v.state.doc.toString()).toBe('changed elsewhere\n')
      })
      await screen.findByText('No changes')
      const again = EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!
      type(again, 'next ')
      fireEvent.click(btn('Save'))
      await waitFor(() => expect(onSave).toHaveBeenCalledTimes(2))
      expect(onSave.mock.calls[1]![1]).toEqual({ size: 77, mtime_ms: 4000 })
    })

    it('Copy my text puts my version on the clipboard', async () => {
      const writeText = vi.fn(async () => undefined)
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
      onSave.mockRejectedValueOnce(stale())
      const { view } = await open()
      await screen.findByTestId('text-savebar')
      type(view, 'mine ')
      fireEvent.click(btn('Save'))
      await screen.findByTestId('text-stale')
      fireEvent.click(btn('Copy my text'))
      await waitFor(() => expect(writeText).toHaveBeenCalledWith('mine first line\nsecond line\n'))
      expect(await screen.findByRole('button', { name: 'Copied' })).toBeTruthy()
    })
  })

  it('shows other save errors plainly and keeps the edits', async () => {
    onSave.mockRejectedValue(new ApiError('no_space', 507, 'full'))
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'x')
    fireEvent.click(btn('Save'))
    const alert = await screen.findByTestId('text-save-error')
    expect(alert.textContent).toContain('The disk is full.')
    expect(screen.getByText('Unsaved changes')).toBeTruthy()
    expect(btn('Save').disabled).toBe(false)
  })

  it('keeps CRLF line endings and a byte order mark when saving', async () => {
    body = new Uint8Array([0xef, 0xbb, 0xbf, ...new TextEncoder().encode('one\r\ntwo\r\n')])
    onSave.mockResolvedValue({ size: 1 })
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    expect(view.state.doc.lines).toBe(3)
    type(view, '>')
    fireEvent.click(btn('Save'))
    await waitFor(() => expect(onSave).toHaveBeenCalled())
    expect(onSave.mock.calls[0]![0]).toBe('﻿>one\r\ntwo\r\n')
  })

  it('does not warn about unsaved edits after a save', async () => {
    onSave.mockResolvedValue({ size: 1 })
    const { view, unmount } = await open()
    await screen.findByTestId('text-savebar')
    type(view, 'x')
    fireEvent.click(btn('Save'))
    await screen.findByText('No changes')
    unmount()
    expect(onDirtyChange).toHaveBeenLastCalledWith(false)
  })
})

describe('read-only states say why', () => {
  it('over the size limit', async () => {
    const file = entry('big.txt', { size: caps.text_edit_max_bytes + 1, mtime_ms: 1 }, '/data')
    const { view } = await open({ entry: file })
    expect((await screen.findByTestId('text-readonly-note')).textContent).toContain('Read-only: over 2 MB')
    expect(view.contentDOM.getAttribute('contenteditable')).toBe('false')
    expect(screen.queryByTestId('text-savebar')).toBeNull()
  })

  it('not saveable here (offline, read-only path, old agent)', async () => {
    await open({ onSave: undefined, readOnlyReason: 'this folder is read-only in the agent’s config' })
    expect((await screen.findByTestId('text-readonly-note')).textContent).toBe('Read-only: this folder is read-only in the agent’s config')
    expect(screen.queryByTestId('text-savebar')).toBeNull()
  })

  it('not valid UTF-8', async () => {
    body = new Uint8Array([...new TextEncoder().encode('caf'), 0xe9, ...new TextEncoder().encode(' ok\n')])
    const { view } = await open()
    expect((await screen.findByTestId('text-readonly-note')).textContent).toContain('not valid UTF-8')
    expect(view.contentDOM.getAttribute('contenteditable')).toBe('false')
  })

  it('shows no note and no save bar for a plain read-only viewer without a reason', async () => {
    await open({ onSave: undefined })
    await screen.findByLabelText('File contents')
    expect(screen.queryByTestId('text-readonly-note')).toBeNull()
  })
})

describe('an empty file', () => {
  beforeEach(() => {
    // The hub answers a Range request on a 0-byte file with 416.
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status: 416, headers: { 'content-range': 'bytes */0' } })))
    body = ''
  })

  it('is an empty page to type on when it can be saved, with the caret in it on request', async () => {
    const { view } = await open({ autoFocusEditor: true })
    await screen.findByTestId('text-savebar')
    expect(screen.queryByText('This file is empty.')).toBeNull()
    await waitFor(() => expect(view.contentDOM.getAttribute('contenteditable')).toBe('true'))
    expect(document.activeElement).toBe(view.contentDOM)
    type(view, 'hello')
    await screen.findByText('Unsaved changes')
    onSave.mockResolvedValue({ size: 5, mtime_ms: 2000 })
    fireEvent.keyDown(view.contentDOM, { key: 's', ctrlKey: true })
    await waitFor(() => expect(onSave).toHaveBeenCalledWith('hello', { size: 0, mtime_ms: 1000 }, { force: false }))
    await screen.findByText('No changes')
  })

  it('leaves the focus alone unless asked', async () => {
    const { view } = await open()
    await screen.findByTestId('text-savebar')
    expect(document.activeElement).not.toBe(view.contentDOM)
  })

  it('stays "empty" when it cannot be saved', async () => {
    render(<TextViewer {...props({ onSave: undefined })} />)
    expect(await screen.findByText('This file is empty.')).toBeTruthy()
  })
})
